//! `larp nv-profile`: NVIDIA's shader heap for the game, through the driver's own profiles.
//!
//! Ported from Darner (`nvprofile.rs`, GPL-3.0-or-later).
//! The driver keeps the compiled code of every pipeline in a heap of 512 MiB by default.
//! Setting `0x001ABC0F` to 1024 or 2048 MiB prevents `0x887A0005` (`-2005270523`) Device Lost
//! crashes without needing NVIDIA Profile Inspector manually.

use std::ffi::c_void;

use anyhow::{Context, Result, bail};

/// The driver setting: the size of the shader heap, in bytes (a DWORD).
pub const SHADER_HEAP_SETTING: u32 = 0x001A_BC0F;
/// Our profile's name.
pub const PROFILE: &str = "Larp (shader heap)";
/// The sizes offered, MiB.
pub const SIZES_MB: [u32; 2] = [1024, 2048];

const UNICODE_LEN: usize = 2048;
type Unicode = [u16; UNICODE_LEN];

const OK: i32 = 0;
const SETTING_NOT_FOUND: i32 = -160;
const PROFILE_NOT_FOUND: i32 = -163;
const EXECUTABLE_NOT_FOUND: i32 = -166;
const EXECUTABLE_ALREADY_IN_USE: i32 = -167;
const INVALID_USER_PRIVILEGE: i32 = -137;

/// What a refused write of the driver's settings says to the user: NvAPI
/// answers [`INVALID_USER_PRIVILEGE`] outside an administrator prompt, and
/// depending on the driver it does so already at the first write (setting,
/// profile, application), not only when the session is saved.
fn write_failed(call: &str, status: i32) -> anyhow::Error {
    if status == EXECUTABLE_ALREADY_IN_USE {
        anyhow::anyhow!(
            "{call}: the driver keeps one profile per executable name ({status}); a second entry needs a condition such as a file beside it"
        )
    } else if status == INVALID_USER_PRIVILEGE {
        anyhow::anyhow!(
            "{call}: the driver refused the change ({status}): run this from an administrator prompt (right-click Terminal or PowerShell, Run as administrator)"
        )
    } else {
        anyhow::anyhow!("{call} failed ({status})")
    }
}

const fn version<T>(v: u32) -> u32 {
    size_of::<T>() as u32 | (v << 16)
}

#[repr(C)]
struct Profile {
    version: u32,
    name: Unicode,
    gpu_support: u32,
    is_predefined: u32,
    num_apps: u32,
    num_settings: u32,
}

#[repr(C)]
struct Application {
    version: u32,
    is_predefined: u32,
    app_name: Unicode,
    friendly_name: Unicode,
    launcher: Unicode,
}

#[repr(C)]
struct Setting {
    version: u32,
    name: Unicode,
    id: u32,
    kind: u32,
    location: u32,
    is_current_predefined: u32,
    is_predefined_valid: u32,
    predefined: [u8; 4100],
    current: [u8; 4100],
}

const _: () = assert!(size_of::<Profile>() == 4116);
const _: () = assert!(size_of::<Application>() == 12296);
const _: () = assert!(size_of::<Setting>() == 12320);

fn unicode(s: &str) -> Box<Unicode> {
    let mut out = Box::new([0u16; UNICODE_LEN]);
    for (slot, unit) in out.iter_mut().take(UNICODE_LEN - 1).zip(s.encode_utf16()) {
        *slot = unit;
    }
    out
}

fn from_unicode(s: &Unicode) -> String {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..end])
}

fn zeroed<T>() -> Box<T> {
    // SAFETY: every structure here is plain integers and arrays of them; all zero is valid.
    unsafe { Box::new(std::mem::zeroed()) }
}

pub fn bytes_of(mb: u32) -> u32 {
    mb << 20
}

/// Capture the real executable before `LARP_HOST_NAME` masks it for mods.
pub fn own_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "larp.exe".to_owned())
}

pub fn exe_names(own: Option<&str>, extra: &[String]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let candidates = std::iter::once("larp.exe")
        .chain(own)
        .chain(extra.iter().map(String::as_str));
    for name in candidates {
        let name = name.rsplit(['\\', '/']).next().unwrap_or(name).trim();
        if name.is_empty() {
            continue;
        }
        let name = if name.to_ascii_lowercase().ends_with(".exe") {
            name.to_owned()
        } else {
            format!("{name}.exe")
        };
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            names.push(name);
        }
    }
    names
}

/// NvAPI only promises the profile used at launch for a fully qualified path.
/// Its application key is a NUL-terminated NvAPI_UnicodeString, not a Win32 device path.
fn lookup_name(exe: &str) -> Result<String> {
    use std::path::{Component, Path, Prefix};

    let mut name = exe.replace('/', "\\");
    if name.starts_with(r"\\?\") && name.split('\\').any(|part| part.ends_with(['.', ' '])) {
        bail!("stripping the verbatim path prefix would change the executable name");
    }
    let path = Path::new(&name);
    match path.components().next() {
        Some(Component::Prefix(p)) if path.is_absolute() => match p.kind() {
            Prefix::VerbatimDisk(_) => name.replace_range(..4, ""),
            Prefix::VerbatimUNC(_, _) => name.replace_range(..8, r"\\"),
            Prefix::Disk(_) | Prefix::UNC(_, _) => (),
            _ => bail!("not a DOS or UNC executable path"),
        },
        Some(Component::Normal(_)) if !name.contains(['\\', ':']) => {
            if !name.to_ascii_lowercase().ends_with(".exe") {
                name.push_str(".exe");
            }
        }
        _ => bail!("use a full executable path or a bare executable name"),
    }
    if name.contains('\0') || name.encode_utf16().count() >= UNICODE_LEN {
        bail!("executable name does not fit the driver's {UNICODE_LEN}-unit NUL-terminated string");
    }
    Ok(name)
}

/// A full path as the driver looks it up (for `--exe`).
pub fn driver_key(exe: &str) -> Result<String> {
    lookup_name(exe)
}

pub fn own_path() -> Result<String> {
    let path = std::env::current_exe()?;
    lookup_name(path.to_str().context("executable path is not valid Unicode")?)
}

fn status_names(own: &str, extra: &[String]) -> Result<Vec<String>> {
    let mut names = vec![lookup_name(own)?];
    for exe in extra {
        let name = lookup_name(exe)?;
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            names.push(name);
        }
    }
    Ok(names)
}

/// What `install` does for one executable name.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// The name already resolves to our profile.
    Already,
    /// Add the name to our profile.
    Add,
    /// Set the heap in the profile the driver already applies to the name, which
    /// belongs to another program (`--foreign`); `--remove` restores it.
    SetIn(String),
    /// Leave it: the name belongs to this other profile and `--foreign` was not given.
    Refuse(String),
}

/// The driver keeps one profile per executable name (`EXECUTABLE_ALREADY_IN_USE`,
/// also for a full path or a `fileInFolder` entry made through NvAPI), and NVIDIA's
/// own profile for an unrelated game already lists `victory.exe`, the name Americas
/// gives custom builds. A name held by another program's profile is therefore only
/// changed where it is, and only when asked with `--foreign`.
///
/// `matched` is the name of the profile the driver matched for the name.
fn plan(matched: Option<&str>, foreign: bool) -> Step {
    match matched {
        None => Step::Add,
        Some(profile) if profile == PROFILE => Step::Already,
        Some(profile) if foreign => Step::SetIn(profile.to_owned()),
        Some(profile) => Step::Refuse(profile.to_owned()),
    }
}

/// What `--remove` does with a heap value found in another program's profile:
/// only one set by a user (not the driver's own value) is taken back.
#[derive(Debug, PartialEq, Eq)]
enum Undo {
    /// Nothing of ours to take back.
    Keep,
    /// Put back the value NVIDIA ships with that profile.
    RestoreDefault,
    /// The profile ships no value: delete the setting.
    Delete,
}

fn undo(user_set: bool, predefined_valid: bool) -> Undo {
    match (user_set, predefined_valid) {
        (false, _) => Undo::Keep,
        (true, true) => Undo::RestoreDefault,
        (true, false) => Undo::Delete,
    }
}

/// The name Americas gives a custom build's executable.
pub const AMERICAS_EXE: &str = "victory.exe";

type Session = *mut c_void;
type Handle = *mut c_void;

struct MatchedApp {
    profile: Handle,
    name: String,
}

/// Keep the path's match even if the basename used by `install` is ambiguous.
fn effective_application(
    exe: &str,
    mut find: impl FnMut(&str) -> Result<Option<MatchedApp>>,
) -> Result<(Option<MatchedApp>, bool)> {
    let effective = find(exe)?;
    let same_profile = exe.rsplit_once('\\').is_none_or(|(_, bare)| {
        find(bare).is_ok_and(|other| other.map(|a| a.profile) == effective.as_ref().map(|a| a.profile))
    });
    Ok((effective, same_profile))
}

struct Api {
    create_session: unsafe extern "C" fn(*mut Session) -> i32,
    destroy_session: unsafe extern "C" fn(Session) -> i32,
    load_settings: unsafe extern "C" fn(Session) -> i32,
    save_settings: unsafe extern "C" fn(Session) -> i32,
    find_profile: unsafe extern "C" fn(Session, *const u16, *mut Handle) -> i32,
    create_profile: unsafe extern "C" fn(Session, *mut Profile, *mut Handle) -> i32,
    delete_profile: unsafe extern "C" fn(Session, Handle) -> i32,
    create_application: unsafe extern "C" fn(Session, Handle, *mut c_void) -> i32,
    find_application: unsafe extern "C" fn(Session, *const u16, *mut Handle, *mut Application) -> i32,
    set_setting: unsafe extern "C" fn(Session, Handle, *mut Setting) -> i32,
    get_setting: unsafe extern "C" fn(Session, Handle, u32, *mut Setting) -> i32,
    get_profile_info: unsafe extern "C" fn(Session, Handle, *mut Profile) -> i32,
    delete_setting: unsafe extern "C" fn(Session, Handle, u32) -> i32,
    restore_setting: unsafe extern "C" fn(Session, Handle, u32) -> i32,
}

impl Api {
    fn load() -> Result<Self> {
        use windows_sys::Win32::System::LibraryLoader::{
            GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
        };
        let name: Vec<u16> = "nvapi64.dll\0".encode_utf16().collect();
        let module = unsafe {
            LoadLibraryExW(
                name.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            bail!("nvapi64.dll is not on this PC: no NVIDIA driver, nothing to do");
        }
        let query = unsafe { GetProcAddress(module, c"nvapi_QueryInterface".as_ptr().cast()) }
            .context("nvapi64.dll has no nvapi_QueryInterface")?;
        let query: unsafe extern "C" fn(u32) -> *mut c_void = unsafe { std::mem::transmute(query) };
        let get = |id: u32, what: &str| -> Result<*mut c_void> {
            let f = unsafe { query(id) };
            if f.is_null() {
                bail!("this NVIDIA driver does not give {what}")
            } else {
                Ok(f)
            }
        };
        let initialize = get(0x0150_E828, "NvAPI_Initialize")?;
        let status =
            unsafe { std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> i32>(initialize)() };
        if status != OK {
            bail!("NvAPI_Initialize failed ({status}): no NVIDIA card in use?");
        }
        unsafe {
            Ok(Self {
                create_session: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut Session) -> i32>(get(0x0694_D52E, "NvAPI_DRS_CreateSession")?),
                destroy_session: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session) -> i32>(get(0xDAD9_CFF8, "NvAPI_DRS_DestroySession")?),
                load_settings: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session) -> i32>(get(0x375D_BD6B, "NvAPI_DRS_LoadSettings")?),
                save_settings: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session) -> i32>(get(0xFCBC_7E14, "NvAPI_DRS_SaveSettings")?),
                find_profile: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, *const u16, *mut Handle) -> i32>(get(0x7E4A_9A0B, "NvAPI_DRS_FindProfileByName")?),
                create_profile: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, *mut Profile, *mut Handle) -> i32>(get(0xCC17_6068, "NvAPI_DRS_CreateProfile")?),
                delete_profile: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle) -> i32>(get(0x1709_3206, "NvAPI_DRS_DeleteProfile")?),
                create_application: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle, *mut c_void) -> i32>(get(0x4347_A9DE, "NvAPI_DRS_CreateApplication")?),
                find_application: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, *const u16, *mut Handle, *mut Application) -> i32>(get(0xEEE5_66B2, "NvAPI_DRS_FindApplicationByName")?),
                set_setting: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle, *mut Setting) -> i32>(get(0x577D_D202, "NvAPI_DRS_SetSetting")?),
                get_setting: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle, u32, *mut Setting) -> i32>(get(0x73BF_8338, "NvAPI_DRS_GetSetting")?),
                get_profile_info: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle, *mut Profile) -> i32>(get(0x61CD_6FD6, "NvAPI_DRS_GetProfileInfo")?),
                delete_setting: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle, u32) -> i32>(get(0xE4A2_6362, "NvAPI_DRS_DeleteProfileSetting")?),
                restore_setting: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle, u32) -> i32>(get(0x53F0_381E, "NvAPI_DRS_RestoreProfileDefaultSetting")?),
            })
        }
    }
}

struct Drs {
    api: Api,
    session: Session,
}

impl Drs {
    fn open() -> Result<Self> {
        let api = Api::load()?;
        let mut session: Session = std::ptr::null_mut();
        let status = unsafe { (api.create_session)(&mut session) };
        if status != OK {
            bail!("NvAPI_DRS_CreateSession failed ({status})");
        }
        let drs = Self { api, session };
        let status = unsafe { (drs.api.load_settings)(drs.session) };
        if status != OK {
            bail!("NvAPI_DRS_LoadSettings failed ({status})");
        }
        Ok(drs)
    }

    fn find_profile(&self, name: &str) -> Result<Option<Handle>> {
        let name = unicode(name);
        let mut handle: Handle = std::ptr::null_mut();
        match unsafe { (self.api.find_profile)(self.session, name.as_ptr(), &mut handle) } {
            OK => Ok(Some(handle)),
            PROFILE_NOT_FOUND => Ok(None),
            status => bail!("NvAPI_DRS_FindProfileByName failed ({status})"),
        }
    }

    fn application(&self, exe: &str) -> Result<Option<MatchedApp>> {
        let name = unicode(exe);
        let mut handle: Handle = std::ptr::null_mut();
        let mut app = zeroed::<Application>();
        app.version = version::<Application>(1);
        match unsafe { (self.api.find_application)(self.session, name.as_ptr(), &mut handle, &mut *app) } {
            OK => Ok(Some(MatchedApp { profile: handle, name: from_unicode(&app.app_name) })),
            EXECUTABLE_NOT_FOUND => Ok(None),
            status => bail!("NvAPI_DRS_FindApplicationByName({exe}) failed ({status})"),
        }
    }

    fn report_heap(&self, exe: &str, label: Option<&str>) -> Result<(Option<u32>, bool)> {
        let (app, same_profile) = effective_application(exe, |key| self.application(key))?;
        // A basename status row may be used to verify --mb, but never for a different profile.
        let label = label.unwrap_or_else(|| if same_profile { exe.rsplit('\\').next().unwrap_or(exe) } else { exe });
        let bytes = if let Some(app) = app {
            let name = self.profile_name(app.profile)?;
            let bytes = self.heap(app.profile)?;
            println!(
                "{label}: profile \"{name}\", matched application \"{}\" (lookup \"{exe}\"), shader heap {}",
                app.name, describe(bytes)
            );
            bytes
        } else {
            println!("{label}: in no profile, shader heap not set (the driver's 512 MiB); lookup \"{exe}\"");
            None
        };
        if !same_profile {
            eprintln!("{label}: the basename lookup did not identify the same profile. `nv-profile --mb` uses basenames; check the application's path in NVIDIA Profile Inspector instead.");
        }
        Ok((bytes.map(|b| b >> 20), same_profile))
    }

    fn profile_name(&self, handle: Handle) -> Result<String> {
        let mut info = zeroed::<Profile>();
        info.version = version::<Profile>(1);
        let status = unsafe { (self.api.get_profile_info)(self.session, handle, &mut *info) };
        if status != OK {
            bail!("NvAPI_DRS_GetProfileInfo failed ({status})");
        }
        Ok(from_unicode(&info.name))
    }

    fn heap(&self, profile: Handle) -> Result<Option<u32>> {
        let mut setting = zeroed::<Setting>();
        setting.version = version::<Setting>(1);
        match unsafe {
            (self.api.get_setting)(self.session, profile, SHADER_HEAP_SETTING, &mut *setting)
        } {
            OK => Ok(Some(u32::from_le_bytes(
                setting.current[..4].try_into().expect("4 bytes"),
            ))),
            SETTING_NOT_FOUND => Ok(None),
            status => bail!("NvAPI_DRS_GetSetting failed ({status})"),
        }
    }

    /// The heap setting in `profile`: whether a user set it, and whether the profile ships a value.
    fn heap_origin(&self, profile: Handle) -> Result<Option<(bool, bool)>> {
        let mut setting = zeroed::<Setting>();
        setting.version = version::<Setting>(1);
        match unsafe {
            (self.api.get_setting)(self.session, profile, SHADER_HEAP_SETTING, &mut *setting)
        } {
            OK => Ok(Some((setting.is_current_predefined == 0, setting.is_predefined_valid != 0))),
            SETTING_NOT_FOUND => Ok(None),
            status => bail!("NvAPI_DRS_GetSetting failed ({status})"),
        }
    }

    fn undo_heap(&self, profile: Handle, how: &Undo) -> Result<()> {
        let (call, status) = match how {
            Undo::Keep => return Ok(()),
            Undo::RestoreDefault => ("NvAPI_DRS_RestoreProfileDefaultSetting", unsafe {
                (self.api.restore_setting)(self.session, profile, SHADER_HEAP_SETTING)
            }),
            Undo::Delete => ("NvAPI_DRS_DeleteProfileSetting", unsafe {
                (self.api.delete_setting)(self.session, profile, SHADER_HEAP_SETTING)
            }),
        };
        if status != OK {
            return Err(write_failed(call, status));
        }
        Ok(())
    }

    fn set_heap(&self, profile: Handle, bytes: u32) -> Result<()> {
        let mut setting = zeroed::<Setting>();
        setting.version = version::<Setting>(1);
        setting.id = SHADER_HEAP_SETTING;
        setting.kind = 0; // NVDRS_DWORD_TYPE
        setting.current[..4].copy_from_slice(&bytes.to_le_bytes());
        let status = unsafe { (self.api.set_setting)(self.session, profile, &mut *setting) };
        if status != OK {
            return Err(write_failed("NvAPI_DRS_SetSetting", status));
        }
        Ok(())
    }

    fn create_profile(&self, name: &str) -> Result<Handle> {
        let mut profile = zeroed::<Profile>();
        profile.version = version::<Profile>(1);
        profile.name = *unicode(name);
        let mut handle: Handle = std::ptr::null_mut();
        let status = unsafe { (self.api.create_profile)(self.session, &mut *profile, &mut handle) };
        if status != OK {
            return Err(write_failed("NvAPI_DRS_CreateProfile", status));
        }
        Ok(handle)
    }

    fn add_app(&self, profile: Handle, exe: &str) -> Result<()> {
        let mut app = zeroed::<Application>();
        app.version = version::<Application>(1);
        app.app_name = *unicode(exe);
        app.friendly_name = *unicode(exe);
        let status = unsafe {
            (self.api.create_application)(self.session, profile, (&mut *app as *mut Application).cast())
        };
        if status != OK {
            let call = format!("NvAPI_DRS_CreateApplication({exe})");
            return Err(write_failed(&call, status));
        }
        Ok(())
    }

    /// Where the driver's match for `key` is not one of `profiles` with `bytes`, why.
    fn short_of(&self, key: &str, bytes: u32, profiles: &[String]) -> Result<Option<String>> {
        Ok(match self.application(key)? {
            None => Some("no profile matches it".to_owned()),
            Some(app) => {
                let name = self.profile_name(app.profile)?;
                let heap = self.heap(app.profile)?;
                if !profiles.contains(&name) {
                    Some(format!("the driver applies \"{name}\" (matched \"{}\")", app.name))
                } else if heap != Some(bytes) {
                    Some(format!("\"{name}\" matches, with the shader heap {}", describe(heap)))
                } else {
                    None
                }
            }
        })
    }

    fn delete_profile(&self, profile: Handle) -> Result<()> {
        let status = unsafe { (self.api.delete_profile)(self.session, profile) };
        if status != OK {
            return Err(write_failed("NvAPI_DRS_DeleteProfile", status));
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        match unsafe { (self.api.save_settings)(self.session) } {
            OK => Ok(()),
            status => Err(write_failed("NvAPI_DRS_SaveSettings", status)),
        }
    }
}

impl Drop for Drs {
    fn drop(&mut self) {
        unsafe { (self.api.destroy_session)(self.session) };
    }
}

fn describe(value: Option<u32>) -> String {
    match value {
        Some(bytes) => format!("{} MiB (0x{bytes:08X})", bytes >> 20),
        None => "not set (the driver's 512 MiB)".to_owned(),
    }
}

pub fn status(extra: &[String]) -> Result<()> {
    let names = status_names(&own_path()?, extra)?;
    let drs = Drs::open()?;
    for exe in names {
        drs.report_heap(&exe, None)?;
    }
    Ok(())
}

/// Effective heap in MiB (unset means driver default), and whether a basename write targets it.
/// An unavailable driver or failed lookup is unknown, not the 512 MiB default.
pub fn startup_heap(exe: Result<String>) -> Option<(Option<u32>, bool)> {
    let drs = Drs::open().ok()?;
    match exe.and_then(|key| drs.report_heap(&key, Some("nvidia         effective application"))) {
        Ok(read) => Some(read),
        Err(error) => {
            eprintln!("nvidia         effective shader heap unknown: {error}");
            None
        }
    }
}

/// `names` are bare executable names; `checks` are full paths whose effective
/// profile must carry the heap, in the driver's session before anything is saved
/// and again after saving.
pub fn install(mb: u32, names: &[String], checks: &[String], foreign: bool, dry_run: bool) -> Result<()> {
    if !SIZES_MB.contains(&mb) {
        bail!("--mb {mb}: use 1024 or 2048");
    }
    let bytes = bytes_of(mb);
    let drs = Drs::open()?;
    let ours = match drs.find_profile(PROFILE)? {
        Some(handle) => handle,
        None => drs.create_profile(PROFILE)?,
    };
    drs.set_heap(ours, bytes)?;
    let mut carriers = vec![PROFILE.to_owned()];
    for exe in names {
        let matched = drs.application(exe)?;
        let profile = matched.as_ref().map(|app| drs.profile_name(app.profile)).transpose()?;
        match plan(profile.as_deref(), foreign) {
            Step::Already => println!("{exe}: already in \"{PROFILE}\""),
            Step::Add => {
                drs.add_app(ours, exe)?;
                println!("{exe}: added to \"{PROFILE}\"");
            }
            Step::SetIn(name) => {
                let handle = matched.expect("a profile was matched").profile;
                let before = drs.heap(handle)?;
                drs.set_heap(handle, bytes)?;
                println!(
                    "{exe}: in the profile \"{name}\" of another program; the shader heap is set there (it was {}), and `--remove` puts it back",
                    describe(before)
                );
                if !carriers.contains(&name) {
                    carriers.push(name);
                }
            }
            Step::Refuse(name) => println!(
                "{exe}: in the profile \"{name}\", which belongs to another program: not changed (--foreign sets the heap there; --remove puts it back)"
            ),
        }
    }
    for key in checks {
        if let Some(why) = drs.short_of(key, bytes, &carriers)? {
            bail!("{key}: {why}; nothing was saved, the driver's settings are as they were");
        }
        println!("{key}: will start with the shader heap at {mb} MiB");
    }
    if dry_run {
        println!("--dry-run: nothing saved");
        return Ok(());
    }
    drs.save()?;
    drop(drs);
    // Read back from the saved settings, as a new launch will see them.
    let drs = Drs::open()?;
    for key in checks {
        if let Some(why) = drs.short_of(key, bytes, &carriers)? {
            bail!("{key}: after saving, {why}. `larp nv-profile --remove` takes it back.");
        }
    }
    println!(
        "shader heap set to {mb} MiB. Start the game again for it to apply; `larp nv-profile --remove` takes it away."
    );
    Ok(())
}

/// Delete our profile, and take back a heap set by a user in another program's
/// profile that holds one of `names` (where `--foreign` put it).
pub fn remove(names: &[String]) -> Result<()> {
    let drs = Drs::open()?;
    let mut changed = false;
    for exe in names {
        let Some(app) = drs.application(exe)? else { continue };
        let name = drs.profile_name(app.profile)?;
        if name == PROFILE {
            continue;
        }
        let how = match drs.heap_origin(app.profile)? {
            Some((user_set, predefined_valid)) => undo(user_set, predefined_valid),
            None => Undo::Keep,
        };
        if how != Undo::Keep {
            drs.undo_heap(app.profile, &how)?;
            println!("{exe}: the shader heap in \"{name}\" is back to the driver's own ({how:?})");
            changed = true;
        }
    }
    match drs.find_profile(PROFILE)? {
        Some(handle) => {
            drs.delete_profile(handle)?;
            println!("removed the profile \"{PROFILE}\"; the driver's own settings apply again");
            changed = true;
        }
        None => println!("there is no profile \"{PROFILE}\""),
    }
    if changed {
        drs.save()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_distinguishes_two_installations_from_the_bare_name() {
        let own = r"C:\Games\larp.exe";
        let extra = [r"D:\Games\larp.exe".to_owned(), "larp.exe".to_owned()];
        assert_eq!(status_names(own, &extra).unwrap(), [own, r"D:\Games\larp.exe", "larp.exe"]);
        assert_eq!(exe_names(Some(own), &extra), ["larp.exe"]); // --mb still registers basenames
    }

    #[test]
    fn driver_keys_use_dos_and_unc_paths_without_verbatim_prefixes() {
        for (input, expected) in [
            (r"\\?\C:\Games ü\larp.exe", r"C:\Games ü\larp.exe"),
            ("C:/Games ü/larp.exe", r"C:\Games ü\larp.exe"),
            (r"\\?\UNC\server\share\larp.exe", r"\\server\share\larp.exe"),
            ("//server/share/larp.exe", r"\\server\share\larp.exe"),
            ("runner", "runner.exe"),
        ] {
            assert_eq!(lookup_name(input).unwrap(), expected);
        }
        for invalid in [r"C:larp.exe", r"\Games\larp.exe", r"\\.\pipe\larp", r"\\?\GLOBALROOT\Device\larp", r"\\?\C:\Games.\larp.exe", "foo\0bar.exe"] {
            assert!(lookup_name(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn a_driver_key_needs_room_for_its_utf16_terminator() {
        let fits = format!("C:\\{}🦀.exe", "a".repeat(2038)); // 2047 UTF-16 units
        assert_eq!(lookup_name(&fits).unwrap(), fits);
        assert!(lookup_name(&format!("{fits}x")).is_err());
    }

    #[test]
    fn the_effective_match_is_not_replaced_by_the_install_targets_match() {
        let path = r"C:\Games\larp.exe";
        let app = |id, name: &str| MatchedApp { profile: std::ptr::without_provenance_mut(id), name: name.to_owned() };
        for (actual, bare, same) in [(1, 2, false), (2, 1, false), (1, 1, true), (0, 1, false), (1, 0, false), (0, 0, true)] {
            let (found, can_install) = effective_application(path, |key| {
                let id = if key == path { actual } else { assert_eq!(key, "larp.exe"); bare };
                Ok((id != 0).then(|| app(id, key)))
            }).unwrap();
            assert_eq!(found.as_ref().map(|a| a.name.as_str()), (actual != 0).then_some(path));
            assert_eq!(can_install, same);
        }
        let (found, can_install) = effective_application(path, |key| {
            if key == path { Ok(Some(app(1, path))) } else { bail!("ambiguous basename") }
        }).unwrap();
        assert_eq!(found.unwrap().name, path);
        assert!(!can_install);
        assert!(effective_application(path, |_| bail!("effective lookup failed")).is_err());
    }

    #[test]
    fn another_programs_profile_is_changed_only_when_asked() {
        // NVIDIA's profile for an unrelated game lists victory.exe, Americas' name.
        assert_eq!(plan(Some("The Culling"), false), Step::Refuse("The Culling".to_owned()));
        assert_eq!(plan(Some("The Culling"), true), Step::SetIn("The Culling".to_owned()));
        assert_eq!(plan(Some(PROFILE), true), Step::Already);
        assert_eq!(plan(None, false), Step::Add);
    }

    #[test]
    fn remove_takes_back_only_a_value_a_user_set() {
        assert_eq!(undo(false, true), Undo::Keep);
        assert_eq!(undo(false, false), Undo::Keep);
        assert_eq!(undo(true, true), Undo::RestoreDefault);
        assert_eq!(undo(true, false), Undo::Delete);
    }

    #[test]
    fn a_second_profile_for_a_name_explains_itself() {
        let refused = write_failed("NvAPI_DRS_CreateApplication(victory.exe)", EXECUTABLE_ALREADY_IN_USE).to_string();
        assert!(refused.contains("one profile per executable name"), "{refused}");
    }

    #[test]
    fn a_refused_write_asks_for_an_administrator_prompt() {
        let refused = write_failed("NvAPI_DRS_SetSetting", INVALID_USER_PRIVILEGE).to_string();
        assert!(refused.contains("administrator prompt"), "{refused}");
        assert!(refused.starts_with("NvAPI_DRS_SetSetting"), "{refused}");
        let other = write_failed("NvAPI_DRS_SetSetting", SETTING_NOT_FOUND).to_string();
        assert_eq!(other, "NvAPI_DRS_SetSetting failed (-160)");
    }
}

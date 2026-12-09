# Registers this fork in an Americas Launcher 2.5.x Custom Runner slot.
# Run only while the launcher and runners are closed. No game is started.
[CmdletBinding()]
param(
    [ValidateSet('custom','custom2','custom3')][string]$Slot = 'custom',
    [string]$RuntimeFolder,
    [string]$CacheDir,
    [string]$DataDir,
    [string]$ConfigRoot = (Join-Path $env:LOCALAPPDATA 'AmericasLauncher'),
    [switch]$AllowExternalDataDir
)
$ErrorActionPreference = 'Stop'
$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$configPath = Join-Path $ConfigRoot 'config.json'
if (!(Test-Path -LiteralPath $configPath)) { throw 'Open Americas Launcher and select your game folder first.' }
if (Get-Process AmericasLauncher -ErrorAction SilentlyContinue) { throw 'Close Americas Launcher first so it cannot overwrite the registration.' }
$config = Get-Content -LiteralPath $configPath -Raw | ConvertFrom-Json
$runnersRoot = if ($config.CustomRunnersDir) { $config.CustomRunnersDir } else { $ConfigRoot }
$expected = [IO.Path]::GetFullPath((Join-Path $runnersRoot "sources\$Slot"))
if ($expected.TrimEnd('\') -ne $repo.TrimEnd('\')) {
    throw "Clone the fork into $expected first, or run this script from the source downloaded by Americas. Current source: $repo"
}
$bin = Join-Path $repo 'target\release'
$exe = Join-Path $bin 'victory.exe'
if (!(Test-Path -LiteralPath $exe)) { throw 'Build this Custom Runner in Americas first, or extract the release ZIP into its source folder.' }
$active = @(Get-Process -ErrorAction SilentlyContinue | Where-Object {$_.ProcessName -match '^(larp|victory|larp-upstream|darner)$'})
if ($active.Count) { throw 'Close the running compatibility layer before setup.' }
if (!$config.GameFolder -or !$config.GameExe -or !(Test-Path -LiteralPath $config.GameExe)) { throw 'Select a valid game folder and executable in Americas Settings first.' }
if (!$CacheDir) { $CacheDir = Join-Path $env:LOCALAPPDATA 'DiegosVibeCodas\cache' }
if (!$DataDir) { $DataDir = Join-Path $env:LOCALAPPDATA 'DiegosVibeCodas\data' }
$CacheDir = [IO.Path]::GetFullPath($CacheDir)
$DataDir = [IO.Path]::GetFullPath($DataDir)
$dataParent = $DataDir.TrimEnd('\') + '\'
if (!$AllowExternalDataDir -and !$dataParent.StartsWith([IO.Path]::GetFullPath((Join-Path $env:LOCALAPPDATA 'DiegosVibeCodas')).TrimEnd('\')+'\',[StringComparison]::OrdinalIgnoreCase)) {
    throw 'An external data directory requires -AllowExternalDataDir. It must contain your intended private copy of saves.'
}
function Set-Property($object, [string]$name, $value) {
    if ($object.PSObject.Properties[$name]) { $object.$name = $value }
    else { $object | Add-Member -NotePropertyName $name -NotePropertyValue $value }
}
function Write-Utf8([string]$path, [string]$text) {
    [IO.File]::WriteAllText($path,$text,[Text.UTF8Encoding]::new($false))
}
function Backup-File([string]$path, [string]$folder) {
    if (Test-Path -LiteralPath $path) {
        $copy = Join-Path $folder ([IO.Path]::GetFileName($path))
        Copy-Item -LiteralPath $path -Destination $copy
        if ((Get-FileHash -LiteralPath $path).Hash -ne (Get-FileHash -LiteralPath $copy).Hash) { throw "Backup verification failed: $path" }
    }
}
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss-fff'
$backup = Join-Path $ConfigRoot "dvc-backups\$stamp"
New-Item -ItemType Directory -Path $backup -Force | Out-Null
$optionsPath = Join-Path $ConfigRoot 'launch-options.json'
Backup-File $configPath $backup
Backup-File $optionsPath $backup
# Dependencies come from an official, pinned upstream FULL archive. Its runner
# executable is deliberately NOT copied over our custom executable.
$temp = $null
try {
    if (!$RuntimeFolder) {
        $temp = Join-Path ([IO.Path]::GetTempPath()) ('dvc-runtime-' + [guid]::NewGuid().ToString('N'))
        New-Item -ItemType Directory -Path $temp | Out-Null
        $zip = Join-Path $temp 'upstream-runtime.zip'
        $url = 'https://github.com/larpcity/larp/releases/download/v1.3.0/larp-v1.3.0-windows-FULL.zip'
        Write-Host 'Downloading official v1.3.0 runtime dependencies (about 127 MB)...'
        Invoke-WebRequest -Uri $url -OutFile $zip -UseBasicParsing
        if ((Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash -ne '4b8e5aa91feb90ff199679624efef402dc9864d11773533fc7d075d734873be7') { throw 'Upstream archive checksum mismatch.' }
        $unpacked = Join-Path $temp 'unpacked'
        Expand-Archive -LiteralPath $zip -DestinationPath $unpacked
        $candidates = @(Get-ChildItem -LiteralPath $unpacked -Recurse -File -Filter larp.exe)
        if ($candidates.Count -ne 1) { throw 'Unexpected upstream archive layout.' }
        $RuntimeFolder = $candidates[0].DirectoryName
    } elseif (Test-Path -LiteralPath (Join-Path $RuntimeFolder 'bin\larp.exe')) {
        $RuntimeFolder = Join-Path $RuntimeFolder 'bin'
    }
    foreach ($name in @('D3D12','dlss','fsr','msvcp140.dll','vcruntime140.dll','vcruntime140_1.dll')) {
        $origin = Join-Path $RuntimeFolder $name
        if (!(Test-Path -LiteralPath $origin)) { throw "Missing runtime dependency: $origin" }
        if ([IO.Path]::GetFullPath($origin) -ne [IO.Path]::GetFullPath((Join-Path $bin $name))) {
            if (Test-Path -LiteralPath $origin -PathType Container) {
                $dest = Join-Path $bin $name
                New-Item -ItemType Directory -Force -Path $dest | Out-Null
                foreach ($f in Get-ChildItem -LiteralPath $origin -File -Recurse) {
                    $relative = $f.FullName.Substring(([IO.Path]::GetFullPath($origin)).Length+1)
                    $target = Join-Path $dest $relative
                    New-Item -ItemType Directory -Force -Path (Split-Path $target -Parent) | Out-Null
                    Copy-Item -LiteralPath $f.FullName -Destination $target
                    if ((Get-FileHash -LiteralPath $f.FullName).Hash -ne (Get-FileHash -LiteralPath $target).Hash) { throw 'Dependency copy mismatch.' }
                }
            } else {
                $target = Join-Path $bin $name
                Copy-Item -LiteralPath $origin -Destination $target
                if ((Get-FileHash -LiteralPath $origin).Hash -ne (Get-FileHash -LiteralPath $target).Hash) { throw 'Dependency copy mismatch.' }
            }
        }
    }
    $replace = Join-Path $repo 'target\shader-replace'
    if (!(Test-Path -LiteralPath $replace)) { $replace = Join-Path $RuntimeFolder 'shader-replace' }
    $replaceDest = Join-Path $bin 'shader-replace'
    New-Item -ItemType Directory -Force -Path $replaceDest | Out-Null
    foreach ($f in Get-ChildItem -LiteralPath $replace -File -Recurse) {
        $relative = $f.FullName.Substring(([IO.Path]::GetFullPath($replace)).Length+1)
        $target = Join-Path $replaceDest $relative
        New-Item -ItemType Directory -Force -Path (Split-Path $target -Parent) | Out-Null
        if ($f.FullName -ne $target) { Copy-Item -LiteralPath $f.FullName -Destination $target }
        if ((Get-FileHash -LiteralPath $f.FullName).Hash -ne (Get-FileHash -LiteralPath $target).Hash) { throw 'Replacement shader copy mismatch.' }
    }
} finally {
    if ($temp -and (Test-Path -LiteralPath $temp)) {
        $resolved = [IO.Path]::GetFullPath($temp)
        $tempRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\')+'\'
        if (!$resolved.StartsWith($tempRoot,[StringComparison]::OrdinalIgnoreCase) -or ([IO.Path]::GetFileName($resolved) -notmatch '^dvc-runtime-[0-9a-f]{32}$')) { throw 'Refusing unsafe temporary cleanup path.' }
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}
$titleData = Join-Path $DataDir '7952987A'
New-Item -ItemType Directory -Force -Path $titleData,$CacheDir | Out-Null
$settings = Join-Path $titleData 'settings.ini'
if (!(Test-Path -LiteralPath $settings)) {
    Write-Utf8 $settings "[picture]`nresolution = 1920x1080`nframe_rate = 30`nupscaler = dlss`nupscaler_mode = performance`nframe_generation = off`nreflex = on`ntexture_detail = full`nmotion_blur = off`n"
}
$head = (& git -C $repo rev-parse --short HEAD).Trim()
if ($LASTEXITCODE) { throw 'Cannot identify the source revision.' }
Set-Property $config 'CustomRunnerNames' $(if ($config.CustomRunnerNames) { $config.CustomRunnerNames } else { [pscustomobject]@{} })
Set-Property $config.CustomRunnerNames $Slot "Diego's Vibe Codas"
$urlKey = switch ($Slot) { 'custom2' {'CustomRunner2GitUrl'} 'custom3' {'CustomRunner3GitUrl'} default {'CustomRunnerGitUrl'} }
Set-Property $config $urlKey 'https://github.com/dsvipeer/Diegos-Vibe-Codas'
foreach ($key in @('ConsoleMode','SeriesS','RunnerGpu','InstalledVersions')) {
    if (!$config.$key) { Set-Property $config $key ([pscustomobject]@{}) }
}
# 2.5.5 hardcodes the GUI console selector to off. Pass the choice explicitly;
# older versions that honor this field must not append a duplicate --console.
Set-Property $config.ConsoleMode $Slot 'off'
Set-Property $config.SeriesS $Slot $true
Set-Property $config.RunnerGpu $Slot 'nvidia'
Set-Property $config.InstalledVersions $Slot $head
Set-Property $config 'SelectedRunnerId' $Slot
Set-Property $config 'OneClickRunnerId' $Slot
$store = if (Test-Path -LiteralPath $optionsPath) { Get-Content -LiteralPath $optionsPath -Raw | ConvertFrom-Json } else { [pscustomobject]@{} }
if (!$store.runners) { Set-Property $store 'runners' ([pscustomobject]@{}) }
$envOptions = [ordered]@{
    LARP_GAME_DIR = '{gameFolder}'
    LARP_CACHE_DIR = $CacheDir
    LARP_DATA_DIR = $DataDir
    LARP_DLSS_PATH = '{sourceDir}\target\release\dlss'
    LARP_FSR_PATH = '{sourceDir}\target\release\fsr'
    LARP_SHADER_REPLACE = '{sourceDir}\target\release\shader-replace'
    LARP_DS_TRIGGERS = '0'
    LARP_DS_TRIGGER_STRENGTH = 'off'
    LARP_DS_HAPTICS = '0'
    LARP_PERF_OVERLAY = 'medium'
    LARP_PROMPTS = 'auto'
    LARP_TRAINER = '1'
    LARP_KEEP_WORLD_LOAD = '1'
    LARP_HOST_NAME = 'larp.exe'
    LARP_SKIP_INTRO = '1'
    LARP_PRELOAD_THREADS = ''
    LARP_PRELOAD_CPU = ''
}
$previous = $store.runners.$Slot
$mergedEnv = if ($previous -and $previous.env) { $previous.env } else { [pscustomobject]@{} }
foreach ($key in $envOptions.Keys) { Set-Property $mergedEnv $key $envOptions[$key] }
$extra = if ($previous -and $previous.extraArgs) { $previous.extraArgs } else { '' }
if ($extra -notmatch '(^|\s)--console(?:\s|=)') { $extra = ('--console series-s ' + $extra).Trim() }
Set-Property $store.runners $Slot ([pscustomobject]@{env=$mergedEnv;extraArgs=$extra})
Write-Utf8 $optionsPath ($store | ConvertTo-Json -Depth 20)
Write-Utf8 $configPath ($config | ConvertTo-Json -Depth 20)
Write-Host "Registered Diego's Vibe Codas in $Slot. Configuration backup: $backup"
Write-Host 'Open Americas Launcher, select Diego''s Vibe Codas and click Launch Game when ready.'
Write-Host 'No game was launched. Existing settings and other Custom Runner slots were preserved.'

param(
    [string]$SteamVrPath = "${env:ProgramFiles(x86)}\Steam\steamapps\common\SteamVR"
)

$DriverDir = Join-Path $PSScriptRoot "phonevr"
if (-not (Test-Path (Join-Path $DriverDir "driver.vrdrivermanifest"))) {
    $DriverDir = Join-Path $PSScriptRoot "pc-driver\resources\phonevr"
}

if (-not (Test-Path (Join-Path $DriverDir "driver.vrdrivermanifest"))) {
    Write-Error "driver.vrdrivermanifest not found in $DriverDir"
    exit 1
}

$VrPathReg = Join-Path $SteamVrPath "bin\win64\vrpathreg.exe"
if (-not (Test-Path $VrPathReg)) {
    Write-Error "vrpathreg.exe not found at $VrPathReg. Pass -SteamVrPath <path>."
    exit 1
}

$DllPath = Join-Path $DriverDir "bin\win64\driver_phonevr.dll"
if (-not (Test-Path $DllPath)) {
    Write-Error "driver_phonevr.dll not found at $DllPath."
    exit 1
}

& $VrPathReg adddriver $DriverDir
if ($LASTEXITCODE -ne 0) {
    Write-Error "vrpathreg.exe adddriver failed with exit code $LASTEXITCODE"
    exit $LASTEXITCODE
}
Write-Host "Registered PhoneVR driver in SteamVR: $DriverDir"

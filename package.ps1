# Builds the Windows release deliverable: one installer,
# dist\progressionupdt-<version>-windows-x86_64-setup.exe.
# Needs Rust (MSVC toolchain) and Inno Setup 6.
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$version = [regex]::Match((Get-Content src\app_meta.rs -Raw), 'APP_VERSION: &str = "([^"]+)"').Groups[1].Value
cargo build --release
if ($LASTEXITCODE) { exit $LASTEXITCODE }
$iscc = @($env:ProgramFiles, ${env:ProgramFiles(x86)}, "$env:LOCALAPPDATA\Programs") |
    ForEach-Object { Get-ChildItem "$_\Inno Setup *\ISCC.exe" -ErrorAction SilentlyContinue } |
    Select-Object -Last 1 -ExpandProperty FullName
if (-not $iscc) { throw 'Inno Setup (ISCC.exe) not found' }
& $iscc /Q "/DVersion=$version" installer.iss
exit $LASTEXITCODE

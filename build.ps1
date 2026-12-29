# Builds the dock, the hook DLL and the one-file installer into dist\.
$ErrorActionPreference = 'Stop'
# The build machine's folders (they hold the user name) stay out of the exe files.
$env:CARGO_ENCODED_RUSTFLAGS = @('-C', 'target-feature=+crt-static', "--remap-path-prefix=$env:USERPROFILE=~", "--remap-path-prefix=$PSScriptRoot=LiqWin") -join [char]0x1f
foreach ($dir in '.', 'hookdll', 'installer') {
    Push-Location (Join-Path $PSScriptRoot $dir)
    try { cargo build --release; if ($LASTEXITCODE) { throw "build failed: $dir" } } finally { Pop-Location }
}
New-Item -ItemType Directory -Force (Join-Path $PSScriptRoot 'dist') | Out-Null
Copy-Item (Join-Path $PSScriptRoot 'installer\target\release\lgw_setup.exe') (Join-Path $PSScriptRoot 'dist\LiqWin-Setup.exe') -Force

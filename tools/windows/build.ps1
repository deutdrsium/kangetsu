#requires -Version 7.4
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Push-Location "$PSScriptRoot\..\.."
try {
    $env:MSYSTEM = 'UCRT64'
    $env:PATH = "C:\msys64\ucrt64\bin;$HOME\.cargo\bin;$env:PATH;C:\msys64\usr\bin"
    $env:RUSTFLAGS = ''
    $env:DANDANAPI_SECRET_KEY = 'testing'
    $env:CARGO_TARGET_DIR = "$PWD\target"
    $env:RUSTUP_TOOLCHAIN = '1.100.1-x86_64-pc-windows-gnu'
    & C:\msys64\usr\bin\bash.exe tools/windows/build-gtk.sh
    cargo.exe build --release --locked
    & C:\msys64\usr\bin\bash.exe tools/windows/package.sh
    Push-Location dist
    try {
        Remove-Item kangetsu-portable.zip -Force -ErrorAction SilentlyContinue
        7z.exe a -tzip -mx=5 kangetsu-portable.zip kangetsu-portable
        7z.exe t kangetsu-portable.zip
    } finally { Pop-Location }
} finally { Pop-Location }

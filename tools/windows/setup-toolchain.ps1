#requires -Version 7.4
param([switch]$PackagesInstalled)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$msys = 'C:\msys64'
$env:MSYSTEM = 'UCRT64'
$env:PATH = "$HOME\.cargo\bin;$env:PATH"
$cache = Join-Path $env:TEMP 'kangetsu-build'
New-Item -ItemType Directory -Force $cache | Out-Null

function Get-VerifiedFile($url, $hash) {
    $file = Join-Path $cache (Split-Path $url -Leaf)
    if (!(Test-Path $file) -or (Get-FileHash $file).Hash -ne $hash) {
        curl.exe --fail --location --retry 3 --output $file $url
    }
    if ((Get-FileHash $file).Hash -ne $hash) { throw "SHA256 mismatch for $file" }
    return $file
}

if (!$PackagesInstalled) {
    if (!(Test-Path "$msys\usr\bin\bash.exe")) {
        winget install --id MSYS2.MSYS2 -e --version 20260927 --source winget --silent --accept-package-agreements --accept-source-agreements --location $msys
    }
    # The runtime update can terminate its own shell. Finish in a fresh session.
    & "$msys\usr\bin\bash.exe" -lc 'pacman -Syu --noconfirm'
    & "$msys\usr\bin\bash.exe" -lc 'pacman -Syu --noconfirm && pacman -S --noconfirm --needed curl patch mingw-w64-ucrt-x86_64-{pkgconf,libadwaita,gstreamer,glib2,gst-plugins-base,gst-plugins-good,gst-plugins-bad,gst-plugins-ugly,gst-libav,gcc,gettext-tools,meson,sassc,shaderc,vulkan-headers}'
}
if (!(Get-Command rustup.exe -ErrorAction SilentlyContinue)) {
    $init = Get-VerifiedFile 'https://static.rust-lang.org/rustup/archive/1.29.3/x86_64-pc-windows-msvc/rustup-init.exe' '38027d51d69a5d05493627a0634dbea52d6cd793c8f072d2373d3f4163eec7db'
    & $init -y --profile minimal --default-host x86_64-pc-windows-gnu --default-toolchain stable --no-modify-path
}
rustup toolchain install stable-x86_64-pc-windows-gnu --profile minimal
rustup toolchain install 1.100.1-x86_64-pc-windows-gnu --profile minimal
$mpv = Get-VerifiedFile 'https://github.com/shinchiro/mpv-winbuild-cmake/releases/download/20261210/mpv-dev-x86_64-20261210-git-afd386480c.7z' '9f7cb0c52e4e1297aa5ab2e33fe59273b81646a8d93b9361042d8d4c875d3af5'
7z.exe x -y $mpv "-o$cache\libmpv"
Copy-Item "$cache\libmpv\libmpv.dll.a" "$msys\ucrt64\lib\" -Force
Copy-Item "$cache\libmpv\libmpv-2.dll" "$msys\ucrt64\bin\" -Force
Copy-Item "$cache\libmpv\include\mpv" "$msys\ucrt64\include\" -Recurse -Force

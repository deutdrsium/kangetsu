#!/usr/bin/env bash
# Build a private GTK runtime without replacing the MSYS2 SDK or its GTK users.
set -euo pipefail
export PATH=/ucrt64/bin:/usr/bin
version=4.25.1
archive=gtk-$version.tar.xz
sha=223e0aaa0b483e65660bbddea2b2ffb278868d954b7558cc794cd7a847b3a158
prefix=$PWD/target/gtk/install
fix=$PWD/tools/windows/gtk-win32-dpi.patch
wheel=$PWD/tools/windows/gtk-win32-wheel.patch
# Invalidate local and CI builds when the recipe or native dependencies change.
key=$({ sha256sum "$0" tools/windows/gtk-win32-{dpi,wheel}.patch; pacman -Q | grep '^mingw-w64-ucrt-x86_64-'; } | sha256sum | cut -d' ' -f1)
if [[ ${1:-} == --cache-key ]]; then
    echo "$key"
    exit 0
fi
if [[ -f $prefix/bin/libgtk-4-1.dll && -f $prefix/build-key && $(<"$prefix/build-key") == "$key" ]]; then
    echo "Using cached GTK $version"
    exit 0
fi

mkdir -p target/gtk
cd target/gtk
if ! echo "$sha  $archive" | sha256sum --check --status 2>/dev/null; then
    curl --fail --location --retry 3 --output "$archive" "https://download.gnome.org/sources/gtk/${version%.*}/$archive"
fi
echo "$sha  $archive" | sha256sum --check
rm -rf build install "gtk-$version"
tar xf "$archive"
patch --fuzz=0 -d "gtk-$version" -p1 < "$fix"
patch --fuzz=0 -d "gtk-$version" -p1 < "$wheel"
meson setup build "gtk-$version" --prefix="$prefix" --buildtype=release --strip --wrap-mode=nodownload \
    -Dbuild-examples=false -Dbuild-demos=false -Dbuild-tests=false -Dbuild-testsuite=false -Dintrospection=disabled
# Ninja defaults to CPU count + 2, which can exhaust commit space on Windows.
jobs=$(nproc)
if ((jobs > 8)); then jobs=8; fi
meson compile -C build -j "$jobs"
meson install -C build --no-rebuild --quiet
cp "gtk-$version/COPYING" "$fix" "$wheel" install/
echo "$sha  $archive" > install/source.sha256
echo "$key" > install/build-key

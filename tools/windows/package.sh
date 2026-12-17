#!/usr/bin/env bash
set -euo pipefail
export PATH=/ucrt64/bin:/usr/bin
root=$PWD
app=io.github.deutdrsium.kangetsu
out=dist/kangetsu-portable
rm -rf "$out"
mkdir -p "$out"
cd "$out"
mkdir -p bin lib/{gio/modules,gstreamer-1.0} libexec/gstreamer-1.0 share/glib-2.0/schemas
cp "$root/target/release/tsukimi.exe" bin/Kangetsu.exe
cp /ucrt64/bin/{gdbus.exe,libepoxy-0.dll,libmpv-2.dll} bin/
cp /ucrt64/libexec/gstreamer-1.0/gst-plugin-scanner.exe libexec/gstreamer-1.0/
cp /ucrt64/lib/gstreamer-1.0/*.dll lib/gstreamer-1.0/
cp /ucrt64/lib/gio/modules/*.dll lib/gio/modules/
gio-querymodules.exe lib/gio/modules
cp -r /ucrt64/lib/gdk-pixbuf-2.0 lib/
find lib/gdk-pixbuf-2.0 -type f ! -name '*.dll' -delete
gdk-pixbuf-query-loaders.exe > lib/gdk-pixbuf-2.0/2.10.0/loaders.cache

cp -r /ucrt64/share/{icons,licenses} share/
mkdir -p share/icons/hicolor/scalable/apps
cp "$root/resources/icons/moe.tsuna.tsukimi.svg" "share/icons/hicolor/scalable/apps/$app.svg"
gtk4-update-icon-cache.exe -f share/icons/hicolor
cp -r "$root/target/i18n/locale" share/
while read -r lang; do
    test -f "share/locale/$lang/LC_MESSAGES/tsukimi.mo"
done < <(tr -d '\r' < "$root/po/LINGUAS" | grep -v '^$')
(cd /ucrt64/share && cp --parents locale/*/LC_MESSAGES/{glib20,gtk40,libadwaita,gstreamer-1.0}.mo "$OLDPWD/share/")
cp /ucrt64/share/glib-2.0/schemas/*.xml "$root/resources/$app.gschema.xml" share/glib-2.0/schemas/
glib-compile-schemas.exe --strict share/glib-2.0/schemas
cp "$root/LICENSE" .
pacman -Q | grep '^mingw-w64-ucrt-x86_64-' > msys2-packages.txt

# Include indirect imports of each plugin and helper, including the scanner.
find bin lib libexec -type f \( -name '*.dll' -o -name '*.exe' \) -print0 |
    xargs -0 -n1 -P4 ldd > ../ldd.txt
if grep -i 'not found' ../ldd.txt; then exit 1; fi
awk '$3 ~ /^\/ucrt64\/bin\/.*\.[dD][lL][lL]$/ {print $3}' ../ldd.txt |
    sort -u | xargs -r cp -t bin/
test -f bin/libgtk-4-1.dll

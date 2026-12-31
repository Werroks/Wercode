#!/bin/sh
# Makes Wercode.app from the Apple silicon and Intel release builds, and packs
# it twice: a disk image for people, an archive for the app's own updates.
#   sh packaging/macos/bundle.sh 0.1.0
#
# With these in the environment the app and the disk image are signed with a
# Developer ID and notarized by Apple; with none of them the app gets only an
# ad-hoc signature:
#   MACOS_CERTIFICATE           the certificate and its key, a .p12 in base64
#   MACOS_CERTIFICATE_PASSWORD  the password of that .p12
#   APPLE_API_KEY               an App Store Connect key, the text of the .p8
#   APPLE_API_KEY_ID, APPLE_API_ISSUER
set -eu
version="$1"
root="$(cd "$(dirname "$0")/../.." && pwd)"
out="$root/dist"
app="$out/Wercode.app"
mkdir -p "$out"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

lipo -create -output "$app/Contents/MacOS/wercode" \
    "$root/target/aarch64-apple-darwin/release/wercode" \
    "$root/target/x86_64-apple-darwin/release/wercode"
# Halves copied from elsewhere may have lost this.
chmod 755 "$app/Contents/MacOS/wercode"
sed "s/@VERSION@/$version/g" "$root/packaging/macos/Info.plist" > "$app/Contents/Info.plist"

# Every icon size macOS asks for, from one large picture.
iconset="$out/wercode.iconset"
rm -rf "$iconset"
mkdir -p "$iconset"
picture="$root/assets/brand/wercode-macos.png"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" "$picture" --out "$iconset/icon_${size}x${size}.png" > /dev/null
    double=$((size * 2))
    sips -z "$double" "$double" "$picture" --out "$iconset/icon_${size}x${size}@2x.png" > /dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/wercode.icns"
rm -rf "$iconset"

if [ -n "${MACOS_CERTIFICATE:-}" ]; then
    : "${MACOS_CERTIFICATE_PASSWORD:?}" "${APPLE_API_KEY:?}" "${APPLE_API_KEY_ID:?}" "${APPLE_API_ISSUER:?}"
    # The certificate lives in a keychain of its own, gone when this ends.
    secrets="$(mktemp -d)"
    keychain="$secrets/signing.keychain-db"
    trap 'security delete-keychain "$keychain" 2> /dev/null || true; rm -rf "$secrets"' EXIT
    keychain_password="$(uuidgen)"
    security create-keychain -p "$keychain_password" "$keychain"
    security set-keychain-settings -lut 21600 "$keychain"
    security unlock-keychain -p "$keychain_password" "$keychain"
    printf '%s' "$MACOS_CERTIFICATE" | base64 --decode > "$secrets/certificate.p12"
    security import "$secrets/certificate.p12" -k "$keychain" -f pkcs12 \
        -P "$MACOS_CERTIFICATE_PASSWORD" -T /usr/bin/codesign > /dev/null
    # Lets codesign use the key without a window asking for permission.
    security set-key-partition-list -S apple-tool:,apple: -s -k "$keychain_password" "$keychain" > /dev/null
    # codesign looks for the chain of the certificate only in listed keychains.
    security list-keychains -d user -s "$keychain" login.keychain-db
    # By its hash, not its name: the log is public.
    identity="$(security find-identity -v -p codesigning "$keychain" | awk '/Developer ID Application/ { print $2; exit }')"
    if [ -z "$identity" ]; then
        echo "The .p12 holds no valid Developer ID Application certificate with its key." >&2
        exit 1
    fi
    printf '%s\n' "$APPLE_API_KEY" > "$secrets/key.p8"
else
    identity=""
    echo "No certificate given: the app is signed ad hoc and not notarized."
fi

# Has Apple check a file, and waits for the answer.
notarize() {
    if ! xcrun notarytool submit "$1" --key "$secrets/key.p8" --key-id "$APPLE_API_KEY_ID" \
        --issuer "$APPLE_API_ISSUER" --wait --timeout 2h > "$secrets/answer" 2>&1 \
        || ! grep -q "status: Accepted" "$secrets/answer"; then
        cat "$secrets/answer" >&2
        id="$(awk '$1 == "id:" { print $2; exit }' "$secrets/answer")"
        if [ -n "$id" ]; then
            xcrun notarytool log "$id" --key "$secrets/key.p8" --key-id "$APPLE_API_KEY_ID" \
                --issuer "$APPLE_API_ISSUER" >&2 || true
        fi
        exit 1
    fi
}

if [ -n "$identity" ]; then
    codesign --force --options runtime --timestamp --sign "$identity" --keychain "$keychain" "$app"
    codesign --verify --strict "$app"
    ditto -c -k --keepParent "$app" "$secrets/Wercode.zip"
    notarize "$secrets/Wercode.zip"
    # Apple's answer goes into the app, so it opens without a network too.
    xcrun stapler staple "$app"
    spctl --assess --type execute "$app"
else
    # Apple silicon refuses to run code with no signature at all.
    codesign --force --deep --sign - "$app"
fi

# COPYFILE_DISABLE keeps macOS from adding ._ files to the archive.
COPYFILE_DISABLE=1 tar -czf "$out/Wercode-$version-macos.tar.gz" -C "$out" Wercode.app

stage="$out/dmg"
rm -rf "$stage"
mkdir -p "$stage"
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
# The size hdiutil guesses from the folder is sometimes too small ("No space
# left on device" while copying the app in, release 0.7.0): give it room.
mb=$(du -sm "$stage" | cut -f1)
dmg="$out/Wercode-$version-macos.dmg"
hdiutil create -volname "Wercode $version" -srcfolder "$stage" -fs HFS+ -size "$((mb + 32))m" -ov -format UDZO "$dmg"
rm -rf "$stage"

if [ -n "$identity" ]; then
    codesign --force --timestamp --sign "$identity" --keychain "$keychain" "$dmg"
    notarize "$dmg"
    xcrun stapler staple "$dmg"
fi

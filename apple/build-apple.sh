#!/bin/sh
# Builds Wisp for macOS and iOS, on a Mac with Xcode (the workflow uses
# GitHub's macOS runner).
#
#   apple/build-apple.sh OUT
#
# OUT gets Wisp-macOS.zip (Wisp.app, for Apple silicon and Intel Macs) and
# Wisp-iOS.tipa (for TrollStore or a jailbroken iPhone or iPad, iOS 14 or
# newer). Neither is signed by Apple: no Apple account is needed or used.
# The Mac app has an ad-hoc signature (macOS asks for one; open it the
# first time with right-click > Open); the iOS app is signed with ldid, as
# TrollStore expects.
#
# The core is the one Wisp for Android uses (android/rust: wisp-core and its
# UniFFI bindings), built for Apple's targets, with Swift bindings.

set -eu
out=${1:?usage: build-apple.sh OUT}
here=$(cd "$(dirname "$0")" && pwd)
rust=$here/../android/rust
mkdir -p "$out"
out=$(cd "$out" && pwd)

rustup target add aarch64-apple-ios aarch64-apple-darwin x86_64-apple-darwin >/dev/null

# The bindings, from the library's own metadata (a build for this Mac).
cargo build --manifest-path "$rust/Cargo.toml" --release --locked --lib
cargo build --manifest-path "$rust/Cargo.toml" --release --locked --bin uniffi-bindgen
rm -rf "$here/Generated" "$here/lib"
mkdir -p "$here/Generated" "$here/lib/ios" "$here/lib/macos"
"$rust/target/release/uniffi-bindgen" generate --library "$rust/target/release/libwisp_ffi.dylib" \
    --language swift --out-dir "$here/Generated"
mv "$here/Generated/wisp_ffiFFI.modulemap" "$here/Generated/module.modulemap"

# The core as a static library for each.
for target in aarch64-apple-ios aarch64-apple-darwin x86_64-apple-darwin; do
    cargo rustc --manifest-path "$rust/Cargo.toml" --release --locked --lib --target "$target" --crate-type staticlib
done
cp "$rust/target/aarch64-apple-ios/release/libwisp_ffi.a" "$here/lib/ios/"
lipo -create "$rust/target/aarch64-apple-darwin/release/libwisp_ffi.a" "$rust/target/x86_64-apple-darwin/release/libwisp_ffi.a" \
    -output "$here/lib/macos/libwisp_ffi.a"

# Wisp's built-in plugins' manifests and scripts (VidGrab, which runs a
# program on the computer, isn't one on Apple's systems).
mkdir -p "$here/Generated/plugins"
for p in "$here/../plugins"/*/; do
    name=$(basename "$p")
    [ "$name" = vidgrab ] && continue
    cp -R "$p" "$here/Generated/plugins/$name"
done
find "$here/Generated/plugins" -name __pycache__ -prune -exec rm -rf {} +

command -v xcodegen >/dev/null || brew install xcodegen >/dev/null
command -v ldid >/dev/null || brew install ldid >/dev/null
(cd "$here" && xcodegen generate --quiet)

build=$here/build
rm -rf "$build"
xcode() { # LOG ARGS...: a build, its log shown only if it fails
    log=$1
    shift
    xcodebuild -project "$here/Wisp.xcodeproj" -configuration Release -derivedDataPath "$build" CODE_SIGNING_ALLOWED=NO "$@" build \
        >"$log" 2>&1 || { grep -E "error:|warning: .*deprecated" "$log" | head -n 60; tail -n 40 "$log"; exit 1; }
}
xcode "$build-mac.log" -scheme WispMac
xcode "$build-ios.log" -scheme WispIOS -sdk iphoneos

mac=$build/Build/Products/Release/Wisp.app
ios=$build/Build/Products/Release-iphoneos/Wisp.app
[ -d "$mac" ] && [ -d "$ios" ] || { echo "build-apple: an app wasn't built" >&2; exit 1; }

codesign --force --deep --sign - "$mac"
rm -f "$out/Wisp-macOS.zip"
ditto -c -k --keepParent "$mac" "$out/Wisp-macOS.zip"

ldid -S "$ios/Wisp"
pay=$(mktemp -d)
mkdir "$pay/Payload"
cp -R "$ios" "$pay/Payload/"
rm -f "$out/Wisp-iOS.tipa"
(cd "$pay" && zip -qr "$out/Wisp-iOS.tipa" Payload)
rm -rf "$pay"
(cd "$out" && shasum -a 256 Wisp-macOS.zip Wisp-iOS.tipa >apple.sha256)
echo "build-apple: Wisp for macOS and iOS in $out"

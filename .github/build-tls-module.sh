#!/bin/sh
# Builds glib-networking's OpenSSL backend (libgioopenssl.so), which Wisp
# ships next to itself and uses for its pages' HTTPS in place of GnuTLS.
#
#   .github/build-tls-module.sh OUT
#
# Why: Debian 13's GnuTLS is built without ML-KEM, so with it every HTTPS
# connection's key is agreed with X25519 alone: traffic recorded today could
# be read if elliptic curves are ever broken (by mathematics or a quantum
# computer). Debian's OpenSSL 3.5 agrees it with X25519 and ML-KEM-768
# (FIPS 203) together, as Chrome and Firefox do, falling back to X25519 for
# servers that don't know it. Debian ships glib-networking with only its
# GnuTLS backend; this builds the OpenSSL one from Debian's own source for
# the glib-networking installed (fetched and checked by apt against
# Debian's keys), against Debian's OpenSSL. So the cryptography, and its
# security updates, stay Debian's: only this small glue module is Wisp's.
#
# Run as root on Debian trixie (build-linux.sh does, in the release
# workflow's debian:trixie container).

set -eu
out=${1:?usage: build-tls-module.sh OUT}
[ "$(id -u)" = 0 ] || { echo "build-tls-module: run as root on Debian (it installs the build tools)" >&2; exit 1; }

export DEBIAN_FRONTEND=noninteractive
# Debian's source packages too, from the same (signed) archive.
for f in /etc/apt/sources.list.d/*.sources; do
    [ -f "$f" ] && sed -i 's/^Types: deb$/Types: deb deb-src/' "$f"
done
apt-get update -q
apt-get install -y -q --no-install-recommends dpkg-dev meson ninja-build pkg-config gcc \
    libglib2.0-dev libssl-dev openssl glib-networking >/dev/null
version=$(dpkg-query -W -f='${Version}' glib-networking)
work=$(mktemp -d)
(cd "$work" && apt-get source -q --download-only "glib-networking=$version" >/dev/null &&
    dpkg-source -x --no-check glib-networking_*.dsc src >/dev/null)
# (apt has checked every file against the archive's signed index already.)
src=$work/src
meson setup "$work/build" "$src" --buildtype=release -Dgnutls=disabled -Dopenssl=enabled \
    -Dlibproxy=disabled -Dgnome_proxy=disabled -Denvironment_proxy=disabled >/dev/null
ninja -C "$work/build" >/dev/null
module=$work/build/tls/openssl/libgioopenssl.so
[ -f "$module" ] || { echo "build-tls-module: the module wasn't built" >&2; exit 1; }

# Every library it needs is here, and this OpenSSL has ML-KEM (OpenSSL
# 3.5 offers X25519MLKEM768 first by default; the module leaves that be).
mkdir -p "$out"
install -m 644 "$module" "$out/libgioopenssl.so"
ldd "$out/libgioopenssl.so" | grep -q 'not found' && { echo "build-tls-module: the module needs libraries Debian hasn't got" >&2; exit 1; }
openssl list -kem-algorithms | grep -q ML-KEM-768 || { echo "build-tls-module: this OpenSSL has no ML-KEM" >&2; exit 1; }
rm -rf "$work"
echo "build-tls-module: libgioopenssl.so (glib-networking $version, OpenSSL $(openssl version | cut -d' ' -f2)) in $out"

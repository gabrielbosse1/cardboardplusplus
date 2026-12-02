#!/usr/bin/env bash
# package-linux-installer.sh: packages the Linux installer as .tar.gz, .deb and .rpm.
#
#   .tar.gz  portable bundle (extract, then ./install.sh as your user; it
#            calls sudo/doas itself only for distro packages)
#   .deb     Debian/Ubuntu payload + `cardboard-plusplus` entry point
#   .rpm     Fedora/RHEL payload + `cardboard-plusplus` entry point
#
# Preconditions (prebuilt artifacts; this script never compiles):
#   driver_cardboardplusplus/build/libdriver_cardboardplusplus.so
#   driver_cardboardplusplus/resources/   (manifest + driver resources)
#   bridge/target/release/cardboard-bridge-svc
#   bridge/crates/cardboard-bridge/{mediapipe_server.py,models/,requirements.txt}
#
# The bundle keeps the repo layout the install scripts expect (`here` is
# derived from BASH_SOURCE), with install.sh exporting CBPP_NO_BUILD=1 so the
# prebuilt bridge/driver are used as-is. Package version fields use the Cargo
# package version from bridge/Cargo.toml (a packager-required x.y.z field, not
# the release identity; release.yml publishes the files under stable names).
#
# Inputs: REQUIRE_ALL=1 (CI) fails when a packager tool is missing; without
#   it the missing format is skipped with a warning.
# Output: installer/dist/CardboardPlusPlus-<cargo-version>-linux-x86_64.{tar.gz,deb,rpm}.
# Side effects: temporary staging under installer/dist/.
# Dependencies: bash, tar, gzip; dpkg-deb (for .deb); rpmbuild (for .rpm).
# OS: Linux. Working directory: any (cds to the repo root). Idempotent: yes.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

fail() { echo "package-linux-installer: $*" >&2; exit 1; }
log()  { echo "package-linux-installer: $*"; }

ver="$(sed -n 's/^version = "\([^"]*\)".*/\1/p' bridge/Cargo.toml | head -1)"
[ -n "$ver" ] || fail "could not read version from bridge/Cargo.toml"

so="driver_cardboardplusplus/build/libdriver_cardboardplusplus.so"
res_dir="driver_cardboardplusplus/resources"
bridge_bin="bridge/target/release/cardboard-bridge-svc"
crate="bridge/crates/cardboard-bridge"

[ -f "$so" ]            || fail "missing $so (build the driver first)"
[ -d "$res_dir" ]       || fail "missing $res_dir"
[ -x "$bridge_bin" ]    || fail "missing $bridge_bin (cargo build --release first)"
[ -f "$crate/mediapipe_server.py" ]       || fail "missing $crate/mediapipe_server.py"
[ -f "$crate/models/hand_landmarker.task" ] || fail "missing hand_landmarker.task"
[ -f "$crate/requirements.txt" ]          || fail "missing $crate/requirements.txt"
[ -f LICENSE ]          || fail "missing LICENSE"

name="CardboardPlusPlus-${ver}-linux-x86_64"
dist="$root/installer/dist"
stage_root="$dist/linux-staging"
stage="$stage_root/$name"

rm -rf "$stage_root"
mkdir -p "$stage/scripts" \
         "$stage/driver_cardboardplusplus/build" \
         "$stage/driver_cardboardplusplus/resources" \
         "$stage/bridge/target/release" \
         "$stage/bridge/crates/cardboard-bridge/models"

# Desktop entry + icons: install-linux.sh → cbpp_install_desktop_entry
# hard-fails (cbpp_fail → exit 1) when app/cardboardplusplus.desktop is
# missing from the bundle, which aborted packaged installs right before
# the launcher step.
[ -f driver_cardboardplusplus/app/cardboardplusplus.desktop ] \
    || fail "missing driver_cardboardplusplus/app/cardboardplusplus.desktop"

# --- bundle contents (repo layout the install scripts resolve against) -----
cp LICENSE "$stage/LICENSE"
cp "$so" "$stage/driver_cardboardplusplus/build/"
cp -r "$res_dir/." "$stage/driver_cardboardplusplus/resources/"
mkdir -p "$stage/driver_cardboardplusplus/app"
cp driver_cardboardplusplus/app/cardboardplusplus.desktop \
   "$stage/driver_cardboardplusplus/app/"
if [ -d driver_cardboardplusplus/app/icons ]; then
    cp -r driver_cardboardplusplus/app/icons "$stage/driver_cardboardplusplus/app/"
fi
cp "$bridge_bin" "$stage/bridge/target/release/"
cp "$crate/mediapipe_server.py" "$stage/bridge/crates/cardboard-bridge/"
cp "$crate/models/hand_landmarker.task" "$stage/bridge/crates/cardboard-bridge/models/"
cp "$crate/requirements.txt" "$stage/bridge/crates/cardboard-bridge/"
cp scripts/*.sh "$stage/scripts/"
cp -r scripts/lib "$stage/scripts/lib"

cat > "$stage/install.sh" <<'EOF'
#!/usr/bin/env bash
# Cardboard++ installer entry point (prebuilt bundle): the driver .so and
# bridge binary ship with this archive, so skip source builds by default.
# Pass --help for options; everything else is forwarded to install-linux.sh.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export CBPP_NO_BUILD=1
exec bash "$here/scripts/install-linux.sh" "$@"
EOF
chmod +x "$stage/install.sh" "$stage/scripts/"*.sh

# --- tar.gz ---------------------------------------------------------------
mkdir -p "$dist"
tar -czf "$dist/${name}.tar.gz" -C "$stage_root" "$name"
log "built ${name}.tar.gz"

# --- .deb -----------------------------------------------------------------
deb_root="$stage_root/deb-root"
rm -rf "$deb_root"
mkdir -p "$deb_root/DEBIAN" "$deb_root/opt" "$deb_root/usr/bin"
cp -r "$stage" "$deb_root/opt/cardboardplusplus"
cat > "$deb_root/usr/bin/cardboard-plusplus" <<'EOF'
#!/bin/sh
# Cardboard++ installer entry point (Debian package).
exec /opt/cardboardplusplus/install.sh "$@"
EOF
chmod 755 "$deb_root/usr/bin/cardboard-plusplus"
cat > "$deb_root/DEBIAN/control" <<EOF
Package: cardboardplusplus
Version: ${ver}
Architecture: amd64
Maintainer: Cardboard++ <noreply@github.com>
Section: games
Priority: optional
Homepage: https://github.com/gabrielbosse1/cardboardplusplus
Description: Cardboard++ SteamVR streaming installer (driver + bridge)
 Prebuilt SteamVR driver and bridge bundle with the Cardboard++ install
 scripts. Run "cardboard-plusplus" after installing to lay down the driver,
 bridge, and MediaPipe sidecar for the current user.
EOF
chmod 755 "$deb_root/DEBIAN"
if command -v dpkg-deb >/dev/null 2>&1; then
    dpkg-deb --build --root-owner-group "$deb_root" "$dist/${name}.deb" >/dev/null
    log "built ${name}.deb"
elif [ "${REQUIRE_ALL:-0}" = "1" ]; then
    fail "dpkg-deb not found (required with REQUIRE_ALL=1)"
else
    log "WARN: dpkg-deb not found — skipping .deb"
fi

# --- .rpm -----------------------------------------------------------------
if command -v rpmbuild >/dev/null 2>&1; then
    rpm_top="$stage_root/rpm"
    rm -rf "$rpm_top"
    mkdir -p "$rpm_top"/{SPECS,BUILD,RPMS,SRPMS,SOURCES}
    cp -r "$stage" "$rpm_top/SOURCES/$name"
    cat > "$rpm_top/SOURCES/cardboard-plusplus" <<'EOF'
#!/bin/sh
# Cardboard++ installer entry point (RPM package).
exec /opt/cardboardplusplus/install.sh "$@"
EOF
    cat > "$rpm_top/SPECS/cardboardplusplus.spec" <<EOF
Name:           cardboardplusplus
Version:        ${ver}
Release:        1%{?dist}
Summary:        Cardboard++ SteamVR streaming installer (driver + bridge)
License:        Cardboard++ License
URL:            https://github.com/gabrielbosse1/cardboardplusplus
BuildArch:      x86_64
# The bundle vendors its own binaries (driver .so, bridge, Python sidecar
# files); automatic dependency discovery would mis-attribute them.
AutoReqProv:    no

%description
Prebuilt SteamVR driver and bridge bundle with the Cardboard++ install
scripts. Run "cardboard-plusplus" after installing to lay down the driver,
bridge, and MediaPipe sidecar for the current user.

%prep

%build

%install
mkdir -p %{buildroot}/opt
cp -a %{_sourcedir}/${name} %{buildroot}/opt/cardboardplusplus
install -D -m 0755 %{_sourcedir}/cardboard-plusplus \\
    %{buildroot}/usr/bin/cardboard-plusplus

%files
/opt/cardboardplusplus/
/usr/bin/cardboard-plusplus
EOF
    rpmbuild -bb \
        --define "_topdir $rpm_top" \
        --define "debug_package %{nil}" \
        "$rpm_top/SPECS/cardboardplusplus.spec"
    rpm_out="$(find "$rpm_top/RPMS" -name '*.rpm' | head -1)"
    [ -n "$rpm_out" ] || fail "rpmbuild produced no rpm"
    cp "$rpm_out" "$dist/${name}.rpm"
    log "built ${name}.rpm"
elif [ "${REQUIRE_ALL:-0}" = "1" ]; then
    fail "rpmbuild not found (required with REQUIRE_ALL=1)"
else
    log "WARN: rpmbuild not found — skipping .rpm"
fi

log "artifacts in installer/dist:"
ls -la "$dist/${name}".* 2>/dev/null || true

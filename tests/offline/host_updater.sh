#!/usr/bin/env bash
# Offline tests for sidecar/bin/setup-initos-host (no QEMU, Nix builds, or real devices).
set -euo pipefail
source "$(cd "$(dirname "$0")/.." && pwd)/lib/harness.sh"
source "$INITOS_ROOT/tests/lib/busybox.sh"

slot_guards() {
    local busybox_bin
    busybox_bin=$(initos_busybox)
    export SCRIPT="$INITOS_ROOT/sidecar/bin/setup-initos-host" UPDATE_DIR="$WORK"
    [[ "$(head -n 1 "$SCRIPT")" = '#!/bin/sh' ]]
    grep -Fq 'PATH=/mnt/initos/opt/initos/bin:/mnt/initos/opt/busybox/bin:/opt/initos/bin:/opt/busybox/bin:' "$SCRIPT"
    "$busybox_bin" sh <<'SH'
set --
. "$SCRIPT"
host_info() { return 1; }
pull_slot unused unused && exit 1
update_slot && exit 1
install_release unused && exit 1
slot_install unused 102 /dev/test102 /dev/test && exit 1
host_info() {
  printf '%s\n' disk=/dev/test active=101 inactive=102 esp=/dev/test102
}
for slot in 101 103 ../101 nonsense; do
  pull_slot unused unused "$slot" && exit 1
  update_slot "$slot" && exit 1
  install_release unused "$slot" && exit 1
  slot_install unused "$slot" /dev/test102 /dev/test && exit 1
done
slot_install unused 102 /dev/wrong /dev/test && exit 1
exit 0
SH
}

slot_paths() {
    local busybox_bin
    busybox_bin=$(initos_busybox)
    export SCRIPT="$INITOS_ROOT/sidecar/bin/setup-initos-host" STATE_FIXTURE="$WORK"
    "$busybox_bin" sh <<'SH'
set -eu
set --
. "$SCRIPT"
state=$STATE_FIXTURE
_slot_path 101 "$state" && exit 1
mkdir -p "$state/initos/102"
# An inactive canonical slot must never masquerade as the active slot.
_slot_path 101 "$state" && exit 1
mkdir -p "$state/img/101"
[ "$(_slot_path 101 "$state")" = "$state/img/101" ]
touch "$state/img/101/initos.erofs.abcdef.db.sig"
mkdir -p "$state/initos/101"
[ "$(_slot_path 101 "$state")" = "$state/initos/101" ]
# No fallback from an incomplete canonical slot to a complete legacy one.
[ ! -f "$(_slot_path 101 "$state")/initos.erofs.abcdef.db.sig" ]
rm -rf "$state/img"
[ "$(_slot_path 101 "$state")" = "$state/initos/101" ]
for slot in 103 ../101 nonsense; do
  _slot_path "$slot" "$state" && exit 1
done
exit 0
SH
    bash <<'SH'
set -eu
set --
. "$SCRIPT"
state=$STATE_FIXTURE
eval "$(sed -n '/^_slot_path() {/,/^}/p' "$SCRIPT" | sed '1s/_slot_path/command_path/')"
_slot_path() { command_path "$1" "$STATE_FIXTURE"; }
# EFI entry number deliberately differs from the slot. No real devices.
efibootmgr() {
  case "$*" in
    "") echo 'BootCurrent: 00AA' ;;
    "-v") echo 'Boot00AA* Fixture HD(101,GPT,abcdef,0x800,0x20000)/File(boot.efi)' ;;
    *) exit 99 ;;
  esac
}
readlink() {
  case "$*" in
    '-f /dev/disk/by-partuuid/abcdef') echo /dev/fixture101 ;;
    '-f /sys/class/block/fixture101') echo /sys/devices/block/fixture/fixture101 ;;
    *) exit 99 ;;
  esac
}
[() {
  case "$*" in '-b /dev/fixture101 ]') return 0 ;; esac
  command [ "$@"
}
cat() {
  case "$1" in /sys/class/block/fixture101/partition) echo 101 ;; *) exit 99 ;; esac
}
df() { printf 'Filesystem 1G-blocks Used Available Mounted\n/dev/state 90G 20G 70G /z\n'; }
mkdir -p "$state/initos/101"
touch "$state/initos/101/initos.erofs.abcdef.db.sig"
host_info > "$state/facts"
grep -qx active=101 "$state/facts"
grep -qx inactive=102 "$state/facts"
grep -qx esp=/dev/fixture102 "$state/facts"
grep -qx keyid=abcdef "$state/facts"
mkdir -p "$state/img"
mv "$state/initos/101" "$state/img/101"
host_info > "$state/legacy-facts"
cmp "$state/facts" "$state/legacy-facts"
rm -rf "$state/img/101"
host_info > "$state/missing-facts"
grep -qx active=101 "$state/missing-facts"
grep -qx inactive=102 "$state/missing-facts"
grep -qx keyid= "$state/missing-facts"
exit 0
SH
}

recovery_stage() {
    local busybox_bin
    busybox_bin=$(initos_busybox)
    export SCRIPT="$INITOS_ROOT/sidecar/bin/setup-initos-host" UPDATE_DIR="$WORK"
    "$busybox_bin" sh <<'SH'
set --
. "$SCRIPT"
slot_install() { echo "FAIL: obsolete path called installer"; exit 99; }
update_slot 102 && exit 1
install_release /not/a/release 102 && exit 1
exit 0
SH
}

boot_trial() {
    local busybox_bin parser entry actual
    busybox_bin=$(initos_busybox)
    export SCRIPT="$INITOS_ROOT/sidecar/bin/setup-initos-host" UPDATE_DIR="$WORK"
    export boot_current_file="$WORK/BootCurrent"
    parser=$(sed -n '/^boot_current=$(dd /p' "$INITOS_ROOT/tests/qemu/e2e.sh")
    [[ -n "$parser" ]]
    mkdir -p "$WORK/bin"
    for applet in dd od tr; do
        ln -s "$busybox_bin" "$WORK/bin/$applet"
    done
    for entry in 1 2; do
        printf "\\007\\000\\000\\000\\00$entry\\001" > "$boot_current_file"
        actual=$(PATH="$WORK/bin" "$busybox_bin" sh -c "$parser; printf '%s\n' \"\$boot_current\"")
        [[ "$actual" = "$((256 + entry))" ]]
    done
    rm "$boot_current_file"
    actual=$(PATH="$WORK/bin" "$busybox_bin" sh -c "$parser; printf '%s\n' \"\$boot_current\"" 2>/dev/null)
    [[ -z "$actual" ]]
    "$busybox_bin" sh <<'SH'
set --
. "$SCRIPT"
host_info() { printf '%s\n' disk=/dev/test active=101 inactive=102 esp=/dev/test102; }
boot_preflight() { [ "$1" = 102 ]; }
efibootmgr() { printf '%s\n' 'BootCurrent: 0101' 'BootOrder: 0101,0102' 'BootNext: 0101'; }
reboot() { echo "FAIL: reboot reached"; exit 99; }
boot_reboot 101 && exit 1
boot_reboot 102 && exit 1
boot_arm 101 && exit 1
boot_arm 102 && exit 1
boot_arm invalid && exit 1
boot_trial_status 102 && exit 1
# A valid explicit trial changes only BootNext; payload hashing is not arming.
_partition_by_guid() { echo /dev/test102; }
esp_check() { echo "FAIL: arm attempted payload readback"; exit 99; }
efibootmgr() {
  case "$*" in
    "-v") echo 'Boot0102* InitOS HD(102,GPT,abcdef,0x800,0x20000)/File(boot.efi)' ;;
    "-n 0102") echo "ARMED-ONLY-BOOTNEXT" ;;
    *) echo "FAIL: unexpected EFI command: $*"; exit 99 ;;
  esac
}
boot_arm 102 || exit 1
exit 0
SH
}

host_boot_update() {
    local busybox_bin
    busybox_bin=$(initos_busybox)
    export SCRIPT="$INITOS_ROOT/sidecar/bin/setup-initos-host" UPDATE_DIR="$WORK"
    mkdir -p "$WORK/tools"
    printf '#!/bin/sh\nexit 0\n' > "$WORK/tools/composefs-info"
    chmod +x "$WORK/tools/composefs-info"
    mkdir -p "$WORK/source/slot" "$WORK/dest"
    touch "$WORK/source/slot/"{boot-initos-signed.vfat,initos.erofs,modules-test.erofs,firmware-light.composefs,slot.composefs}
    tar -C "$WORK/source" -cf "$WORK/good.tar" slot
    "$busybox_bin" sh <<'SH'
set --
. "$SCRIPT"
# Reproduce the equal-size/equal-mtime quick-check collision with real rsync.
# Exercise the helper shared by slot_install and activate, including signatures.
mkdir -p "$UPDATE_DIR/copy-source/nested" "$UPDATE_DIR/copy-dest/nested"
for file in boot-initos-signed.vfat initos.erofs modules-test.erofs \
    firmware-light.composefs slot.composefs nested/payload; do
  for name in "$file" "$file.sha256.db.sig"; do
    printf 'fresh:%s\n' "$name" > "$UPDATE_DIR/copy-source/$name"
    printf 'stale:%s\n' "$name" > "$UPDATE_DIR/copy-dest/$name"
    touch -r "$UPDATE_DIR/copy-source/$name" "$UPDATE_DIR/copy-dest/$name"
    [ "$(stat -c '%s:%Y' "$UPDATE_DIR/copy-source/$name")" = \
      "$(stat -c '%s:%Y' "$UPDATE_DIR/copy-dest/$name")" ] || exit 1
  done
done
rsync -a --delete "$UPDATE_DIR/copy-source/" "$UPDATE_DIR/copy-dest/" || exit 1
for file in boot-initos-signed.vfat boot-initos-signed.vfat.sha256.db.sig; do
  cmp -s "$UPDATE_DIR/copy-source/$file" "$UPDATE_DIR/copy-dest/$file" && exit 1
done
mkdir "$UPDATE_DIR/copy-dest/obsolete"
printf stale > "$UPDATE_DIR/copy-dest/obsolete/signature"
_slot_copy "$UPDATE_DIR/copy-source" "$UPDATE_DIR/copy-dest" || exit 1
diff -r "$UPDATE_DIR/copy-source" "$UPDATE_DIR/copy-dest" || exit 1
[ ! -e "$UPDATE_DIR/copy-dest/obsolete" ] || exit 1
INITOS_TRUSTED_RECOVERY=1
[ "$(_composefs_info)" = "$UPDATE_DIR/tools/composefs-info" ] || exit 1
INITOS_TRUSTED_RECOVERY=0
helper=$(_composefs_info) || helper=""
[ "$helper" != "$UPDATE_DIR/tools/composefs-info" ] || exit 1
_archive_extract "$UPDATE_DIR/good.tar" "$UPDATE_DIR/dest" slot || exit 1
host_info() { printf '%s\n' disk=/dev/test active=102 inactive=101 esp=/dev/test101; }
_initos_bin() { echo false; }
cas_merge() { echo "FAIL: reached CAS before signature verification"; exit 99; }
slot_install "$UPDATE_DIR/source" 101 /dev/test101 /dev/test && exit 1
slot_install "$UPDATE_DIR/source" 101 /dev/test101 /dev/wrong && exit 1
# Both metadata closures must pass before any live payload or ESP write.
_initos_bin() { echo true; }
cas_merge() { :; }
cas_verity() { :; }
cas_missing() {
  echo "${2##*/}" >> "$UPDATE_DIR/closures"
  [ "${2##*/}" != slot.composefs ]
}
slot_install "$UPDATE_DIR/source" 101 /dev/test101 /dev/test && exit 1
[ "$(cat "$UPDATE_DIR/closures")" = "$(printf 'firmware-light.composefs\nslot.composefs')" ] || exit 1
blockdev() { echo 4096; }
printf payload > "$UPDATE_DIR/image"
cp "$UPDATE_DIR/image" "$UPDATE_DIR/device"
dd if=/dev/zero bs=1024 count=1 >> "$UPDATE_DIR/device" 2>/dev/null
esp_check "$UPDATE_DIR/image" "$UPDATE_DIR/device" || exit 1
printf corrupt > "$UPDATE_DIR/device"
esp_check "$UPDATE_DIR/image" "$UPDATE_DIR/device" && exit 1
exit 0
SH
    if "$busybox_bin" sh "$SCRIPT" false > "$WORK/failure.log" 2>&1; then
        echo "FAIL: target command failure was swallowed"; exit 1
    fi
    grep -q '^ERROR: setup-initos-host command failed' "$WORK/failure.log"
    ln -s /etc/passwd "$WORK/source/slot/escape"
    tar -C "$WORK/source" -cf "$WORK/bad.tar" slot
    if "$busybox_bin" sh -c 'set --; . "$SCRIPT"; _archive_extract "$UPDATE_DIR/bad.tar" "$UPDATE_DIR/dest" slot'; then
        echo "FAIL: accepted linked boot payload"; exit 1
    fi
}

oci_extract() {
    local busybox_bin case
    busybox_bin=$(initos_busybox)
    export SCRIPT="$INITOS_ROOT/sidecar/bin/setup-initos-host" UPDATE_DIR="$WORK"
    python3 - "$WORK" <<'PY'
import io, pathlib, sys, tarfile
work = pathlib.Path(sys.argv[1])
for name, path, kind in [
    ("good", "objects/aa/" + "b" * 62, "file"),
    ("traversal", "objects/../../escaped", "file"),
    ("absolute", "/abs/escaped", "file"),
    ("symlink", "objects/aa", "symlink"),
    ("hardlink", "objects/aa/" + "b" * 62, "hardlink"),
    ("device", "objects/aa/" + "b" * 62, "device"),
    ("whiteout", "objects/.wh.objects", "file"),
    ("wrong-prefix", "aa/" + "b" * 62, "file"),
]:
    with tarfile.open(work / (name + ".tgz"), "w:gz") as tar:
        item = tarfile.TarInfo(path)
        if kind == "symlink":
            item.type, item.linkname = tarfile.SYMTYPE, str(work)
        elif kind == "hardlink":
            item.type, item.linkname = tarfile.LNKTYPE, "/etc/passwd"
        elif kind == "device":
            item.type = tarfile.CHRTYPE
        else:
            item.size = 4
        tar.addfile(item, io.BytesIO(b"test") if item.isfile() else None)
PY
    for case in good traversal absolute symlink hardlink device whiteout wrong-prefix mismatch; do
        export BLOB="$WORK/$case.tgz" DEST="$WORK/$case"
        [[ "$case" != mismatch ]] || BLOB="$WORK/good.tgz"
        mkdir "$DEST"
        export DIGEST="sha256:$(sha256sum "$BLOB" | cut -d' ' -f1)"
        [[ "$case" != mismatch ]] || DIGEST=sha256:0000
        if "$busybox_bin" sh -c '
            set --
            . "$SCRIPT"
            _regctl() { cat "$BLOB"; }
            _oci_extract unused "$DIGEST" "$DEST" objects
        '; then
            [[ "$case" = good ]] || { echo "FAIL accepted $case"; exit 1; }
            [[ "$(cat "$DEST/objects/aa/"*)" = test ]]
        else
            [[ "$case" != good ]] || { echo "FAIL rejected good"; exit 1; }
            [[ -z "$(find "$DEST" -mindepth 1 -print -quit)" ]]
        fi
    done
}

oci_quarantine() {
    local busybox_bin
    busybox_bin=$(initos_busybox)
    export SCRIPT="$INITOS_ROOT/sidecar/bin/setup-initos-host" UPDATE_DIR="$WORK"
    "$busybox_bin" sh <<'SH'
set -eu
set --
. "$SCRIPT"
ln -s 102 "$UPDATE_DIR/next"
mkdir -p "$UPDATE_DIR/boot-cfs/objects/cc"
mkdir -p "$UPDATE_DIR/boot-cfs/images"
for name in slot firmware-light; do
  echo legacy > "$UPDATE_DIR/boot-cfs/images/$name-101.composefs"
done
obj=aa/$(printf '%062d' 0)
existing=cc/$(printf '%062d' 0)
printf installed > "$UPDATE_DIR/boot-cfs/objects/$existing"
ln "$UPDATE_DIR/boot-cfs/objects/$existing" "$UPDATE_DIR/installed"
# A legacy copy receipt must not suppress a fresh private import.
echo sha256:fixture > "$UPDATE_DIR/boot-cfs/.oci-copied-layers"
_oci_client() { echo unused; }
oci_layers() { echo sha256:fixture; }
_oci_extract() {
  case "$4" in
    images)
      mkdir -p "$3/images"
      echo fixture > "$3/images/slot.composefs"
      echo fixture > "$3/images/firmware-light.composefs" ;;
    objects)
      echo fetched >> "$UPDATE_DIR/fetches"
      mkdir -p "$3/objects/aa" "$3/objects/cc"
      printf fixture > "$3/objects/$obj"
      printf installed > "$3/objects/$existing" ;;
  esac
}
cas_verity() { echo forbidden >&2; exit 91; }
if oci_pull registry/objects "$UPDATE_DIR/boot-cfs/objects" copy; then exit 1; fi
pull_slot registry/images registry/objects
[ ! -e "$UPDATE_DIR/boot-cfs/objects/$obj" ]
[ -f "$UPDATE_DIR/pending/composefs/objects/$obj" ]
[ ! -e "$UPDATE_DIR/pending/composefs/objects/$existing" ]
[ "$(cat "$UPDATE_DIR/installed")" = installed ]
pull_slot registry/images registry/objects
[ "$(wc -l < "$UPDATE_DIR/fetches")" -eq 2 ]
# Blob and metadata calls have independent, bounded, configurable deadlines.
_oci_client() { echo /fixture/regctl; }
timeout() { printf '%s\n' "$*" >> "$UPDATE_DIR/timeouts"; }
REGCTL_HOSTOPT=
_regctl manifest get fixture
_regctl blob get fixture sha256:fixture
OCI_BLOB_TIMEOUT=18000 _regctl blob get fixture sha256:fixture
OCI_METADATA_TIMEOUT=40 _regctl image digest fixture
grep -qx -- '-k 10 300 /fixture/regctl manifest get fixture' "$UPDATE_DIR/timeouts"
grep -qx -- '-k 10 7200 /fixture/regctl blob get fixture sha256:fixture' "$UPDATE_DIR/timeouts"
grep -qx -- '-k 10 18000 /fixture/regctl blob get fixture sha256:fixture' "$UPDATE_DIR/timeouts"
grep -qx -- '-k 10 40 /fixture/regctl image digest fixture' "$UPDATE_DIR/timeouts"
if OCI_BLOB_TIMEOUT=0 _regctl blob get fixture digest; then exit 1; fi
if OCI_METADATA_TIMEOUT=invalid _regctl manifest get fixture; then exit 1; fi
SH
    bash <<'SH'
set -eu
set --
. "$SCRIPT"
eval "$(sed -n '/^activate() (/,/^)/p' "$SCRIPT" |
  sed -e 's|ini=/mnt/initos/opt/initos/bin/initos|ini=fixture_verify|' -e 's|ini=/opt/initos/bin/initos|ini=fixture_verify|')"
fixture_verify() { :; }
cas_verity() { echo "$1" >> "$UPDATE_DIR/verification"; return 1; }
cas_link_merge() { echo forbidden >&2; exit 91; }
mount_image() { echo forbidden >&2; exit 91; }
esp_write() { echo forbidden >&2; exit 91; }
if activate; then exit 1; fi
[[ $(cat "$UPDATE_DIR/verification") = "$UPDATE_DIR/pending/composefs/objects" ]]
[[ $(cat "$UPDATE_DIR/installed") = installed ]]
for name in slot firmware-light; do
  [[ $(cat "$UPDATE_DIR/boot-cfs/images/$name-101.composefs") = legacy ]]
done
[[ ! -e "$UPDATE_DIR/boot-cfs/objects/aa/$(printf '%062d' 0)" ]]
# A failed activation's receipt cannot suppress the next acquisition.
_oci_client() { echo unused; }
oci_layers() { echo sha256:fixture; }
_oci_extract() {
  case "$4" in
    images)
      mkdir -p "$3/images"
      echo fixture > "$3/images/slot.composefs"
      echo fixture > "$3/images/firmware-light.composefs" ;;
    objects)
      mkdir -p "$3/objects/aa"
      printf retry-fixture > "$3/objects/aa/$(printf '%062d' 0)" ;;
  esac
}
pull_slot registry/images registry/objects
[[ $(cat "$UPDATE_DIR/pending/composefs/objects/aa/$(printf '%062d' 0)") = retry-fixture ]]
# Use the real add-only publication helper after the mocked verifier gate.
eval "$(sed -n '/^cas_link_merge() {/,/^}/p' "$SCRIPT")"
cas_link_merge "$UPDATE_DIR/pending/composefs/objects" "$UPDATE_DIR/boot-cfs/objects"
obj=aa/$(printf '%062d' 0)
[[ "$UPDATE_DIR/pending/composefs/objects/$obj" -ef "$UPDATE_DIR/boot-cfs/objects/$obj" ]]
mkdir -p "$UPDATE_DIR/pending/composefs/objects/cc"
printf installed > "$UPDATE_DIR/pending/composefs/objects/cc/$(printf '%062d' 0)"
cas_link_merge "$UPDATE_DIR/pending/composefs/objects" "$UPDATE_DIR/boot-cfs/objects"
[[ $(cat "$UPDATE_DIR/installed") = installed ]]
# Canonical refs retain both generations without creating or rewriting flat
# anchors, even for a slot that already has legacy anchors.
for slot in 101 102; do
  mkdir -p "$UPDATE_DIR/$slot"
  for name in slot firmware-light; do echo "$slot" > "$UPDATE_DIR/$slot/$name.composefs"; done
  _boot_anchors "$slot" "$UPDATE_DIR/boot-cfs"
done
# Re-publishing one slot must retain the other slot's refs.
_boot_anchors 102 "$UPDATE_DIR/boot-cfs"
for name in slot firmware-light; do
  for slot in 101 102; do
    [[ "$UPDATE_DIR/$slot/$name.composefs" -ef "$UPDATE_DIR/boot-cfs/images/refs/$name-$slot.composefs" ]]
  done
  [[ ! -e "$UPDATE_DIR/boot-cfs/images/$name-102.composefs" ]]
  [[ $(cat "$UPDATE_DIR/boot-cfs/images/$name-101.composefs") = legacy ]]
done
SH
}

scheduled_update() {
    local busybox_bin
    busybox_bin=$(initos_busybox)
    export SCRIPT="$INITOS_ROOT/sidecar/bin/setup-initos-host" UPDATE_DIR="$WORK"
    "$busybox_bin" sh <<'SH'
set --
. "$SCRIPT"
# The fixture may run unprivileged; production stat still enforces root owner.
stat() { case "$*" in '-c %u '*) echo 0 ;; *) command stat "$@" ;; esac; }
config="$UPDATE_DIR/config"
write_config() {
  printf 'enabled=yes\nref=fixture/release:latest\npolicy=%s\n' "${1:-install-only}" > "$config"
  chmod 600 "$config"
}
digest=sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
child=sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
_regctl() {
  case "$1 $2" in
    'image digest') [ "${NETWORK_FAIL:-0}" = 0 ] || return 1; echo "$digest" ;;
    'manifest get')
      [ "$3" = "fixture/release@$digest" ] || return 98
      printf 'images %s\nobjects %s\nfirmware %s\n' "$child" "$child" "$child" ;;
    *) return 99 ;;
  esac
}
_next_slot() { [ "${ACTIVE_GUARD:-0}" = 0 ] || return 1; echo 101; }
pull_slot() {
  [ "${INSTALL_FAIL:-0}" = 0 ] || return 1
  echo installed >> "$UPDATE_DIR/calls"
}
host_info() { echo 'inactive=101'; }
boot_arm() { echo "arm $*" >> "$UPDATE_DIR/policy"; }
boot_reboot() { echo "reboot $*" >> "$UPDATE_DIR/policy"; }
scheduled_upgrade "$config" || exit 1
[ ! -e "$UPDATE_DIR/calls" ] || exit 1
write_config
NETWORK_FAIL=1
scheduled_upgrade "$config" && exit 1
[ ! -e "$UPDATE_DIR/last-installed-release" ] || exit 1
NETWORK_FAIL=0 INSTALL_FAIL=1
scheduled_upgrade "$config" && exit 1
[ ! -e "$UPDATE_DIR/last-installed-release" ] || exit 1
INSTALL_FAIL=0 ACTIVE_GUARD=1
scheduled_upgrade "$config" && exit 1
[ ! -e "$UPDATE_DIR/last-installed-release" ] || exit 1
ACTIVE_GUARD=0
# A competing receiver prevents even tag discovery/installation.
(exec 8>"$UPDATE_DIR/receiver.lock"; flock -n 8; scheduled_upgrade "$config" && exit 1; exit 0) || exit 1
scheduled_upgrade "$config" || exit 1
[ "$(cat "$UPDATE_DIR/last-installed-release")" = "fixture/release@$digest" ] || exit 1
[ "$(cat "$UPDATE_DIR/update-pending")" = "fixture/release@$digest" ] || exit 1
[ ! -e "$UPDATE_DIR/policy" ] || exit 1
scheduled_upgrade "$config" || exit 1
[ "$(wc -l < "$UPDATE_DIR/calls")" -eq 1 ] || exit 1
cp "$UPDATE_DIR/last-installed-release" "$UPDATE_DIR/previous"
digest=sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd
INSTALL_FAIL=1
scheduled_upgrade "$config" && exit 1
cmp "$UPDATE_DIR/previous" "$UPDATE_DIR/last-installed-release" || exit 1
INSTALL_FAIL=0
write_config trial-reboot
digest=sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc
scheduled_upgrade "$config" && exit 1
[ ! -e "$UPDATE_DIR/policy" ] || exit 1
cp "$UPDATE_DIR/last-installed-release" "$UPDATE_DIR/before"
write_config '$(touch /should-not-run)'
scheduled_upgrade "$config" && exit 1
cmp "$UPDATE_DIR/before" "$UPDATE_DIR/last-installed-release" || exit 1
exit 0
SH
    "$busybox_bin" sh <<'SH'
set --
. "$SCRIPT"
_upgrade_install() {
  [ "${INSTALL_FAIL:-0}" = 0 ] || return 7
  printf '%s\n' "$1" > "$UPDATE_DIR/selected"
}
rm -f "$UPDATE_DIR/registry"
upgrade && exit 1
[ ! -e "$UPDATE_DIR/registry" ] && [ ! -e "$UPDATE_DIR/selected" ] || exit 1
(UPDATE_DIR="$UPDATE_DIR/absent"; upgrade) && exit 1
[ ! -e "$UPDATE_DIR/absent" ] || exit 1
upgrade registry.example:5000/team/initos:Test-1 101 || exit 1
[ "$(cat "$UPDATE_DIR/registry")" = registry.example:5000/team/initos:Test-1 ] || exit 1
upgrade || exit 1
cmp "$UPDATE_DIR/selected" "$UPDATE_DIR/registry" || exit 1
cp "$UPDATE_DIR/registry" "$UPDATE_DIR/previous-registry"
INSTALL_FAIL=1
upgrade other.example/team/initos:new && exit 1
cmp "$UPDATE_DIR/previous-registry" "$UPDATE_DIR/registry" || exit 1
INSTALL_FAIL=0
for bad in '' 'https://registry.example/team/initos' 'registry.example/../initos' \
  'registry.example/team;touch bad' 'registry.example/team@sha256:abcd' \
  "$(printf 'registry.example/team\nregistry.example/other')"; do
  upgrade "$bad" && exit 1
  cmp "$UPDATE_DIR/previous-registry" "$UPDATE_DIR/registry" || exit 1
done
printf 'registry.example/team\nregistry.example/other\n' > "$UPDATE_DIR/registry"
upgrade && exit 1
[ "$(wc -l < "$UPDATE_DIR/registry")" -eq 2 ] || exit 1
printf '\n' > "$UPDATE_DIR/registry"
upgrade && exit 1
upgrade valid.example/team/initos || exit 1
[ "$(cat "$UPDATE_DIR/registry")" = valid.example/team/initos ] || exit 1
SH
}

two_stage_update() {
    local busybox_bin
    busybox_bin=$(initos_busybox)
    export SCRIPT="$INITOS_ROOT/sidecar/bin/setup-initos-host" UPDATE_DIR="$WORK"
    "$busybox_bin" sh <<'SH'
set -eu
set --
. "$SCRIPT"
mkdir -p "$UPDATE_DIR/sys/nvme0n1p101"
printf '101\n' > "$UPDATE_DIR/sys/nvme0n1p101/partition"
printf 'PARTUUID=ABCDEF-1234\n' > "$UPDATE_DIR/sys/nvme0n1p101/uevent"
[ "$(_partition_by_guid abcdef-1234 "$UPDATE_DIR/sys")" = /dev/nvme0n1p101 ]
if _partition_by_guid deadbeef "$UPDATE_DIR/sys"; then exit 1; fi
mkdir -p "$UPDATE_DIR/sys/duplicate"
cp "$UPDATE_DIR/sys/nvme0n1p101/"* "$UPDATE_DIR/sys/duplicate/"
if _partition_by_guid abcdef-1234 "$UPDATE_DIR/sys"; then exit 1; fi
for name in efibootmgr mount_image host_info boot_preflight slot_install cas_verity _initos_bin; do
  eval "$name() { echo FORBIDDEN-$name >&2; exit 91; }"
done
_oci_setup() { :; }
oci_layers() { echo sha256:fixture; }
_oci_extract() {
  mkdir -p "$3/images"
  printf untrusted > "$3/images/slot.composefs"
  printf untrusted > "$3/images/firmware-light.composefs"
}
oci_pull() {
  [ "$3" = copy ]
  mkdir -p "$2"
  echo imported >> "$UPDATE_DIR/imports"
}
# Fail closed before network access without initrd's decision.
if pull_slot registry/images registry/objects; then exit 1; fi
ln -s ../101 "$UPDATE_DIR/next"
if pull_slot registry/images registry/objects; then exit 1; fi
rm "$UPDATE_DIR/next"
ln -s 102 "$UPDATE_DIR/next"
mkdir "$UPDATE_DIR/101"
echo preserved > "$UPDATE_DIR/101/active"
pull_slot registry/images registry/objects "" registry/firmware
[ "$(cat "$UPDATE_DIR/pending/slot")" = 102 ]
[ "$(cat "$UPDATE_DIR/pending/images/slot.composefs")" = untrusted ]
[ "$(wc -l < "$UPDATE_DIR/imports")" = 2 ]
[ ! -e "$UPDATE_DIR/102" ]
[ ! -e "$UPDATE_DIR/opt" ]
[ "$(cat "$UPDATE_DIR/101/active")" = preserved ]
# Re-staging replaces only owned pending data, with no versioned tool backup.
pull_slot registry/images registry/objects
[ "$(readlink "$UPDATE_DIR/next")" = 102 ]
SH
    export TEST_LOG="$WORK/log"
    bash <<'SH'
set -eu
set --
. "$SCRIPT"
eval "$(sed -n '/^activate() (/,/^)/p' "$SCRIPT" |
  sed -e 's|ini=/mnt/initos/opt/initos/bin/initos|ini=reject_signature|' -e 's|ini=/opt/initos/bin/initos|ini=reject_signature|')"
reject_signature() { echo verify >> "$TEST_LOG"; return 1; }
cas_verity() { echo forbidden >> "$TEST_LOG"; return 91; }
mount_image() { echo forbidden >> "$TEST_LOG"; return 91; }
efibootmgr() { echo forbidden >> "$TEST_LOG"; return 91; }
if activate; then exit 1; fi
[ "$(cat "$TEST_LOG")" = verify ]
[ ! -e "$UPDATE_DIR/opt" ]
SH
    export TEST_LOG="$WORK/success-log"
    bash <<'SH'
set -eu
set --
. "$SCRIPT"
eval "$(sed -n '/^activate() (/,/^)/p' "$SCRIPT" |
  sed -e 's|ini=/mnt/initos/opt/initos/bin/initos|ini=fixture_verify|' -e 's|ini=/opt/initos/bin/initos|ini=fixture_verify|')"
fixture_verify() { echo "verify:${2##*/}" >> "$TEST_LOG"; }
cas_verity() { echo verity >> "$TEST_LOG"; }
cas_missing() { echo complete >> "$TEST_LOG"; }
mount_image() {
  echo "mount:${1##*/}" >> "$TEST_LOG"
  mkdir -p "$2"
  case "$1" in
    *.composefs)
      for name in boot-initos-signed.vfat initos.erofs firmware-light.composefs modules-fixture.erofs; do
        echo fixture > "$2/$name"
      done ;;
    *.erofs)
      mkdir -p "$2/opt/initos/bin" "$2/opt/busybox/bin"
      printf '#!/bin/sh\necho fresh-verifier >> "$TEST_LOG"\n' > "$2/opt/initos/bin/initos"
      chmod 755 "$2/opt/initos/bin/initos"
      cp /bin/true "$2/opt/busybox/bin/busybox" ;;
  esac
}
efibootmgr() {
  case "$*" in
    -v) printf 'BootCurrent: 00AA\nBoot00AA* Fixture HD(%s,GPT,aaaaaa,0,0)\nBoot0102* Fixture HD(102,GPT,abcdef,0,0)\n' "${FIXTURE_ACTIVE:-101}" ;;
    '-n 0102') echo bootnext >> "$TEST_LOG" ;;
    *) return 91 ;;
  esac
}
readlink() {
  case "$*" in
    '-f /dev/disk/by-partuuid/abcdef') echo /dev/fixture102 ;;
    '-f /dev/disk/by-partuuid/aaaaaa') echo /dev/fixture101 ;;
    '-f /sys/class/block/fixture101') echo /sys/devices/block/fixture/fixture101 ;;
    '-f /sys/class/block/fixture102') echo /sys/devices/block/fixture/fixture102 ;;
    *) command readlink "$@" ;;
  esac
}
[() {
  case "$*" in '-b /dev/fixture102 ]'|'-b /dev/fixture101 ]') return 0 ;; esac
  command [ "$@"
}
cat() {
  case "${1:-}" in
    /sys/class/block/fixture102/partition) echo 102 ;;
    /sys/class/block/fixture101/partition) echo 101 ;;
    *) command cat "$@" ;;
  esac
}
esp_write() { echo esp >> "$TEST_LOG"; }
sync() { echo sync >> "$TEST_LOG"; }
systemctl() { echo reboot >> "$TEST_LOG"; }
reboot() { echo reboot >> "$TEST_LOG"; }
umount() { :; }
mkdir -p "$UPDATE_DIR/opt/initos" "$UPDATE_DIR/opt/busybox"
echo obsolete > "$UPDATE_DIR/opt/initos/obsolete"
: > "$TEST_LOG"
for args in '--unknown' '--no-reboot extra' '--no-reboot --no-reboot'; do
  if activate $args; then exit 1; else [ "$?" -eq 2 ]; fi
done
[ ! -s "$TEST_LOG" ]
[ -f "$UPDATE_DIR/opt/initos/obsolete" ]
if FIXTURE_ACTIVE=102 activate; then exit 1; fi
! grep -Eq '^(esp|bootnext|fresh-verifier)$' "$TEST_LOG"
[ -f "$UPDATE_DIR/opt/initos/obsolete" ]
: > "$TEST_LOG"
activate
[ ! -e "$UPDATE_DIR/opt/initos/obsolete" ]
[ -x "$UPDATE_DIR/opt/initos/bin/initos" ]
for name in slot firmware-light; do
  [ "$UPDATE_DIR/102/$name.composefs" -ef "$UPDATE_DIR/boot-cfs/images/refs/$name-102.composefs" ]
  [ ! -e "$UPDATE_DIR/boot-cfs/images/$name-102.composefs" ]
done
cat > "$UPDATE_DIR/expected" <<'EOF'
verify:slot.composefs
verify:firmware-light.composefs
verity
verity
complete
complete
mount:slot.composefs
verify:boot-initos-signed.vfat
verify:initos.erofs
verify:firmware-light.composefs
verify:modules-fixture.erofs
complete
mount:initos.erofs
fresh-verifier
esp
bootnext
sync
reboot
EOF
cmp "$TEST_LOG" "$UPDATE_DIR/expected"
: > "$TEST_LOG"
activate --no-reboot
sed '$d' "$UPDATE_DIR/expected" > "$UPDATE_DIR/expected-deferred"
cmp "$TEST_LOG" "$UPDATE_DIR/expected-deferred"
[ -x "$UPDATE_DIR/opt/initos/bin/initos" ]
[ -f "$UPDATE_DIR/102/boot-initos-signed.vfat" ]
[ "$(cat "$UPDATE_DIR/101/active")" = preserved ]
SH
}

update_boundaries() {
    local busybox_bin case
    busybox_bin=$(initos_busybox)
    export SCRIPT="$INITOS_ROOT/sidecar/bin/setup-initos-host" UPDATE_DIR="$WORK"
    python3 - "$WORK" <<'PY'
import io, pathlib, sys, tarfile
w = pathlib.Path(sys.argv[1])
for case, target in [
    ("good", "../" + "a" * 64),
    ("escape", "../../../outside"),
    ("absolute", "/etc/passwd"),
    ("ref-chain", "../refs/other.composefs"),
]:
    with tarfile.open(w / (case + ".tar"), "w") as tar:
        blob = tarfile.TarInfo("root/images/" + "a" * 64)
        blob.size = 4
        tar.addfile(blob, io.BytesIO(b"test"))
        link = tarfile.TarInfo("root/images/refs/debian.composefs")
        link.type, link.linkname = tarfile.SYMTYPE, target
        tar.addfile(link)
for case, path in [
    ("traversal", "root/../../outside"),
    ("mixed", "slot/initos.erofs"),
    ("ref-descendant", "root/images/refs/debian.composefs/child"),
]:
    with tarfile.open(w / (case + ".tar"), "w") as tar:
        item = tarfile.TarInfo(path)
        tar.addfile(item, io.BytesIO(b""))
PY
    for case in good escape absolute ref-chain traversal mixed ref-descendant; do
        mkdir "$WORK/$case"
        if ARCHIVE="$WORK/$case.tar" DEST="$WORK/$case" "$busybox_bin" sh -c \
            'set --; . "$SCRIPT"; _archive_extract "$ARCHIVE" "$DEST" root'; then
            [[ "$case" = good ]] || { echo "FAIL: accepted $case"; exit 1; }
            [[ "$(cat "$WORK/$case/root/images/refs/debian.composefs")" = test ]]
        else
            [[ "$case" != good ]] || { echo "FAIL: rejected safe relative root ref"; exit 1; }
            [[ -z "$(find "$WORK/$case" -mindepth 1 -print -quit)" ]]
        fi
    done
    [[ ! -e "$INITOS_ROOT/sidecar/bin/initos-host-update" ]]
    "$busybox_bin" sh <<'SH'
set --
. "$SCRIPT"
oci_layers() { echo sha256:fixture; }
_oci_extract() {
    mkdir -p "$3/images"
    printf untrusted > "$3/images/debian.composefs"
}
_initos_bin() { echo false; }
oci_pull() { echo "FAIL: fetched objects before signature" > "$UPDATE_DIR/early-fetch"; return 1; }
pull_root registry/images registry/objects debian.composefs && exit 1
[ ! -e "$UPDATE_DIR/early-fetch" ] || exit 1
SH
}

SUITE_ARGS=("$@")
run_suite_cases host_updater \
    slot_guards slot_paths recovery_stage boot_trial host_boot_update \
    oci_extract oci_quarantine scheduled_update two_stage_update update_boundaries

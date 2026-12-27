#!/usr/bin/env bash
# Offline tests for sidecar/bin/initos-installer (no QEMU, Nix builds, or /dev writes).
set -euo pipefail
source "$(cd "$(dirname "$0")/.." && pwd)/lib/harness.sh"
source "$INITOS_ROOT/tests/lib/busybox.sh"

cli() {
    local root=${INITOS_ROOT}
    local work=${WORK}
    python3 - "$root/flake.nix" <<'PY'
import pathlib, sys
text = pathlib.Path(sys.argv[1]).read_text()
package = text.split('initos-install-tools = pkgs.runCommand', 1)[1].split("'';", 1)[0]
assert '${initos}/bin/initos' in package
assert '${./sidecar/bin/initos-installer}' in package
assert package.count('\n        cp ') == 2
assert not any(tool in package for tool in ('nix-composefs', 'nixComposefs', 'composefs-info', 'cfsctl', 'regctl', 'crane', 'umoci'))
PY
    export FIXTURE="$work" CALLS="$work/calls"
    mkdir -p "$work/bin" "$work/sys/disk101" "$work/sys/disk102" \
        "$work/state/initos/boot-cfs/objects" "$work/release/img" "$work/source"
    # The fixture changes only device predicates/sysfs paths, not safety logic.
    sed -e 's/\[\[ -b /[[ -f /g; s/! -b /! -f /g' \
        -e "s|/sys/class/block/|$work/sys/|g" \
        -e "s|/sys/firmware/efi|$work/efi|g" \
        "$root/sidecar/bin/initos-installer" > "$work/installer"
    printf 101 > "$work/sys/disk101/partition"
    printf 102 > "$work/sys/disk102/partition"
    touch "$work/disk"
    cat > "$work/bin/mock" <<'SH'
#!/usr/bin/env bash
set -eu
tool=${0##*/}
# Transparent reads must not add calls (including reading CALLS itself).
if [[ "$tool" = cat && "$*" != /proc/1/comm ]]; then exec /bin/cat "$@"; fi
printf '%s' "$tool" >> "$CALLS"
printf ' <%s>' "$@" >> "$CALLS"
printf '\n' >> "$CALLS"
case "$tool" in
 cat)
    if [[ "$*" = /proc/1/comm ]]; then echo "${PID1_COMM:-systemd}"; else /bin/cat "$@"; fi;;
 systemctl) [[ ${SYSTEMCTL_FAIL:-0} = 0 ]] || exit 9;;
 id) echo 0;;
 lsblk)
    case "$2" in
      TYPE) echo disk;;
      PARTTYPE) echo "${PARTTYPE:-c12a7328-f81f-11d2-ba4b-00a0c93ec93b}";;
      PKNAME) echo disk;;
      NAME,PARTTYPE)
        echo "$FIXTURE/disk101 c12a7328-f81f-11d2-ba4b-00a0c93ec93b"
        [[ ${ESP_COUNT:-1} = 1 ]] || echo "$FIXTURE/disk102 c12a7328-f81f-11d2-ba4b-00a0c93ec93b";;
      MOUNTPOINTS) printf '%s' "${MOUNTED:-}";;
    esac;;
 blkid) if [[ "$*" = *PTTYPE* ]]; then echo gpt; else echo "${TARGET_GUID:-target-guid}"; fi;;
 sgdisk)
    case "$2" in 101:*) touch "$FIXTURE/disk101";; 102:*) touch "$FIXTURE/disk102";; esac;;
  partprobe|udevadm) ;;
  mountpoint) [[ -z "${MOUNTPOINT_ONLY:-}" || "${!#}" = "$MOUNTPOINT_ONLY" ]];;
 efibootmgr)
    if [[ $# = 0 || "$*" = -v ]]; then
        [[ ${EFI_FAIL:-0} = 0 ]] || exit 7
        printf 'BootCurrent: 0099\nBootOrder: 0007,0102,0101\n'
        [[ ${ENTRY_PRESENT:-1} = 0 ]] || echo 'Boot0101* stable HD(101,GPT,target-guid,0,0)/File(x)'
         echo 'Boot0099* current HD(101,GPT,running-guid,0,0)/File(x)'
         echo 'Boot0102* canary HD(102,GPT,target-guid,0,0)/File(x)'
    fi;;
 findmnt) case "$*" in *FSTYPE*) echo ext4;; *) echo "$FIXTURE/disk";; esac;;
 tune2fs) echo 'Filesystem features: encrypt verity';;
 initos) [[ "$1" = verity-enable && ${PROVISION_FAIL:-0} = 0 ]] || exit 8;;
 blockdev) stat -c %s "${!#}";;
 dd) [[ ${DD_FAIL:-0} = 0 ]] || exit 9; /usr/bin/dd "$@" status=none;;
  rsync|sync|reboot) ;;
 *) exit 99;;
esac
SH
    chmod +x "$work/bin/mock"
    for tool in id lsblk blkid sgdisk partprobe udevadm efibootmgr findmnt tune2fs \
        mountpoint initos blockdev dd rsync sync reboot cat systemctl; do
        ln -s mock "$work/bin/$tool"
    done
    export PATH="$work/bin:$PATH"
    run_cli() { bash "$work/installer" "$@" > "$work/log" 2>&1; }
    reject() { if run_cli "$@"; then echo "FAIL: accepted $*"; exit 1; fi; }
    : > "$CALLS"
    run_cli copy-composefs "$work/source" "$work/state/initos/boot-cfs"
    [[ $(wc -l < "$CALLS") = 1 ]]
    grep -q '^rsync <-aH> <--ignore-existing> <--protect-args>' "$CALLS"
    ! grep -q -- '--delete' "$CALLS"
    : > "$CALLS"
    reject --host root@fixture copy-composefs "$work/source" "$work/state/initos/boot-cfs"
    [[ ! -s "$CALLS" ]]
    reject --tools "$work/bin" status
    reject copy-composefs root@fixture:/source "$work/state"
    ! grep -Eq 'ssh|scp|--host|--tools|remote' "$work/installer"
    : > "$CALLS"
    reject efi-partitions "$work/disk"
    [[ ! -s "$CALLS" ]]
    : > "$CALLS"
    run_cli efi-partitions "$work/disk" --yes
    [[ -f "$work/disk101" && -f "$work/disk102" ]]
    [[ $(grep -c '^sgdisk ' "$CALLS") = 2 ]]
    ! grep -Eq -- 'mkfs|wipefs|--zap|<-d>|1:0|TPM|nix-store' "$CALLS"
    : > "$CALLS"
    run_cli efi-partitions "$work/disk" --yes
    ! grep -q '^sgdisk ' "$CALLS"
    PARTTYPE=wrong reject efi-partitions "$work/disk" --yes

    # Fresh installation needs no BootCurrent; real hardlinks/dd/readback into
    # fixture files exercise stale-file replacement and shared inode link counts.
    truncate -s 8192 "$work/disk101" "$work/disk102"
    for file in boot-initos-signed.vfat initos.erofs modules-test.erofs firmware-light.composefs slot.composefs; do
        printf '%0128d\n' 7 > "$work/state/initos/boot-cfs/objects/$file"
        printf '%s\t%s\n' "$file" "$file" >> "$work/release/img/slot.links"
    done
    mkdir "$work/state/initos/101"
    printf stale > "$work/state/initos/101/initos.erofs"
    printf keep > "$work/state/unrelated"
    : > "$CALLS"
    run_cli install-slot "$work/state" 101 "$work/disk101" --release "$work/release" --yes
    [[ "$work/state/initos/101/initos.erofs" -ef "$work/state/initos/boot-cfs/objects/initos.erofs" ]]
    [[ $(stat -c %h "$work/state/initos/101/boot-initos-signed.vfat") = 2 ]]
    [[ $(readlink "$work/state/initos/stable") = 101 && $(readlink "$work/state/initos/canary") = 102 ]]
    [[ $(cat "$work/state/unrelated") = keep ]]
    ! grep -q '^efibootmgr ' "$CALLS"
    ! grep -Eq 'rsync|mkfs|fscrypt|tpm|nix-store|reboot' "$CALLS"
    ! grep -Eq 'composefs-info|cfsctl|crane|regctl|umoci|nix-composefs|BootCurrent|sha256sum|verity-enable|--require-verity|openssl|fsverity digest' "$work/installer"
    head -c 129 "$work/disk101" | cmp "$work/state/initos/101/boot-initos-signed.vfat" -
    ! grep -q '^initos ' "$CALLS"
    touch "$work/state/initos/boot-cfs/.verity-ready"
    run_cli install-slot "$work/state" 102 "$work/disk102" --release "$work/release" --yes
    [[ ! -e "$work/state/initos/boot-cfs/.verity-ready" ]]
    : > "$CALLS"
    cp "$work/state/initos/102/boot-initos-signed.vfat" "$work/release/img/"
    mkdir -p "$work/release/img/composefs/objects"
    reject prepare-slot "$work/state/initos" 103 --release "$work/release" --yes
    reject prepare-slot "$work/state/initos" 102 --release "$work/release"
    [[ ! -s "$CALLS" ]]
    touch "$work/state/initos/boot-cfs/.verity-ready"
    reject prepare-slot "$work/state/initos" --release "$work/release" --yes
    ln -s 103 "$work/state/initos/next"
    reject prepare-slot "$work/state/initos" --release "$work/release" --yes
    [[ ! -s "$CALLS" ]]
    ln -sfn 102 "$work/state/initos/next"
    MOUNTPOINT_ONLY="$work/elsewhere" reject prepare-slot "$work/state/initos" --release "$work/release" --yes
    ! grep -q '^rsync ' "$CALLS"
    MOUNTPOINT_ONLY="$work/state" run_cli prepare-slot "$work/state/initos" --release "$work/release" --yes
    grep -Fx "Prepared slot 102: $work/state/initos/102/boot-initos-signed.vfat" "$work/log"
    [[ "$(readlink "$work/state/initos/next")" = 102 ]]
    grep -q '^rsync ' "$CALLS"
    ! grep -Eq '^(dd|efibootmgr|reboot) ' "$CALLS"
    [[ ! -e "$work/state/initos/boot-cfs/.verity-ready" ]]
    : > "$CALLS"
    touch "$work/state/initos/boot-cfs/.verity-ready"
    printf 'missing/object\tboot-initos-signed.vfat\n' > "$work/bad.links"
    MOUNTPOINT_ONLY="$work/state" reject prepare-slot "$work/state/initos" --manifest "$work/bad.links" --yes
    MOUNTPOINT_ONLY="$work/state" reject prepare-slot "$work/state/initos" --release "$work/release" --manifest "$work/release/img/slot.links" --yes
    [[ -f "$work/state/initos/boot-cfs/.verity-ready" ]]
    ! grep -Eq '^(rsync|dd|efibootmgr|reboot) ' "$CALLS"
    MOUNTPOINT_ONLY="$work/state" run_cli prepare-slot "$work/state/initos" --manifest "$work/release/img/slot.links" --yes
    grep -Fx "Prepared slot 102: $work/state/initos/102/boot-initos-signed.vfat" "$work/log"
    [[ "$work/state/initos/102/initos.erofs" -ef "$work/state/initos/boot-cfs/objects/initos.erofs" ]]
    ! grep -Eq '^(rsync|dd|efibootmgr|reboot) ' "$CALLS"
    [[ -f "$work/state/initos/boot-cfs/.verity-ready" ]]
    : > "$CALLS"
    run_cli install-slot "$work/state" 101 --release "$work/release" --yes
    grep -q "^dd .*of=$work/disk101" "$CALLS"
    : > "$CALLS"
    ESP_COUNT=2 reject install-slot "$work/state" 101 --release "$work/release" --yes
    ! grep -q '^dd ' "$CALLS"
    reject install-slot "$work/state" 103 "$work/disk102" --release "$work/release" --yes
    mkdir -p "$work/efi/efivars"
    # Even on UEFI, installation never reads or writes firmware variables.
    : > "$CALLS"
    ENTRY_PRESENT=0 run_cli install-slot "$work/state" 101 "$work/disk101" --release "$work/release" --yes
    ! grep -q '^efibootmgr ' "$CALLS"
    ! grep -Eq '<-o>|<-n>|<-B>' "$CALLS"
    : > "$CALLS"
    run_cli install-slot "$work/state" 101 "$work/disk101" --release "$work/release" --yes
    ! grep -q '<-C>' "$CALLS"
    TARGET_GUID=other run_cli install-slot "$work/state" 101 "$work/disk101" --release "$work/release" --yes
    rmdir "$work/efi/efivars"
    # Explicit overwrite of the running slot is allowed, even when EFI cannot
    # be inspected. No metadata/signature/closure/digest validation is requested.
    : > "$CALLS"
    TARGET_GUID=running-guid EFI_FAIL=1 run_cli install-slot "$work/state" 101 "$work/disk101" \
        --manifest "$work/release/img/slot.links" --yes
    ! grep -Eq '^efibootmgr |<verify>|<verity-enable>|nix-composefs|composefs-info' "$CALLS"
    DD_FAIL=1 reject install-slot "$work/state" 101 "$work/disk101" --release "$work/release" --yes
    : > "$CALLS"
    reject arm-reboot 102 "$work/disk102"
    ! grep -q '^reboot ' "$CALLS"
    reject arm-reboot 102 "$work/disk102" --yes
    ! grep -q '^efibootmgr ' "$CALLS"
    ! grep -q '^reboot ' "$CALLS"
    ! grep -q '<-o>' "$CALLS"
    : > "$CALLS"
    SYSTEMCTL_FAIL=1 reject reboot --yes
    grep -q '^systemctl <reboot>' "$CALLS"
    ! grep -q '^reboot ' "$CALLS"
    PID1_COMM=unknown reject reboot --yes
    rmdir "$work/efi"
    : > "$CALLS"
    # Source an explicit already-installed slot link list.
    run_cli install-slot "$work/state" 102 "$work/disk102" --clone-slot "$work/state/initos/101" --yes
    [[ "$work/state/initos/102/initos.erofs" -ef "$work/state/initos/101/initos.erofs" ]]
    ! grep -q '^efibootmgr ' "$CALLS"
    : > "$CALLS"
    ! grep -Eq 'efibootmgr|efi-readvar|verity-provision|fscrypt|cryptsetup' "$work/installer"
    (
        set --
        source "$root/sidecar/bin/setup-initos-host"
        : > "$CALLS"
        PROVISION_FAIL=1
        export PROVISION_FAIL
        if prepare_state "$work/state"; then echo "FAIL: preparation accepted failure"; exit 1; fi
        [[ ! -e "$work/state/initos/boot-cfs/.verity-ready" ]]
        PROVISION_FAIL=0
        prepare_state "$work/state"
        [[ -f "$work/state/initos/boot-cfs/.verity-ready" ]]
        : > "$CALLS"
        prepare_state "$work/state"
        [[ ! -s "$CALLS" ]]
    )
}

busybox() {
    local root=${INITOS_ROOT}
    local work=${WORK}
    local bb bash
    bb=$(realpath "$(initos_busybox)")
    bash=$(command -v bash)
    mkdir -p "$work/bin" "$work/state/initos/boot-cfs/objects" "$work/release/img"
    "$bb" --list | while read -r applet; do
        ln -s "$bb" "$work/bin/$applet"
    done
    ln -sf "$bash" "$work/bin/bash"
    # No real block devices, mounts or EFI writes. Only device/mount inspection
    # is mocked; all path operations and the ESP write use actual BusyBox applets.
    sed 's/\[\[ -b /[[ -f /g; s/! -b /! -f /g' \
        "$root/sidecar/bin/initos-installer" > "$work/installer"
    rm "$work/bin/mountpoint"
    printf '#!/bin/sh\nexit 0\n' > "$work/bin/mountpoint"
    chmod +x "$work/bin/mountpoint"
    export PATH="$work/bin"
    run_cli() { "$bash" "$work/installer" "$@"; }
    reject() {
        if run_cli "$@" > "$work/error" 2>&1; then
            echo "FAIL: unexpectedly accepted $*" >&2; exit 1
        fi
    }
    printf 'fixture ESP bytes\n' > "$work/state/initos/boot-cfs/objects/esp"
    printf 'fixture composefs\n' > "$work/state/initos/boot-cfs/objects/slot"
    printf 'esp\tboot-initos-signed.vfat\nslot\tslot.composefs\n' > "$work/release/img/slot.links"
    truncate -s 8192 "$work/esp"
    touch "$work/state/initos/boot-cfs/.verity-ready"
    ln -s "$work/state" "$work/state-link"
    run_cli install-slot "$work/state-link" 101 "$work/esp" --release "$work/release" --yes
    [[ "$work/state/initos/101/slot.composefs" -ef "$work/state/initos/boot-cfs/objects/slot" ]]
    cmp "$work/esp" "$work/state/initos/101/boot-initos-signed.vfat"
    [[ ! -e "$work/state/initos/boot-cfs/.verity-ready" ]]
    [[ $(readlink "$work/state/initos/stable") = 101 ]]
    [[ $(readlink "$work/state/initos/canary") = 102 ]]
    # Reinstallation replaces stale links and copies slot.links using BusyBox too.
    run_cli install-slot "$work/state" 102 "$work/esp" --clone-slot "$work/state/initos/101" --yes
    cmp "$work/state/initos/101/slot.links" "$work/state/initos/102/slot.links"
    # BusyBox canonicalization alone accepts missing leaves/dangling links.
    # The installer must reject them before creating any slot directories.
    realpath "$work/missing" >/dev/null
    ln -s "$work/missing" "$work/dangling"
    for state in "$work/missing" "$work/dangling" "$work/no/parent"; do
        reject install-slot "$state" 101 "$work/esp" --release "$work/release" --yes
        grep -q 'path must exist' "$work/error"
        [[ ! -e "$state" ]]
    done
    reject install-slot "$work/state" 101 "$work/missing-esp" --release "$work/release" --yes
    grep -q 'path must exist' "$work/error"
    reject state-partition "$work/missing-disk" --yes
    grep -q 'path must exist' "$work/error"
    # Mountpoint parents may be absent: BusyBox realpath cannot canonicalize them.
    # Only inspection/mount are mocked; mkdir/find and all path checks remain real.
    (
        source "$root/sidecar/bin/initos-installer"
        state_device() { :; }
        blkid() { echo ext4; }
        e2label() { echo STATE; }
        findmnt() { return 1; }
        mount() { [[ "$*" = "-t ext4 -- $work/esp $work/new/parents/mount" ]]; }
        yes=1
        mount_state "$work/esp" "$work/new/parents/mount"
        [[ -d "$work/new/parents/mount" ]]
    )
    # Exercise the raw-media seek flags too, without partition-tool/device access.
    (
        source "$root/sidecar/bin/initos-installer"
        sgdisk() {
            printf '%s\n' 'First sector: 8' 'Last sector: 31' \
                'Partition GUID code: C12A7328-F81F-11D2-BA4B-00A0C93EC93B (EFI system partition)'
        }
        truncate -s 16384 "$work/raw"
        yes=1
        write_esp "$work/raw#101" "$work/state/initos/boot-cfs/objects/esp"
        dd if="$work/raw" of="$work/readback" bs=1 skip=4096 count=18 status=none
        cmp "$work/readback" "$work/state/initos/boot-cfs/objects/esp"
        [[ $(stat -c %s "$work/raw") = 16384 ]]
    )
}

config() {
    local root=${INITOS_ROOT}
    local work=${WORK}
    mkdir -p "$work/bin" "$work/state/c/home/admin/etc" "$work/defaults" "$work/outside"
    cat > "$work/bin/findmnt" <<'SH'
#!/bin/sh
[ "${MOUNTED:-1}" = 1 ] || exit 1
case "$*" in *FSTYPE) echo ext4;; *OPTIONS) echo "${OPTIONS:-rw,relatime}";; *) exit 1;; esac
SH
    cat > "$work/bin/lsattr" <<'SH'
#!/bin/sh
printf '%s %s\n' "${FLAGS:----E----------}" "$2"
SH
    chmod +x "$work/bin/"*
    export PATH="$work/bin:$PATH"
    run_cli() { bash "$root/sidecar/bin/initos-installer" install-config "$work/state" "$work/defaults" "$@"; }
    reject() {
        if run_cli "$@" > "$work/log" 2>&1; then
            echo "FAIL: unexpectedly accepted install-config $*" >&2
            exit 1
        fi
    }
    printf 'normal ssh\n' > "$work/defaults/ssh-mesh.toml"
    printf 'normal mesh\n' > "$work/defaults/lmesh.toml"
    printf 'hook\n' > "$work/defaults/init-host-hook.toml"
    printf 'normal console\n' > "$work/defaults/init-console.toml"
    printf 'privileged rescue\n' > "$work/defaults/initos-console.toml"
    local dest="$work/state/c/home/admin/etc/mesh-init"
    reject
    MOUNTED=0 reject --yes
    OPTIONS=ro reject --yes
    FLAGS=-------------- reject --yes
    reject --offline --yes
    [[ ! -e "$dest" ]]
    # Locked c cannot expose its plaintext canonical children.
    mv "$work/state/c/home" "$work/locked-home"
    reject --yes
    [[ ! -e "$work/state/c/home" ]]
    mv "$work/locked-home" "$work/state/c/home"
    # Unprepared STATE must not be provisioned by this stage.
    mv "$work/state/c" "$work/saved-c"
    reject --yes
    [[ ! -e "$work/state/c" ]]
    mv "$work/saved-c" "$work/state/c"
    mv "$work/state/c/home/admin" "$work/saved-system"
    reject --yes
    [[ ! -e "$work/state/c/home/admin" ]]
    mv "$work/saved-system" "$work/state/c/home/admin"
    # Refuse every directory link, including one whose target remains on STATE.
    for relative in c c/home c/home/admin c/home/admin/etc; do
        mv "$work/state/$relative" "$work/saved"
        ln -s "$work/saved" "$work/state/$relative"
        reject --yes
        rm "$work/state/$relative"
        mv "$work/saved" "$work/state/$relative"
    done
    ln -s "$work/outside" "$dest"
    reject --yes
    [[ -z $(ls -A "$work/outside") ]]
    rm "$dest"
    # Validate defaults before creating the destination.
    mv "$work/defaults/lmesh.toml" "$work/lmesh.toml"
    ln -s "$work/lmesh.toml" "$work/defaults/lmesh.toml"
    reject --yes
    [[ ! -e "$dest" ]]
    rm "$work/defaults/lmesh.toml"
    mv "$work/lmesh.toml" "$work/defaults/lmesh.toml"
    run_cli --yes
    for name in ssh-mesh.toml lmesh.toml init-host-hook.toml init-console.toml; do
        cmp "$work/defaults/$name" "$dest/$name"
    done
    [[ ! -e "$dest/initos-console.toml" ]]
    printf 'operator\n' > "$dest/ssh-mesh.toml"
    rm "$dest/lmesh.toml" "$dest/init-host-hook.toml"
    ln -s /dev/null "$dest/lmesh.toml"
    ln -s "$work/outside/missing" "$dest/init-host-hook.toml"
    run_cli --yes
    [[ $(cat "$dest/ssh-mesh.toml") = operator ]]
    [[ $(readlink "$dest/lmesh.toml") = /dev/null ]]
    [[ $(readlink "$dest/init-host-hook.toml") = "$work/outside/missing" ]]
    [[ ! -e "$work/outside/missing" ]]
    # Old service names are not silently migrated or duplicated, including masks.
    cp "$dest/init-console.toml" "$work/normal"
    ln -s /missing "$dest/initos-console.toml"
    reject --yes
    cmp "$work/normal" "$dest/init-console.toml"
    rm "$dest/init-console.toml"
    reject --yes
    [[ ! -e "$dest/init-console.toml" ]]
    [[ $(readlink "$dest/initos-console.toml") = /missing ]]
}

raw() {
    local installer="$INITOS_ROOT/sidecar/bin/initos-installer"
    local work=${WORK}
    local disk="$work/disk.raw"
    mkdir -p "$work/source/objects/ab" "$work/state/initos/boot-cfs" "$work/release/img"
    truncate -s 384M "$disk"
    sgdisk -o "$disk"
    "$installer" efi-partitions "$disk" --yes
    "$installer" efi-partitions "$disk" --yes
    "$installer" state-partition "$disk" --yes
    "$installer" mount "$disk#1" "$work/mount" --yes
    [[ ! -e "$work/mount" ]]

    # Trusted test-only manifest. No signatures or production artifact inputs.
    truncate -s 64M "$work/source/objects/ab/esp"
    mformat -i "$work/source/objects/ab/esp" ::
    printf 'test metadata\n' > "$work/source/objects/ab/slot"
    printf 'test payload\n' > "$work/source/objects/ab/root"
    printf 'ab/esp\tboot-initos-signed.vfat\nab/slot\tslot.composefs\nab/root\tinitos.erofs\n' \
        > "$work/release/img/slot.links"
    "$installer" copy-composefs "$work/source" "$work/state/initos/boot-cfs"
    "$installer" install-slot "$work/state" 101 "$disk#101" \
        --release "$work/release" --offline --yes
    [[ "$work/state/initos/101/initos.erofs" -ef "$work/state/initos/boot-cfs/objects/ab/root" ]]
    "$installer" state-partition "$disk" --source "$work/state" --yes
    # Repeat without --source must preserve the populated filesystem byte-for-byte.
    local before
    before=$(sha256sum "$disk")
    "$installer" state-partition "$disk" --yes
    [[ "$(sha256sum "$disk")" = "$before" ]]
    if "$installer" install-slot "$work/state" 101 "$disk#101" --release "$work/release" --yes; then
        echo "FAIL: accepted raw install without explicit --offline" >&2; exit 1
    fi
    if "$installer" write-esp "$disk#1" "$work/source/objects/ab/esp" --yes; then
        echo "FAIL: wrote ESP to STATE" >&2; exit 1
    fi
    [[ "$(sha256sum "$disk")" = "$before" ]]
    truncate -s 65M "$work/oversize.vfat"
    if "$installer" write-esp "$disk#102" "$work/oversize.vfat" --yes; then
        echo "FAIL: accepted oversized ESP payload" >&2; exit 1
    fi
    [[ "$(sha256sum "$disk")" = "$before" ]]
    sgdisk -p "$disk"
    local start count debugfs_image
    start=$(sgdisk -i 1 "$disk" | sed -n 's/^First sector: \([0-9]*\).*/\1/p')
    blkid -p -O "$((start * 512))" "$disk"
    debugfs_image="$work/state.ext4"
    count=$(sgdisk -i 1 "$disk" | sed -n 's/^Partition size: \([0-9]*\).*/\1/p')
    dd if="$disk" of="$debugfs_image" bs=512 skip="$start" count="$count" status=none
    debugfs -R 'cat /initos/101/initos.erofs' "$debugfs_image" 2>/dev/null | grep -qx 'test payload'
    debugfs -R 'stat /initos/101/initos.erofs' "$debugfs_image" 2>/dev/null | grep -q 'Links: 2'
    mshowfat -i "$disk@@1048576" :: >/dev/null
}

state() {
    local root=${INITOS_ROOT}
    local work=${WORK}
    export FIXTURE="$work" CALLS="$work/calls"
    mkdir -p "$work/bin" "$work/empty" "$work/sys/disk1"
    echo 1 > "$work/sys/disk1/partition"
    touch "$work/disk" "$work/usb" "$work/usb1"
    sed -e 's/\[\[ -b /[[ -f /g; s/! -b /! -f /g' \
        -e "s|/sys/class/block/|$work/sys/|g" \
        "$root/sidecar/bin/initos-installer" > "$work/installer"
    cat > "$work/bin/mock" <<'SH'
#!/usr/bin/env bash
set -eu
tool=${0##*/}
printf '%s' "$tool" >> "$CALLS"; printf ' <%s>' "$@" >> "$CALLS"; echo >> "$CALLS"
case "$tool" in
 id) echo "${MOCK_UID:-0}";;
 lsblk)
    case "$*" in
      *NAME,TYPE,PARTLABEL,PARTTYPE*)
        echo "$FIXTURE/disk disk"
        [[ ! -f "$FIXTURE/disk1" ]] || echo "$FIXTURE/disk1 part ${PARTLABEL:-$(cat "$FIXTURE/partlabel")} linux"
        [[ ${DUPLICATE:-0} = 0 ]] || echo "$FIXTURE/disk2 part STATE linux"
        # A USB STATE exists, but is never part of the selected disk's listing.
        ;;
      *PARTTYPE*) echo "${PARTTYPE:-linux}";;
      *MOUNTPOINTS*) printf '%s' "${SOURCE_MOUNT:-}";;
      *MAJ:MIN*) echo 8:1;;
      *TYPE*) if [[ "${!#}" = "$FIXTURE/disk" ]]; then echo disk; else echo part; fi;;
    esac;;
 blkid)
    FS=${FS:-$(cat "$FIXTURE/fs" 2>/dev/null || echo blank)}
    if [[ "$*" = *PTTYPE* ]]; then echo gpt
    elif [[ "${FS:-blank}" = blank ]]; then exit "${PROBE_RC:-2}"
    elif [[ "$*" = *TYPE* ]]; then echo "$FS"
    else echo "TYPE=$FS"; fi;;
 sgdisk)
    [[ ${PARTITION_FAIL:-0} = 0 ]] || exit 9
    if [[ "$1" = -n ]]; then touch "$FIXTURE/disk1"; echo InitOS-STATE-new > "$FIXTURE/partlabel"
    else echo STATE > "$FIXTURE/partlabel"; fi;;
 tune2fs) echo "Filesystem features: ${FEATURES:-encrypt verity}";;
 e2label) if [[ $# = 1 ]]; then echo "${LABEL:-STATE}"; fi;;
 findmnt) [[ ${FINDMNT_FAIL:-0} = 0 ]] || exit 8
    [[ -n "${MOUNTED:-}" ]] || exit 1; echo "$MOUNTED";;
 mkfs.ext4) [[ ${FORMAT_FAIL:-0} = 0 ]] || exit 9; echo ext4 > "$FIXTURE/fs";;
 partprobe|udevadm|mount) ;;
 *) exit 99;;
esac
SH
    chmod +x "$work/bin/mock"
    for tool in id lsblk blkid sgdisk partprobe udevadm tune2fs e2label findmnt mkfs.ext4 mount; do
        ln -s mock "$work/bin/$tool"
    done
    export PATH="$work/bin:$PATH"
    run_cli() { bash "$work/installer" "$@" > "$work/log" 2>&1; }
    reject() { if run_cli "$@"; then echo "FAIL: accepted $*"; exit 1; fi; }
    reset_calls() { : > "$CALLS"; }
    reset_calls
    reject state-partition "$work/disk"
    ! grep -q '^sgdisk' "$CALLS"
    reset_calls
    PARTITION_FAIL=1 reject state-partition "$work/disk" --yes
    [[ ! -f "$work/disk1" ]]
    ! grep -Eq 'partprobe|udevadm|mkfs' "$CALLS"
    reset_calls
    FORMAT_FAIL=1 reject state-partition "$work/disk" --yes
    grep -q '^sgdisk <-n> <1:0:0> <-t> <1:8300> <-c> <1:InitOS-STATE-new>' "$CALLS"
    [[ $(cat "$work/partlabel") = InitOS-STATE-new ]]
    reset_calls
    MOCK_UID=1000 run_cli state-partition "$work/disk" --yes
    [[ $(grep -c '^mkfs.ext4 <-b> <4096> <-O> <encrypt,verity,\^inline_data> <-L> <STATE>' "$CALLS") = 1 ]]
    ! grep -q '^id ' "$CALLS"
    ! grep -Eq '^sgdisk <-n>|^mount |usb|fscrypt|tpm' "$CALLS"
    [[ $(cat "$work/partlabel") = STATE ]]
    reset_calls
    run_cli state-partition "$work/disk" --yes
    ! grep -Eq '^sgdisk|^mkfs' "$CALLS"
    FS=ext4 LABEL=old run_cli state-partition "$work/disk" --yes
    grep -q 'use label-state' "$work/log"
    ! grep -Eq '^mkfs|^e2label .*<STATE>' "$CALLS"
    FS=blank run_cli state-partition "$work/disk" --yes
    ! grep -q '^mkfs' "$CALLS"
    PARTLABEL=unrelated reject state-partition "$work/disk" --yes
    DUPLICATE=1 reject state-partition "$work/disk" --yes
    touch "$work/disk2"
    reset_calls
    PARTLABEL=unrelated run_cli state-partition "$work/disk" "$work/disk1" --yes
    ! grep -q '^sgdisk' "$CALLS"
    reject state-partition "$work/disk" "$work/usb1" --yes
    PARTTYPE=c12a7328-f81f-11d2-ba4b-00a0c93ec93b reject state-partition "$work/disk" --yes
    FS=ext4 FEATURES=verity reject state-partition "$work/disk" --yes
    reset_calls
    FS=xfs run_cli state-partition "$work/disk" --yes
    ! grep -q '^mkfs' "$CALLS"
    FS=blank PROBE_RC=8 reject state-partition "$work/disk" --yes
    echo InitOS-STATE-new > "$work/partlabel"
    FS=xfs reject state-partition "$work/disk" --yes
    FS=blank SOURCE_MOUNT=/somewhere reject state-partition "$work/disk" --yes
    echo STATE > "$work/partlabel"
    rm "$work/disk1" "$work/fs" "$work/partlabel"
    reset_calls
    run_cli state-partition "$work/disk" --yes
    [[ $(grep -c '^mkfs.ext4 <-b> <4096> <-O> <encrypt,verity,\^inline_data> <-L> <STATE>' "$CALLS") = 1 ]]
    run_cli state-partition "$work/disk" --yes
    [[ $(grep -c '^mkfs.ext4 ' "$CALLS") = 1 ]]
    for old in partitions state-format mount-state efi; do
        reject "$old" "$work/disk1" --yes
        grep -q 'unknown stage' "$work/log"
    done
    reset_calls
    FS=ext4 reject label-state "$work/disk1"
    ! grep -q '^e2label' "$CALLS"
    FS=ext4 run_cli label-state "$work/disk1" --yes
    ! grep -q '^e2label .*<STATE>' "$work/calls"
    FS=ext4 LABEL=old run_cli label-state "$work/disk1" --yes
    grep -q "^e2label <$work/disk1> <STATE>" "$CALLS"
    reset_calls
    FS=xfs reject label-state "$work/disk1" --yes
    ! grep -Eq 'e2label|mkfs' "$CALLS"
    reset_calls
    FS=ext4 reject mount "$work/disk1" "$work/empty"
    ! grep -Eq '^findmnt|^mount ' "$CALLS"
    FS=ext4 MOUNTED=8:1 run_cli mount "$work/disk1" "$work/empty" --yes
    ! grep -q '^mount ' "$CALLS"
    FS=ext4 MOUNTED=8:2 reject mount "$work/disk1" "$work/empty" --yes
    ! grep -q '^mount ' "$CALLS"
    FS=ext4 FINDMNT_FAIL=1 reject mount "$work/disk1" "$work/empty" --yes
    ! grep -q '^mount ' "$CALLS"
    FS=ext4 LABEL=old reject mount "$work/disk1" "$work/empty" --yes
    FS=xfs reject mount "$work/disk1" "$work/empty" --yes
    touch "$work/empty/keep"
    FS=ext4 reject mount "$work/disk1" "$work/empty" --yes
    rm "$work/empty/keep"
    reset_calls
    FS=ext4 run_cli mount "$work/disk1" "$work/empty" --yes
    grep -q "^mount <-t> <ext4> <--> <$work/disk1> <$work/empty>" "$CALLS"
    ! grep -Eq 'LABEL=|mkfs|fscrypt|tpm|efi|usb' "$CALLS"
    python3 - "$root" <<'PY'
import pathlib, re, sys
root = pathlib.Path(sys.argv[1])
installer = (root / "sidecar/bin/initos-installer").read_text()
lines = installer.splitlines()
for i, line in enumerate(lines):
    if re.match(r"\w+\(\) \{", line):
        assert i and lines[i-1].startswith("#"), f"undocumented function: {line}"
host = (root / "sidecar/bin/setup-initos-host").read_text()
assert not re.search(r"^(disk_setup|setup_fs)\(\)", host, re.M)
assert not re.search(r"^(efi_entries|efi2)\(\)", host, re.M)
assert "mkfs.ext4" not in host
PY
}

SUITE_ARGS=("$@")
run_suite_cases installer cli busybox config raw state

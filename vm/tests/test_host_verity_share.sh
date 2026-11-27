#!/usr/bin/env bash
# Run as root in a private mount namespace, with e2fsprogs, fsverity and
# the C composefs tools on PATH. Uses disposable data, not the host CAS.
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/initos-host-verity.XXXXXX")
cleanup() {
    if mountpoint -q "$work/tree"; then umount "$work/tree" || return; fi
    if mountpoint -q "$work/disk"; then umount "$work/disk" || return; fi
    rm -rf "$work"
}
trap cleanup EXIT
mkdir -p "$work"/{disk,tree,source,objects}
truncate -s 64M "$work/state.img"
mkfs.ext4 -q -F -b 4096 -O verity "$work/state.img"
mount -o loop "$work/state.img" "$work/disk"
disk=$work/disk
mkdir "$disk/objects" "$disk/upper" "$disk/work"
head -c 65536 /dev/urandom > "$work/source/payload"
sha=$(sha256sum < "$work/source/payload")
digest=$(mkcomposefs --digest-store="$work/objects" --print-digest "$work/source" "$disk/meta")
# mkcomposefs can seal its own output. Copy bytes to new, unsealed inodes
# so the negative test does not depend on mkcomposefs or TMPDIR's filesystem.
cp -R --reflink=never "$work/objects/." "$disk/objects/"
fsverity enable "$disk/meta"
mapfile -d '' objects < <(find "$disk/objects" -type f -print0)
[[ ${#objects[@]} -eq 1 ]]
opts="verity,digest=$digest,basedir=$disk/objects"

# An unsealed object must not be readable through the host mount.
if mount.composefs -o "ro,$opts" "$disk/meta" "$work/tree"; then
    if sha256sum < "$work/tree/payload"; then
        echo "Host composefs read an unsealed object" >&2
        exit 1
    fi
    umount "$work/tree"
fi
fsverity enable "${objects[0]}"
for mode in lower upper; do
    if [[ $mode == lower ]]; then
        mount.composefs -o "ro,$opts" "$disk/meta" "$work/tree"
    else
        mount.composefs -o "rw,$opts,upperdir=$disk/upper,workdir=$disk/work" "$disk/meta" "$work/tree"
        printf 'host-local overlay state\n' > "$work/tree/local"
    fi
    CFS_MOUNT="$work/tree" CFS_PROBE=payload EXPECT_SHA256="${sha%% *}" \
        "$repo/vm/tests/vmrun_composefs.sh" "${1:-cloud-hypervisor}"
    if [[ $mode == upper ]]; then
        upper_sha=$(sha256sum < "$work/tree/local")
        CFS_MOUNT="$work/tree" CFS_PROBE=local EXPECT_SHA256="${upper_sha%% *}" \
            "$repo/vm/tests/vmrun_composefs.sh" "${1:-cloud-hypervisor}"
    fi
    umount "$work/tree"
done

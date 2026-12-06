#!/bin/sh
# Use an existing VM runtime to boot a scratch prepared virtiofs root.
set -eu
runtime=$(realpath "${1:?usage: $0 VM_RUNTIME}")
repo=$(cd "$(dirname "$0")/../.." && pwd)
scratch=${VM_SMOKE_DIR:-"$repo/target"}
mkdir -p "$scratch"
w=$(mktemp -d "$scratch/vm-prepared.XXXXXXXX")
launcher=${VM_SMOKE_VRUN:-"$repo/vm/bin/vrun"}
pod=smoke
root="$w/vol/$pod/rootfs"
busybox="$runtime/opt/ssh-mesh-kernel/busybox"
trap 'POD="$pod" WORK="$w/work" "$launcher" stop' EXIT
mkdir -p "$root"/sbin "$root"/dev "$root"/proc "$root"/sys "$root"/run \
    "$root"/tmp "$root"/x "$root"/lib/modules "$w/disks"
cp "$busybox" "$root/busybox"
cat > "$root/sbin/init" <<'INIT'
#!/busybox sh
set -eu
test "$$" = 1
/busybox mountpoint -q /proc || /busybox mount -t proc proc /proc
/busybox awk '
    $1 == "src" || $3 == "9p" || $3 == "virtiofs" || $3 == "overlay" {
        count++
        if ($1 == "src" && $2 == "/" && $3 == "virtiofs") found++
    }
    $2 == "/mnt/initos" { count++ }
    END { exit !(count == 1 && found == 1) }
' /proc/mounts
! /busybox mountpoint -q /x
/busybox mountpoint -q /dev || /busybox mount -t devtmpfs devtmpfs /dev
for disk in /dev/vd?; do
    [ -b "$disk" ] || continue
    /busybox mount -t ext4 -o ro "$disk" /x 2>/dev/null && break
done
/busybox mountpoint -q /x
/busybox umount /x
echo PREPARED-ROOT-PASS
exec /busybox poweroff -f
INIT
chmod 0755 "$root/sbin/init"
truncate -s 32M "$w/disks/$pod-data.img"
mkfs.ext4 -q -F -L X "$w/disks/$pod-data.img"

snapshot() {
    tar --sort=name -cf - -C "$root" . | sha256sum
}
for backend in ${VM_SMOKE_BACKEND:-qemu}; do
    snapshot > "$w/before"
    echo "VM log: $w/$backend.log"
    POD="$pod" POD_BASE="$w/vol" WORK="$w/work" IMGDIR="$w/disks" VIRT="$runtime" \
        SRC="$w/config" VIRT_ROOT_MODE=prepared NO_NET=1 virt="$backend" \
        timeout 45s "$launcher" start > "$w/$backend.log" 2>&1 ||
        { tail -100 "$w/$backend.log"; exit 1; }
    grep -aF PREPARED-ROOT-PASS "$w/$backend.log" || { tail -100 "$w/$backend.log"; exit 1; }
    POD="$pod" WORK="$w/work" "$launcher" stop
    test ! -e "$w/work/share"
    snapshot > "$w/after"
    cmp "$w/before" "$w/after"
done

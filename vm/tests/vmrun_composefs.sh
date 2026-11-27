#!/bin/bash
# Boot a VM whose rootfs is the initos sidecar erofs and mount a composefs
# image (metadata erofs + shared object store) inside it.
#
#   vmrun_composefs.sh <cloud-hypervisor|crosvm|qemu9p>
#
# Inputs (env, defaults relative to the repo):
#   VMTOOLS   target/nix/vm-tools     (cloud-hypervisor crosvm virtiofsd qemu)
#   VMKERNEL  target/nix/vm-kernel/opt/ssh-mesh-kernel
#   SIDECAR   target/artifacts/img/initos.erofs   (rootfs; init-vm is injected)
#   CFS_DIR   target/composefs/host17             (objects/ images/refs/)
#   CFS_REF   host17.composefs
#   CFS_MOUNT  export an existing host mount instead of the raw CAS
#   CFS_META_FILE=1  loop-mount metadata from the raw CAS share instead of vdb
#   CFS_PROBE  relative guest file to hash; EXPECT_SHA256 optionally checks it
#   MESH=1    boot mesh-init as PID 1 instead of the selftest
set -euo pipefail
cd "$(dirname "$0")/../.."
TOP=$PWD
hv=${1:-cloud-hypervisor}
VMTOOLS=${VMTOOLS:-$TOP/target/nix/vm-tools}
VMKERNEL=${VMKERNEL:-$TOP/target/nix/vm-kernel/opt/ssh-mesh-kernel}
SIDECAR=${SIDECAR:-$TOP/target/artifacts/img/initos.erofs}
CFS_DIR=${CFS_DIR:-$TOP/target/composefs/host17}
CFS_REF=${CFS_REF:-host17.composefs}
EROFS_BIN=${EROFS_BIN:-}
W=${W:-$TOP/target/vm/work-$hv}
MEM=${MEM:-1024}
MESH=${MESH:-0}
TIMEOUT=${TIMEOUT:-60}
[ -z "$EROFS_BIN" ] || export PATH="$EROFS_BIN:$PATH"

mkdir -p "$W"
exec 9>"$W/test.lock"
flock -n 9
rm -f "$W/cfs.sock" "$W/vsock.sock"

# 1. Rootfs = sidecar + vm init (until build.sh stages it itself).
if [ ! -f "$W/vm-root.erofs" ] || [ "$TOP/vm/bin/initos-init-vm" -nt "$W/vm-root.erofs" ] \
   || [ "$SIDECAR" -nt "$W/vm-root.erofs" ]; then
  rm -rf "$W/root"
  fsck.erofs --extract="$W/root" --no-preserve "$SIDECAR" >/dev/null
  cp "$TOP/vm/bin/initos-init-vm" "$W/root/opt/initos/bin/initos-init-vm"
  chmod 755 "$W/root/opt/initos/bin/initos-init-vm"
  mkfs.erofs --all-root -T0 -zlz4 "$W/vm-root.erofs" "$W/root" >/dev/null
fi
cmd="console=ttyS0 quiet printk.time=1 root=/dev/vda rootfstype=erofs ro rootwait"
cmd="$cmd init=/opt/initos/bin/initos-init-vm initos_cfs_tag=cfs"
share=$CFS_DIR
ch_disk=() crosvm_disk=() qemu_disk=()
if [ -n "${CFS_MOUNT:-}" ]; then
  share=$(realpath "$CFS_MOUNT")
  mountpoint -q "$share" || { echo "Not a host mount: $share" >&2; exit 1; }
  cmd="$cmd initos_cfs_mounted=1"
elif [ "${CFS_META_FILE:-0}" = 1 ]; then
  [[ "$CFS_REF" =~ ^[a-zA-Z0-9._-]+$ ]] || exit 2
  cmd="$cmd initos_cfs_meta=/run/cfs/store/images/refs/$CFS_REF"
else
  cp -L "$CFS_DIR/images/refs/$CFS_REF" "$W/meta.erofs"
  ch_disk=("path=$W/meta.erofs,readonly=on,image_type=raw")
  crosvm_disk=(--block "$W/meta.erofs,ro=true,root=false")
  qemu_disk=(-drive "file=$W/meta.erofs,if=virtio,readonly=on,format=raw")
  cmd="$cmd initos_cfs_meta=/dev/vdb"
fi
if [ -n "${CFS_PROBE:-}" ]; then
  [[ "$CFS_PROBE" =~ ^[a-zA-Z0-9._/-]+$ ]] || exit 2
  cmd="$cmd initos_cfs_probe=$CFS_PROBE"
fi
if [ -n "${CFS_MEASURE:-}" ]; then
  [[ "$CFS_MEASURE" =~ ^[a-f0-9]{2}/[a-f0-9]{62}$ ]] || exit 2
  cmd="$cmd initos_cfs_measure=$CFS_MEASURE"
fi
if [ "${CFS_REQUIRE_VERITY:-0}" = 1 ]; then
  cmd="$cmd initos_cfs_test_require_verity=1"
fi
if [ "$MESH" = 1 ]; then cmd="$cmd initos_mesh=1"; else cmd="$cmd initos_selftest=1"; fi

cleanup() {
  if [ -n "${fs_pid:-}" ]; then
    kill "$fs_pid" 2>/dev/null || true
    wait "$fs_pid" 2>/dev/null || true
  fi
}
trap cleanup EXIT

start_virtiofsd() {
  "$VMTOOLS/bin/virtiofsd" --socket-path="$W/cfs.sock" --shared-dir="$share" \
    --tag=cfs --sandbox none --readonly --cache=auto --log-level=error \
    >"$W/virtiofsd.log" 2>&1 &
  fs_pid=$!
  for _ in $(seq 50); do [ -S "$W/cfs.sock" ] && return 0; sleep 0.1; done
  echo "virtiofsd failed" >&2; cat "$W/virtiofsd.log" >&2; exit 1
}

run_vm() {
case "$hv" in
cloud-hypervisor)
  start_virtiofsd
  timeout "$TIMEOUT" "$VMTOOLS/bin/cloud-hypervisor" --kernel "$VMKERNEL/vmlinux" \
    --cmdline "$cmd" --cpus boot=2 --memory size=${MEM}M,shared=on \
    --disk path="$W/vm-root.erofs",readonly=on,image_type=raw \
         "${ch_disk[@]}" \
    --fs tag=cfs,socket="$W/cfs.sock" \
    --vsock cid=3,socket="$W/vsock.sock" \
    --serial tty --console off
  ;;
crosvm)
  start_virtiofsd
  # crosvm: no --memory shared requirement for vhost-user fs? it needs
  # shared guest memory, which crosvm provides by default.
  timeout "$TIMEOUT" "$VMTOOLS/bin/crosvm" run --disable-sandbox \
    --mem "$MEM" --cpus 2 \
    --block "$W/vm-root.erofs,ro=true,root=false" \
    "${crosvm_disk[@]}" \
    --vhost-user "type=fs,socket=$W/cfs.sock" \
    --vsock cid=3 \
    --serial type=stdout,hardware=serial,console=true,stdin=true \
    -p "$cmd" "$VMKERNEL/bzImage"
  ;;
qemu9p)
  # 9p instead of virtiofs for the object store (no daemon needed).
  timeout "$TIMEOUT" "$VMTOOLS/bin/qemu-system-x86_64" -enable-kvm -cpu host -m "$MEM" -smp 2 \
    -nographic -nic none -no-reboot -kernel "$VMKERNEL/bzImage" \
    -append "$cmd initos_cfs_proto=9p" \
    -drive file="$W/vm-root.erofs",if=virtio,readonly=on,format=raw \
    "${qemu_disk[@]}" \
    -fsdev local,id=cfs,path="$share",security_model=none,readonly=on \
    -device virtio-9p-pci,fsdev=cfs,mount_tag=cfs
  ;;
*) echo "usage: $0 cloud-hypervisor|crosvm|qemu9p" >&2; exit 2 ;;
esac
}

if [ "$MESH" = 1 ]; then
  run_vm 9>&-
else
  # Do not pipe the function: virtiofsd's PID must reach the EXIT trap.
  run_vm 9>&- >"$W/boot.log" 2>&1 || { cat "$W/boot.log"; exit 1; }
  cat "$W/boot.log"
  if [ "${CFS_REQUIRE_VERITY:-0}" = 1 ]; then
    grep -Fq 'INITOS-VM-TEST: composefs FAIL' "$W/boot.log"
    if grep -Fq 'INITOS-VM-TEST: composefs PASS' "$W/boot.log"; then exit 1; fi
  else
    grep -Fq 'INITOS-VM-TEST: composefs PASS' "$W/boot.log"
  fi
  if [ -n "${EXPECT_SHA256:-}" ]; then
    grep -Fxq "INITOS-VM-TEST: sha256 $EXPECT_SHA256" < <(tr -d '\r' < "$W/boot.log")
  fi
fi

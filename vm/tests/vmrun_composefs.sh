#!/usr/bin/env bash
# Unified single-boot VM test and runner built on vm/bin/vrun.
# Boots each requested hypervisor through vrun (start_composefs or start_mounted)
# and verifies mounts, /x/{init,run} hooks, loopback networking, and payload SHA-256.
#
#   vmrun_composefs.sh [cloud-hypervisor|crosvm|qemu9p|all ...]
#
# Inputs (env, defaults relative to the repo):
#   VMTOOLS          target/nix/vm-tools     (cloud-hypervisor crosvm virtiofsd qemu)
#   VMKERNEL         target/nix/vm-kernel/opt/ssh-mesh-kernel
#   SIDECAR          target/artifacts/img/initos.erofs
#   REPACK_INIT_VM=1 repack SIDECAR with local vm/bin/initos-init-vm (needs erofs-utils)
#   CFS_DIR/CFS_REF  composefs store dir + image ref (omit all sources for auto CAS)
#   CFS_MOUNT        export an existing host mount via vrun start_mounted
#   CFS_META_FILE=1  loop-mount metadata from the raw CAS share instead of vdb
#   CFS_PROBE        relative guest file to hash; EXPECT_SHA256 optionally checks it
#   MESH=1           boot mesh-init interactively instead of automated single-boot checks
set -euo pipefail

cd "$(dirname "$0")/../.."
TOP=$PWD

hvs=()
if [ "$#" -eq 0 ]; then
  hvs=(cloud-hypervisor)
else
  for arg in "$@"; do
    case "$arg" in
      all) hvs+=(cloud-hypervisor crosvm qemu9p) ;;
      cloud-hypervisor|crosvm|qemu9p) hvs+=("$arg") ;;
      *) echo "usage: $0 [cloud-hypervisor|crosvm|qemu9p|all ...]" >&2; exit 2 ;;
    esac
  done
fi

VMTOOLS=${VMTOOLS:-$TOP/target/nix/vm-tools}
VMKERNEL=${VMKERNEL:-$TOP/target/nix/vm-kernel/opt/ssh-mesh-kernel}
SIDECAR=${SIDECAR:-$TOP/target/artifacts/img/initos.erofs}
REPACK_INIT_VM=${REPACK_INIT_VM:-0}
CFS_DIR=${CFS_DIR:-}
CFS_REF=${CFS_REF:-}
CFS_MOUNT=${CFS_MOUNT:-}
CFS_META_FILE=${CFS_META_FILE:-0}
CFS_PROBE=${CFS_PROBE:-}
EXPECT_SHA256=${EXPECT_SHA256:-}
VM_STATE_DIR=${VM_STATE_DIR:-}
EROFS_BIN=${EROFS_BIN:-}
W=${W:-$TOP/target/vm/work}
MEM=${MEM:-1024}
CPUS=${CPUS:-2}
MESH=${MESH:-0}
TIMEOUT=${TIMEOUT:-60}
VM_CROSVM_SANDBOX=${VM_CROSVM_SANDBOX:-0}
[ -z "$EROFS_BIN" ] || export PATH="$EROFS_BIN:$PATH"

mkdir -p "$W"
exec 9>"$W/test.lock"
flock -n 9

# 1. Rootfs defaults to SIDECAR directly; opt into repacking when testing local init-vm edits.
rootfs=$SIDECAR
if [ "$REPACK_INIT_VM" = 1 ]; then
  rootfs=$W/vm-root.erofs
  if [ ! -f "$rootfs" ] || [ "$TOP/vm/bin/initos-init-vm" -nt "$rootfs" ] \
     || [ "$SIDECAR" -nt "$rootfs" ]; then
    rm -rf "$W/root"
    fsck.erofs --extract="$W/root" --no-preserve "$SIDECAR" >/dev/null
    cp "$TOP/vm/bin/initos-init-vm" "$W/root/opt/initos/bin/initos-init-vm"
    chmod 755 "$W/root/opt/initos/bin/initos-init-vm"
    mkfs.erofs --all-root -T0 -zlz4 "$rootfs" "$W/root" >/dev/null
    rm -rf "$W/root"
  fi
fi
[ -f "$rootfs" ] || { echo "Missing rootfs image: $rootfs" >&2; exit 1; }

kernel="$VMKERNEL/bzImage"
[ -f "$kernel" ] || kernel="$VMKERNEL/vmlinux"
[ -f "$kernel" ] || { echo "Missing VM kernel under $VMKERNEL" >&2; exit 1; }

# 2. Composefs workload source.
expected_hashes=()
if [ -n "$CFS_MOUNT" ]; then
  [ -z "$CFS_DIR$CFS_REF" ] || {
    echo "Do not combine CFS_MOUNT with CFS_DIR or CFS_REF" >&2
    exit 2
  }
  mode=start_mounted
  expect_ro=1
else
  mode=start_composefs
  expect_ro=0
  if [ -n "$CFS_DIR" ] && [ -z "$CFS_REF" ]; then
    echo "CFS_REF must be set when CFS_DIR is set" >&2
    exit 2
  elif [ -z "$CFS_DIR" ] && [ -n "$CFS_REF" ]; then
    echo "CFS_DIR must be set when CFS_REF is set" >&2
    exit 2
  elif [ -z "$CFS_DIR" ] && [ -z "$CFS_REF" ]; then
    command -v mkcomposefs >/dev/null 2>&1 || {
      echo "Missing mkcomposefs for auto-generated composefs (set CFS_DIR/CFS_REF or CFS_MOUNT)" >&2
      exit 1
    }
    auto_cas="$W/auto-cas"
    rm -rf "$auto_cas"
    mkdir -p "$auto_cas/source" "$auto_cas/cas/objects" "$auto_cas/cas/images/refs"
    head -c 65536 /dev/urandom > "$auto_cas/source/payload"
    auto_sha=$(sha256sum < "$auto_cas/source/payload")
    auto_sha=${auto_sha%% *}
    mkcomposefs --digest-store="$auto_cas/cas/objects" "$auto_cas/source" \
      "$auto_cas/cas/images/refs/smoke.composefs" >/dev/null
    CFS_DIR="$auto_cas/cas"
    CFS_REF="smoke.composefs"
    expected_hashes+=("$auto_sha payload")
  fi
fi

if [ -n "$CFS_PROBE" ]; then
  [[ "$CFS_PROBE" =~ ^[a-zA-Z0-9._/-]+$ ]] || exit 2
  expected_hashes+=("${EXPECT_SHA256:--} $CFS_PROBE")
elif [ -n "$EXPECT_SHA256" ]; then
  expected_hashes+=("$EXPECT_SHA256 payload")
fi

# 3. Boot each hypervisor via vm/bin/vrun with the same single-boot check suite.
for hv in "${hvs[@]}"; do
  hv_work="$W/$hv"
  mkdir -p "$hv_work/vrun"
  if [ "$MESH" = 1 ]; then
    state_dir=${VM_STATE_DIR:-$hv_work/state}
    mkdir -p "$state_dir"
    hooks=0
    mesh=1
    vsock_cid=${VSOCK_CID:-3}
  else
    state_dir="$hv_work/state"
    rm -rf "$state_dir"
    mkdir -p "$state_dir"
    cp "$TOP/vm/tests/guest/init.sh" "$state_dir/init"
    cp "$TOP/vm/tests/guest/run.sh" "$state_dir/run"
    chmod 755 "$state_dir/init" "$state_dir/run"
    printf '%s\n' "$expect_ro" > "$state_dir/expect_ro"
    if [ "${#expected_hashes[@]}" -gt 0 ]; then
      printf '%s\n' "${expected_hashes[@]}" > "$state_dir/expected.sha256"
    else
      : > "$state_dir/expected.sha256"
    fi
    hooks=1
    mesh=0
    vsock_cid=""
  fi

  vrun_env=(
    POD="vmtest-$hv"
    virt="$hv"
    WORK="$hv_work/vrun"
    VM_STATE_DIR="$state_dir"
    VIRT="$VMTOOLS"
    VIRT_KERNEL="$kernel"
    VIRT_ROOTFS="$rootfs"
    VIRT_CLOUD_HYPERVISOR="$VMTOOLS/bin/cloud-hypervisor"
    VIRT_CROSVM="$VMTOOLS/bin/crosvm"
    VIRT_QEMU="$VMTOOLS/bin/qemu-system-x86_64"
    VIRT_VIRTIOFSD="$VMTOOLS/bin/virtiofsd"
    vm_mem="${MEM}M"
    vm_mem_mb="$MEM"
    vm_cpu="$CPUS"
    VM_HOOKS="$hooks"
    VM_MESH="$mesh"
    VM_CROSVM_SANDBOX="$VM_CROSVM_SANDBOX"
    VSOCK_CID="$vsock_cid"
  )
  if [ -n "${VM_FS_SANDBOX:-}" ]; then
    vrun_env+=(VM_FS_SANDBOX="$VM_FS_SANDBOX")
  fi
  if [ "$mode" = start_mounted ]; then
    vrun_env+=(VM_TREE="$CFS_MOUNT" VM_TREE_WRITABLE=0)
  else
    vrun_env+=(VM_CFS_DIR="$CFS_DIR" VM_CFS_REF="$CFS_REF" VM_CFS_META_FILE="$CFS_META_FILE")
  fi

  if [ "$MESH" = 1 ]; then
    env "${vrun_env[@]}" "$TOP/vm/bin/vrun" "$mode"
  else
    echo "=== Testing $hv ($mode) ==="
    timeout -k 5 "$TIMEOUT" env "${vrun_env[@]}" "$TOP/vm/bin/vrun" "$mode" \
      </dev/null >"$hv_work/boot.log" 2>&1 || { cat "$hv_work/boot.log"; exit 1; }
    cat "$hv_work/boot.log"
    tr -d '\r' < "$hv_work/boot.log" > "$hv_work/boot.clean"
    grep -Eq '^INITOS-VM-TEST: uptime [0-9.]+s PASS$' "$hv_work/boot.clean"
    grep -Fq 'INITOS-VM: /x/run exited with status 0' "$hv_work/boot.clean"
    [[ $(cat "$state_dir/order") == $'init\nrun' ]]
    [[ $(cat "$state_dir/result") == PASS ]]
  fi
done

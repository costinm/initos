#!/usr/bin/env bash
# Offline tests for build/sign staging, composefs, firmware CAS/compression, initrd, and age CLI.
set -euo pipefail
source "$(cd "$(dirname "$0")/.." && pwd)/lib/harness.sh"

_resolve_pkg() {
    local var_name=$1 input_sub=$2 flake_attr=$3
    local current="${!var_name:-}"
    if [[ -n "$current" && -d "$current" ]]; then
        printf '%s\n' "$current"
        return 0
    fi
    if [[ -n "${INITOS_INPUTS:-}" && -d "$INITOS_INPUTS/$input_sub" ]]; then
        printf '%s\n' "$INITOS_INPUTS/$input_sub"
        return 0
    fi
    if command -v nix >/dev/null 2>&1; then
        nix build "path:${INITOS_ROOT}#${flake_attr}" --no-link --print-out-paths
        return 0
    fi
    echo "Missing ${var_name} (activate initos-dev or set ${var_name})" >&2
    return 1
}

cfs_image_tools() {
    local work=${WORK} cfs_bin
    NIX_COMPOSEFS_PKG=$(_resolve_pkg NIX_COMPOSEFS_PKG nix-composefs nixComposefs)
    cfs_bin="$NIX_COMPOSEFS_PKG/bin/cfs"
    mkdir -p "$work/source/sub" "$work/empty"
    printf 'inline\n' > "$work/source/small"
    head -c 8192 /dev/zero > "$work/source/sub/large"
    ln "$work/source/sub/large" "$work/source/hardlink"
    ln -s sub/large "$work/source/symlink"
    printf 'escaped path\n' > "$work/source/"$'space tab\tnewline\n'
    python3 - "$work/source/sub/large" <<'PY'
import os, sys
os.setxattr(sys.argv[1], "user.compat", b"composefs fixture")
PY
    env -i PATH=/nonexistent "$cfs_bin" mkimage --mtime 0 \
        --digest-store="$work/objects" --print-digest \
        "$work/source" "$work/a.img" > "$work/a.digest"
    env -i PATH=/nonexistent "$cfs_bin" mkimage --mtime 0 \
        --digest-store="$work/objects2" --print-digest \
        "$work/source" "$work/b.img" > "$work/b.digest"
    cmp "$work/a.img" "$work/b.img"
    cmp "$work/a.digest" "$work/b.digest"
    diff -r "$work/objects" "$work/objects2"
    env -i PATH=/nonexistent "$cfs_bin" objects "$work/a.img" > "$work/list"
    [[ -s "$work/list" ]]
    [[ -z "$(env -i PATH=/nonexistent "$cfs_bin" objects --missing --basedir="$work/objects" "$work/a.img")" ]]
    env -i PATH=/nonexistent "$cfs_bin" objects --missing --basedir="$work/empty" "$work/a.img" > "$work/missing"
    cmp "$work/list" "$work/missing"
    printf 'not an erofs image\n' > "$work/bad.img"
    if "$cfs_bin" objects "$work/bad.img" > /dev/null 2>&1; then
        echo "FAIL: invalid image accepted" >&2
        exit 1
    fi
    touch "$work/anchor.composefs"
    (
        . "$INITOS_ROOT/sidecar/bin/setup-initos-host" true
        _cfs_bin() { return 1; }
        if cas_missing "$work/objects" "$work/anchor.composefs"; then
            echo "FAIL: completeness check accepted missing cfs" >&2
            exit 1
        fi
    ) > "$work/error" 2>&1
    grep -q 'cas_missing: cfs required' "$work/error"
}

nix_composefs_staging() {
    local work=${WORK} tool
    NIX_COMPOSEFS_PKG=$(_resolve_pkg NIX_COMPOSEFS_PKG nix-composefs nixComposefs)
    export NIX_COMPOSEFS_PKG
    export out="$work/build"
    source "$INITOS_ROOT/scripts/build.sh" true
    cat > "$work/mock-busybox" <<'EOF'
#!/bin/sh
printf '%s\n' sh cat env
EOF
    chmod +x "$work/mock-busybox"
    export INITOS_BIN=/bin/true INITOS_LOGIN_BIN=/bin/true USE_BUSYBOX="$work/mock-busybox"
    export BASH_BIN="" BWRAP_BIN=""
    # Build synthetic ssh-mesh and dmesh packages using a real static ELF binary.
    mkdir -p "$work/mesh/bin" "$work/mesh/share/mesh-init/defaults" "$work/mesh/share/mesh/schemas/mesh/1"
    cp "$NIX_COMPOSEFS_PKG/bin/cfs" "$work/mesh/bin/mesh-init"
    printf '#!/usr/bin/env bash\nexit 0\n' > "$work/mesh/bin/run_bwrap.sh"
    chmod 755 "$work/mesh/bin/run_bwrap.sh"
    printf '[Service]\nExecStart = "ssh-mesh"\n' > "$work/mesh/share/mesh-init/defaults/ssh-mesh.toml"
    printf '{}\n' > "$work/mesh/share/mesh/schemas/mesh/1/tools.json"
    mkdir -p "$work/dmesh/bin" "$work/dmesh/etc/mesh-init" "$work/dmesh/share/mesh/schemas/lmesh/1"
    for tool in lmesh mesh-tun wpa_supplicant wpa_cli dmeshtui mesh-uart android-control-cli; do
        cp "$NIX_COMPOSEFS_PKG/bin/cfs" "$work/dmesh/bin/$tool"
    done
    printf '[Service]\nExecStart = "lmesh"\n' > "$work/dmesh/etc/mesh-init/lmesh.toml"
    printf 'schema\n' > "$work/dmesh/share/mesh/schemas/lmesh/1/schema.fval"
    export MESH_PKG="$work/mesh" DMESH_PKG="$work/dmesh"
    nix() { return 1; }
    export INITOS_NO_OCI_TOOLS=1
    _stage_sidecar "$work/root"
    [[ -x "$work/root/opt/initos/bin/initos-installer" ]]
    [[ ! -e "$work/root/opt/initos/bin/initos-usb-install" ]]
    cmp "$INITOS_LOGIN_BIN" "$work/root/opt/initos/bin/initos-login"
    [[ -z "$(find "$work/root/opt/initos/bin" -maxdepth 1 -type l -print)" ]]
    for tool in busybox sh cfs nix-cfs cfs-oci umoci regctl fsverity crane jq bash; do
        [[ ! -e "$work/root/opt/initos/bin/$tool" ]]
    done
    [[ ! -e "$work/root/usr/bin/bash" ]]
    [[ "$(readlink "$work/root/opt/busybox/bin/sh")" = busybox ]]
    [[ -x "$work/root/opt/ssh-mesh/bin/run_bwrap.sh" ]]
    for tool in cfs nix-cfs cfs-oci; do
        cmp "$NIX_COMPOSEFS_PKG/bin/$tool" "$work/root/opt/ssh-mesh/bin/$tool"
    done
    for tool in lmesh mesh-tun wpa_supplicant wpa_cli dmeshtui mesh-uart android-control-cli; do
        [[ -x "$work/root/opt/dmesh/bin/$tool" ]]
    done
    [[ -f "$work/root/opt/dmesh/etc/mesh-init/lmesh.toml" ]]
    [[ "$(readlink "$work/root/opt/dmesh/etc/schemas")" = ../share/mesh/schemas ]]
    [[ -f "$work/root/opt/dmesh/share/mesh/schemas/lmesh/1/schema.fval" ]]
    "$work/root/opt/ssh-mesh/bin/cfs" --help >/dev/null
    "$work/root/opt/ssh-mesh/bin/nix-cfs" --help >/dev/null
    # Verify direct ssh-mesh staging when cfs is already bundled in MESH_PKG.
    for tool in cfs nix-cfs cfs-oci; do
        cp "$NIX_COMPOSEFS_PKG/bin/$tool" "$work/mesh/bin/$tool"
    done
    NIX_COMPOSEFS_PKG="" _stage_mesh_stack "$work/mesh-direct"
    for tool in cfs nix-cfs cfs-oci; do
        cmp "$NIX_COMPOSEFS_PKG/bin/$tool" "$work/mesh-direct/opt/ssh-mesh/bin/$tool"
    done
    # Verify _stage_bash accepts static binaries and rejects dynamic ones.
    BASH_BIN="$NIX_COMPOSEFS_PKG/bin/cfs" _stage_bash "$work/root"
    [[ -x "$work/root/opt/initos/bin/bash" ]]
    [[ "$(readlink "$work/root/usr/bin/bash")" = /opt/initos/bin/bash ]]
    BASH_BIN="" _stage_bash "$work/root"
    [[ ! -e "$work/root/opt/initos/bin/bash" && ! -e "$work/root/usr/bin/bash" ]]
    if BASH_BIN="$(command -v bash)" _stage_bash "$work/root" 2>"$work/bash-err"; then
        echo "ERROR: accepted dynamically linked bash" >&2
        exit 1
    fi
    grep -q 'bash must be static' "$work/bash-err"
    # Verify _stage_mesh_stack rejects dynamic binaries in both MESH_PKG and DMESH_PKG.
    mkdir -p "$work/dyn-mesh/bin" "$work/dyn-dmesh/bin"
    cp /bin/sh "$work/dyn-mesh/bin/mesh-init"
    if MESH_PKG="$work/dyn-mesh" DMESH_PKG="" _stage_mesh_stack "$work/rejected-mesh"; then
        echo "ERROR: accepted dynamically linked ssh-mesh binary" >&2
        exit 1
    fi
    [[ ! -e "$work/rejected-mesh/opt/ssh-mesh/bin/mesh-init" ]]
    cp /bin/sh "$work/dyn-dmesh/bin/lmesh"
    for tool in mesh-tun wpa_supplicant wpa_cli; do
        cp "$NIX_COMPOSEFS_PKG/bin/cfs" "$work/dyn-dmesh/bin/$tool"
    done
    if MESH_PKG="" DMESH_PKG="$work/dyn-dmesh" _stage_mesh_stack "$work/rejected-dmesh"; then
        echo "ERROR: accepted dynamically linked dmesh binary" >&2
        exit 1
    fi
    [[ ! -e "$work/rejected-dmesh/opt/dmesh/bin/lmesh" ]]
    build_bin
    cmp "$INITOS_LOGIN_BIN" "$out/artifacts/bin/initos-login"
    for tool in cfs nix-cfs cfs-oci; do
        cmp "$NIX_COMPOSEFS_PKG/bin/$tool" "$out/artifacts/bin/$tool"
    done
    mkdir -p "$work/dynamic/bin"
    cp /bin/sh "$work/dynamic/bin/cfs"
    cp /bin/sh "$work/dynamic/bin/nix-cfs"
    if NIX_COMPOSEFS_PKG="$work/dynamic" _stage_nix_composefs "$work/rejected"; then
        echo "ERROR: accepted a dynamically linked binary" >&2
        exit 1
    fi
    [[ ! -e "$work/rejected/cfs" ]]
    mkdir -p "$work/src/bin"
    head -c 4096 /dev/zero > "$work/src/bin/app"
    env -i PATH=/nonexistent "$work/root/opt/ssh-mesh/bin/cfs" mkimage --mtime 0 \
        --digest-store="$work/mk-objects" "$work/src" "$work/mk.composefs"
    [[ -s "$work/mk.composefs" ]]
    [[ -n "$(env -i PATH=/nonexistent "$work/root/opt/ssh-mesh/bin/cfs" objects "$work/mk.composefs")" ]]
    local entry=g1w7hy3qg1w7hy3qg1w7hy3qg1w7hy3q-demo
    mkdir -p "$work/store/$entry/bin"
    head -c 4096 /dev/zero > "$work/store/$entry/bin/app"
    printf '/nix/store/%s\n' "$entry" > "$work/paths"
    env -i PATH=/nonexistent CFS_CAS="$work/cas" "$work/root/opt/ssh-mesh/bin/nix-cfs" \
        build --store "$work/store" --paths "$work/paths" --image staging-test
    [[ -L "$work/cas/images/refs/staging-test.cfs" ]]
    [[ -n "$(find "$work/cas/objects" -type f -print -quit)" ]]
}

firmware_cas() {
    local work=${WORK} digest keys
    mkdir -p "$work/tree/device" "$work/objects"
    python3 - "$work/tree/device/real.bin" <<'PY'
from pathlib import Path
import random
import sys
Path(sys.argv[1]).write_bytes(random.Random(0).randbytes(8192) * 16)
PY
    ln "$work/tree/device/real.bin" "$work/tree/device/hard.bin"
    ln -s device/real.bin "$work/tree/alias.bin"
    python3 "$INITOS_ROOT/linux/compress-firmware.py" "$work/tree"
    cmp "$work/tree/device/real.bin.zst" "$work/tree/device/hard.bin.zst"
    cfs mkimage --mtime 0 "$work/tree" "$work/firmware-light.composefs"
    cfs mkimage --mtime 0 "$work/tree" "$work/repeated.composefs"
    cmp "$work/firmware-light.composefs" "$work/repeated.composefs"
    digest=$(fsverity digest "$work/tree/device/real.bin.zst" | awk '{print $1}' | sed 's/^sha256://')
    mkdir -p "$work/objects/${digest:0:2}"
    ln -s "$work/tree/device/real.bin.zst" "$work/objects/${digest:0:2}/${digest:2}"
    cfs objects "$work/firmware-light.composefs" > "$work/objects.txt"
    grep -Fx "${digest:0:2}/${digest:2}" "$work/objects.txt"
    [[ -z "$(cfs objects --missing --basedir="$work/objects" "$work/firmware-light.composefs")" ]]
    dump.erofs --path=/alias.bin.zst "$work/firmware-light.composefs" > /dev/null
    dump.erofs --path=/device/real.bin.zst "$work/firmware-light.composefs" > /dev/null
    [[ $(find "$work/objects" -type l | wc -l) = 1 ]]
    keys="$INITOS_ROOT/prebuilt/testdata/uefi-keys"
    openssl dgst -sha256 -sign "$keys/db.key" -out "$work/metadata.sig" \
        "$work/firmware-light.composefs"
    openssl x509 -in "$keys/db.crt" -pubkey -noout > "$work/public.pem"
    openssl dgst -sha256 -verify "$work/public.pem" -signature "$work/metadata.sig" \
        "$work/firmware-light.composefs"
    printf '\001' >> "$work/repeated.composefs"
    if openssl dgst -sha256 -verify "$work/public.pem" -signature "$work/metadata.sig" \
        "$work/repeated.composefs" > /dev/null 2>&1; then
        echo 'Modified metadata incorrectly verified' >&2
        exit 1
    fi
}

firmware_compression() {
    python3 - "$INITOS_ROOT/linux/compress-firmware.py" "$WORK" <<'PY'
import importlib.util
from pathlib import Path
import shutil
import subprocess
import sys

script_path = Path(sys.argv[1])
work = Path(sys.argv[2])
spec = importlib.util.spec_from_file_location("compression", script_path)
compression = importlib.util.module_from_spec(spec)
spec.loader.exec_module(compression)

root = work / "one"
(root / "device").mkdir(parents=True)
payload = b"known kernel firmware content\n" * 4096
(root / "device/real.bin").write_bytes(payload)
(root / "device/alias.bin").symlink_to("real.bin")
(root / "chain.bin").symlink_to("device/alias.bin")
(root / "diralias").symlink_to("device", target_is_directory=True)
(root / "hard.bin").hardlink_to(root / "device/real.bin")
for name in ("LICENSE", "README", "regulatory.db", "regulatory.db.p7s",
             "native.gz", "already.xz", "already.zst", "edid/screen.bin",
             "nvidia/gsp.bin", "intel/sof/fw.ri", "config.tplg"):
    path = root / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(payload)
(root / "userspace.txt").symlink_to("hard.bin")
(root / "protected").mkdir()
(root / "protected/raw.bin").write_bytes(payload)
(root / "amd-ucode").symlink_to("protected", target_is_directory=True)
second = work / "two"
shutil.copytree(root, second, symlinks=True)
for tree in (root, second):
    compression.compress(tree)
    assert not (tree / "device/real.bin").exists()
    for name in ("device/real.bin", "device/alias.bin", "chain.bin", "diralias/alias.bin"):
        path = tree / (name + ".zst")
        assert subprocess.check_output(["zstd", "-qd", "-c"], input=path.read_bytes()) == payload
    assert (tree / "hard.bin").read_bytes() == payload
    assert not (tree / "hard.bin.zst").exists()
    assert (tree / "userspace.txt").read_bytes() == payload
    assert (tree / "amd-ucode/raw.bin").read_bytes() == payload
    assert not (tree / "protected/raw.bin.zst").exists()
assert (root / "device/real.bin.zst").read_bytes() == (second / "device/real.bin.zst").read_bytes()
compression.compress(root)

collision = work / "collision"
collision.mkdir()
(collision / "file.bin").write_bytes(b"firmware")
(collision / "file.bin.zst").write_bytes(b"existing")
try:
    compression.compress(collision)
except ValueError:
    pass
else:
    raise AssertionError("collision did not raise ValueError")
assert (collision / "file.bin").read_bytes() == b"firmware"
PY
}

initrd_staging() {
    local tmp=${WORK} tool
    . "$INITOS_ROOT/scripts/build.sh" true
    cat > "$tmp/busybox" <<'EOF'
#!/bin/sh
printf '%s\n' sh cat env mount switch_root modprobe
EOF
    chmod +x "$tmp/busybox"
    INITOS_BIN="$tmp/busybox"
    INITOS_INITRD_BIN="$tmp/busybox"
    USE_BUSYBOX="$tmp/busybox"
    _stage_mesh_stack() { echo 'unexpected mesh staging' >&2; return 1; }
    _stage_bwrap() { echo 'unexpected Bubblewrap staging' >&2; return 1; }
    _stage_composefs_tools() { echo 'unexpected CAS staging' >&2; return 1; }
    _stage_nix_composefs() { echo 'unexpected nix-composefs staging' >&2; return 1; }
    nix() { echo 'unexpected nested build' >&2; return 1; }
    _stage_initrd "$tmp/root"
    for tool in initos; do
        [[ -x "$tmp/root/opt/initos/bin/$tool" ]]
    done
    cmp "$INITOS_BIN" "$tmp/root/opt/initos/bin/initos"
    [[ -x "$tmp/root/init" && ! -L "$tmp/root/init" ]]
    cmp "$INITOS_INITRD_BIN" "$tmp/root/init"
    [[ ! -e "$tmp/root/opt/initos/bin/initos-login" ]]
    [[ ! -e "$tmp/root/opt/initos/bin/initos-initrd" ]]
    [[ ! -e "$tmp/root/opt/initos/bin/initos-init" ]]
    [[ "$(find "$tmp/root/opt/initos/bin" -type f | wc -l)" = 1 ]]
    # Production initrd carries no BusyBox and no applet symlinks.
    [[ ! -e "$tmp/root/opt/busybox/bin/busybox" ]]
    [[ ! -e "$tmp/root/usr/bin/cat" ]]
    [[ ! -e "$tmp/root/opt/ssh-mesh" ]]
    [[ ! -e "$tmp/root/opt/dmesh" ]]
    # The dev initrd is identical plus BusyBox for the emergency shell.
    _stage_initrd_dev "$tmp/root-dev"
    [[ -x "$tmp/root-dev/opt/busybox/bin/busybox" ]]
    [[ "$(readlink "$tmp/root-dev/opt/busybox/bin/modprobe")" = busybox ]]
    [[ "$(readlink "$tmp/root-dev/usr/bin/cat")" = /opt/busybox/bin/cat ]]
    [[ "$(readlink "$tmp/root-dev/usr/bin/env")" = /opt/busybox/bin/env ]]
    cmp "$INITOS_INITRD_BIN" "$tmp/root-dev/init"
    if (INITOS_INITRD_BIN="$tmp/missing" _stage_initrd "$tmp/missing-root") > "$tmp/error" 2>&1; then
        echo "FAIL: missing fixed-entry ELF accepted" >&2
        exit 1
    fi
    grep -q "$tmp/missing" "$tmp/error"
    if (unset USE_BUSYBOX; _stage_initrd_dev "$tmp/missing-busybox") > "$tmp/error" 2>&1; then
        echo "FAIL: unspecified BusyBox accepted" >&2
        exit 1
    fi
    grep -q 'set USE_BUSYBOX' "$tmp/error"
}

sign_modules_cache() {
    local tmp=${WORK} digest
    source "$INITOS_ROOT/sidecar/bin/sign.sh" true
    mkdir -p "$tmp"/{tools,kernel/modules-test/kernel,keys,out}
    export SECRETS="$tmp/keys" SIGNING_KEYS_REQUIRED=1 COUNTERS="$tmp/counts"
    export PATH="$tmp/tools:$PATH"
    cat > "$tmp/kernel/sign-file" <<'SH'
#!/bin/bash
set -eu
echo sign >> "$COUNTERS"
printf signed >> "$4"
SH
    cat > "$tmp/tools/depmod" <<'SH'
#!/bin/bash
set -eu
printf 'kernel/example.ko:\n' > "$2/lib/modules/$3/modules.dep"
SH
    cat > "$tmp/tools/mkfs.erofs" <<'SH'
#!/bin/bash
set -eu
[ "${FAIL_PACK:-0}" = 0 ] || exit 1
tar --sort=name --mtime=@0 -C "$3" -cf "$2" .
SH
    chmod +x "$tmp/kernel/sign-file" "$tmp/tools/"*
    new_key() {
        openssl req -new -x509 -newkey rsa:2048 -nodes -days 1 \
            -subj /CN=modules-fixture/ -keyout "$SECRETS/db.key" -out "$SECRETS/db.crt" 2>/dev/null
    }
    new_key
    printf module > "$tmp/module"
    ln -s "$tmp/module" "$tmp/kernel/modules-test/kernel/example.ko"
    _print_module_signing_key_info() { :; }
    do_build() {
        _build_signed_modules_image "$tmp/kernel/modules-test" "$tmp/kernel" "$tmp/out" "$SECRETS"
    }
    do_build
    do_build
    [[ $(wc -l < "$COUNTERS") = 2 ]]
    printf changed > "$tmp/module"
    new_key
    do_build
    [[ $(wc -l < "$COUNTERS") = 3 ]]
    [[ $(find "$tmp/out" -name '*.db.sig' | wc -l) = 1 ]]
    digest=$(fsverity digest "$tmp/out/modules-test.erofs")
    printf '%s' "${digest%% *}" | sed 's/^sha256://' | xxd -r -p > "$tmp/digest"
    openssl x509 -in "$SECRETS/db.crt" -pubkey -noout > "$tmp/pub"
    openssl dgst -sha256 -verify "$tmp/pub" \
        -signature "$tmp/out/modules-test.erofs."*.db.sig "$tmp/digest"
    [[ ! -e "$tmp/out/sha256" ]]
    if FAIL_PACK=1 do_build; then echo 'FAIL: accepted packing failure' >&2; exit 1; fi
}

encrypt_decrypt() {
    local work=${WORK} initos_bin="" cand identity_file public_key secret_message decrypted
    for cand in \
        "${INITOS_BINARY:-}" \
        "$INITOS_ROOT/target/x86_64-unknown-linux-musl/release/initos" \
        "$INITOS_ROOT/target/x86_64-unknown-linux-musl/debug/initos" \
        "$INITOS_ROOT/target/nix/signer/bin/initos"; do
        if [[ -n "$cand" && -x "$cand" ]]; then
            initos_bin=$cand
            break
        fi
    done
    if [[ -z "$initos_bin" ]]; then
        initos_bin=$(command -v initos 2>/dev/null || true)
    fi
    [[ -n "$initos_bin" && -x "$initos_bin" ]] || {
        echo "Missing initos binary for encrypt_decrypt" >&2
        return 1
    }
    identity_file="$work/id.txt"
    age-keygen -o "$identity_file" >/dev/null 2>&1
    public_key=$(sed -n 's/^# public key: //p' "$identity_file" | head -n1)
    [[ -n "$public_key" ]]
    secret_message="This is a secret message that should be encrypted!"
    printf '%s\n' "$secret_message" | "$initos_bin" encrypt "$public_key" > "$work/test.age"
    age -d -i "$identity_file" < "$work/test.age" > "$work/decrypted.txt"
    decrypted=$(cat "$work/decrypted.txt")
    [[ "$decrypted" = "$secret_message" ]]
    age-keygen -y "$identity_file" > "$work/recipients.txt"
    printf '%s\n' "$secret_message" | age -r "$public_key" > "$work/cli.age"
    age -d -i "$identity_file" < "$work/cli.age" > "$work/cli_decrypted.txt"
    [[ "$(cat "$work/cli_decrypted.txt")" = "$secret_message" ]]
}

SUITE_ARGS=("$@")
run_suite_cases signing_and_images \
    cfs_image_tools nix_composefs_staging \
    firmware_cas firmware_compression initrd_staging sign_modules_cache encrypt_decrypt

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

cfsctl_compat() {
    local work=${WORK}
    CFSCTL_PKG=$(_resolve_pkg CFSCTL_PKG cfsctl cfsctl)
    COMPOSEFS_TOOLS_PKG=$(_resolve_pkg COMPOSEFS_TOOLS_PKG composefs-tools composefsTools)
    export CFSCTL_PKG COMPOSEFS_TOOLS_PKG
    export out="$work/build"
    source "$INITOS_ROOT/scripts/build.sh" true
    nix() { echo "unexpected nested nix" >&2; return 1; }
    _stage_composefs_tools "$work/bin"
    export INITOS_BIN=/bin/true INITOS_LOGIN_BIN=/bin/true USE_BUSYBOX=/bin/true
    _stage_mesh_stack() { :; }
    _stage_nix_composefs() { :; }
    export INITOS_NO_OCI_TOOLS=1
    _stage_sidecar "$work/root"
    build_bin
    local dest
    for dest in "$work/root/opt/initos/bin" "$out/artifacts/bin"; do
        cmp "$CFSCTL_PKG/bin/cfsctl" "$dest/cfsctl"
        [[ "$(readlink "$dest/mkcomposefs")" = cfsctl ]]
        env -i PATH=/nonexistent "$dest/mkcomposefs" --help > /dev/null
    done
    local c="$COMPOSEFS_TOOLS_PKG/bin" r="$work/bin/cfsctl"
    mkdir -p "$work/source/sub"
    printf 'inline\n' > "$work/source/small"
    head -c 8192 /dev/zero > "$work/source/sub/large"
    ln "$work/source/sub/large" "$work/source/hardlink"
    ln -s sub/large "$work/source/symlink"
    printf 'escaped path\n' > "$work/source/"$'space tab\tnewline\n'
    python3 - "$work/source/sub/large" <<'PY'
import os, sys
os.setxattr(sys.argv[1], "user.compat", b"composefs fixture")
PY
    local version store
    for version in 0 1; do
        "$c/mkcomposefs" --use-epoch --threads=1 --min-version="$version" \
            --digest-store="$work/c-objects" --print-digest \
            "$work/source" "$work/c.img" > "$work/c.digest"
        env -i PATH=/nonexistent "$work/bin/mkcomposefs" \
            --use-epoch --threads=1 --min-version="$version" \
            --digest-store="$work/r-objects" --print-digest \
            "$work/source" "$work/r.img" > "$work/r.digest"
        cmp "$work/c.img" "$work/r.img"
        cmp "$work/c.digest" "$work/r.digest"
        diff -r "$work/c-objects" "$work/r-objects"
        "$c/composefs-info" objects "$work/r.img" | sort -u > "$work/c.list"
        "$r" composefs-info objects "$work/c.img" | sort -u > "$work/r.list"
        cmp "$work/c.list" "$work/r.list"
        [[ -s "$work/c.list" ]]
        "$c/composefs-info" measure-file "$work/r.img" > "$work/c.measure"
        "$r" composefs-info measure-file "$work/c.img" > "$work/r.measure"
        cmp "$work/c.measure" "$work/r.measure"
        cmp "$work/c.digest" "$work/r.measure"
    done
    mkdir "$work/empty"
    for store in "$work/c-objects" "$work/empty"; do
        "$c/composefs-info" --basedir="$store" missing-objects "$work/r.img" \
            | sort -u > "$work/c.missing"
        "$r" composefs-info missing-objects --basedir="$store" "$work/c.img" \
            | sort -u > "$work/r.missing"
        cmp "$work/c.missing" "$work/r.missing"
    done
    [[ -s "$work/r.missing" ]]
    printf 'not an erofs image\n' > "$work/bad.img"
    if "$r" composefs-info objects "$work/bad.img" > /dev/null 2>&1; then
        echo "FAIL: invalid image accepted" >&2
        exit 1
    fi
}

composefs_staging() {
    local tmp=${WORK} tool
    . "$INITOS_ROOT/scripts/build.sh" true
    mkdir -p "$tmp/package/bin"
    for tool in composefs-info mkcomposefs mount.composefs cfsctl; do
        printf '#!/bin/sh\nexit 0\n' > "$tmp/package/bin/$tool"
        chmod +x "$tmp/package/bin/$tool"
    done
    nix() { echo "unexpected nested nix" >&2; return 1; }
    export COMPOSEFS_TOOLS_PKG="$tmp/package" CFSCTL_PKG="$tmp/package"
    readelf() { printf '%s\n' 'There is no dynamic section in this file.'; }
    _stage_composefs_tools "$tmp/staged"
    for tool in composefs-info mount.composefs cfsctl; do
        cmp "$tmp/package/bin/$tool" "$tmp/staged/$tool"
    done
    [[ "$(readlink "$tmp/staged/mkcomposefs")" = cfsctl ]]
    rm "$tmp/package/bin/composefs-info"
    if (_stage_composefs_tools "$tmp/missing") > "$tmp/error" 2>&1; then
        echo "FAIL: missing composefs-info accepted" >&2
        exit 1
    fi
    grep -q 'missing required tool composefs-info' "$tmp/error"
    cp "$tmp/package/bin/mkcomposefs" "$tmp/package/bin/composefs-info"
    readelf() { printf '%s\n' 'INTERP'; }
    if (_stage_composefs_tools "$tmp/dynamic") > "$tmp/error" 2>&1; then
        echo "FAIL: dynamic tool accepted" >&2
        exit 1
    fi
    grep -q 'must be static' "$tmp/error"
    readelf() { printf '%s\n' '0x0000000000000001 (NEEDED) Shared library: [libc.so]'; }
    if (_stage_composefs_tools "$tmp/shared") > "$tmp/error" 2>&1; then
        echo "FAIL: shared library dependency accepted" >&2
        exit 1
    fi
    grep -q 'must be static' "$tmp/error"
    readelf() { return 1; }
    if (_stage_composefs_tools "$tmp/invalid") > "$tmp/error" 2>&1; then
        echo "FAIL: unreadable ELF accepted" >&2
        exit 1
    fi
    if (unset COMPOSEFS_TOOLS_PKG; _stage_composefs_tools "$tmp/unset") > "$tmp/error" 2>&1; then
        echo "FAIL: unspecified package accepted" >&2
        exit 1
    fi
    mkdir -p "$tmp/objects"
    touch "$tmp/anchor.composefs"
    (
        . "$INITOS_ROOT/sidecar/bin/setup-initos-host" true
        _composefs_info() { return 1; }
        if cas_missing "$tmp/objects" "$tmp/anchor.composefs"; then
            echo "FAIL: completeness check accepted missing composefs-info" >&2
            exit 1
        fi
    ) > "$tmp/error" 2>&1
    grep -q 'cas_missing: composefs-info required' "$tmp/error"
}

nix_composefs_staging() {
    local work=${WORK} entry
    NIX_COMPOSEFS_PKG=$(_resolve_pkg NIX_COMPOSEFS_PKG nix-composefs nixComposefs)
    export NIX_COMPOSEFS_PKG
    export out="$work/build"
    source "$INITOS_ROOT/scripts/build.sh" true
    export INITOS_BIN=/bin/true INITOS_LOGIN_BIN=/bin/true USE_BUSYBOX=/bin/true
    _stage_composefs_tools() { :; }
    _stage_mesh_stack() { :; }
    nix() { return 1; }
    export INITOS_NO_OCI_TOOLS=1
    _stage_sidecar "$work/root"
    [[ -x "$work/root/opt/initos/bin/initos-installer" ]]
    [[ ! -e "$work/root/opt/initos/bin/initos-usb-install" ]]
    cmp "$INITOS_LOGIN_BIN" "$work/root/opt/initos/bin/initos-login"
    cmp "$NIX_COMPOSEFS_PKG/bin/nix-composefs" "$work/root/opt/initos/bin/nix-composefs"
    "$work/root/opt/initos/bin/nix-composefs" --help >/dev/null
    cmp "$NIX_COMPOSEFS_PKG/bin/composefs-sync" "$work/root/opt/initos/bin/composefs-sync"
    "$work/root/opt/initos/bin/composefs-sync" --help >/dev/null
    build_bin
    cmp "$INITOS_LOGIN_BIN" "$out/artifacts/bin/initos-login"
    cmp "$NIX_COMPOSEFS_PKG/bin/nix-composefs" "$out/artifacts/bin/nix-composefs"
    cmp "$NIX_COMPOSEFS_PKG/bin/composefs-sync" "$out/artifacts/bin/composefs-sync"
    mkdir -p "$work/dynamic/bin"
    cp /bin/sh "$work/dynamic/bin/nix-composefs"
    if NIX_COMPOSEFS_PKG="$work/dynamic" _stage_nix_composefs "$work/rejected"; then
        echo "ERROR: accepted a dynamically linked binary" >&2
        exit 1
    fi
    [[ ! -e "$work/rejected/nix-composefs" ]]
    entry=g1w7hy3qg1w7hy3qg1w7hy3qg1w7hy3q-demo
    mkdir -p "$work/store/$entry/bin"
    head -c 4096 /dev/zero > "$work/store/$entry/bin/app"
    printf '/nix/store/%s\n' "$entry" > "$work/paths"
    env -i PATH=/nonexistent "$work/root/opt/initos/bin/nix-composefs" \
        --store "$work/store" --cas "$work/cas" --paths "$work/paths" \
        --image staging-test --threads 1
    [[ -L "$work/cas/images/refs/staging-test" ]]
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
    mkcomposefs --use-epoch --threads=1 "$work/tree" "$work/firmware-light.composefs"
    mkcomposefs --use-epoch --threads=1 "$work/tree" "$work/repeated.composefs"
    cmp "$work/firmware-light.composefs" "$work/repeated.composefs"
    digest=$(fsverity digest "$work/tree/device/real.bin.zst" | awk '{print $1}' | sed 's/^sha256://')
    mkdir -p "$work/objects/${digest:0:2}"
    ln -s "$work/tree/device/real.bin.zst" "$work/objects/${digest:0:2}/${digest:2}"
    composefs-info dump "$work/firmware-light.composefs" > "$work/metadata.txt"
    grep -q "$digest" "$work/metadata.txt"
    grep -q 'alias.bin.zst' "$work/metadata.txt"
    grep -q 'device/real.bin.zst' "$work/metadata.txt"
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
    cfsctl_compat composefs_staging nix_composefs_staging \
    firmware_cas firmware_compression initrd_staging sign_modules_cache encrypt_decrypt

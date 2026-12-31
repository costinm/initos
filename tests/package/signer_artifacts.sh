#!/usr/bin/env bash
# Package tests verifying built initos-signer EROFS/initrd/bwrap/host-tools/mesh outputs.
set -euo pipefail
source "$(cd "$(dirname "$0")/.." && pwd)/lib/harness.sh"

_resolve_signer() {
    local cand
    for cand in "${SIGNER:-}" "$INITOS_ROOT/target/nix/signer" "$INITOS_ROOT/result-signer"; do
        if [[ -n "$cand" && -d "$cand" ]]; then
            realpath "$cand"
            return 0
        fi
    done
    echo "Missing SIGNER; build with: nix build path:.#initos-signer -o target/nix/signer" >&2
    return 1
}

binary_package() {
    local work=${WORK} signer root=${INITOS_ROOT} login
    signer=$(_resolve_signer)
    mkdir -p "$work/initrd"
    (cd "$work/initrd"; gzip -dc "$signer/img/initrd.img" | cpio --quiet -id --no-absolute-filenames)
    [[ -f "$work/initrd/init" && ! -L "$work/initrd/init" ]]
    readelf -h "$work/initrd/init" >/dev/null
    if readelf -l "$work/initrd/init" | grep -q INTERP; then
        echo "FAIL: /init must be static" >&2; exit 1
    fi
    [[ ! -e "$work/initrd/opt/initos/bin/initos-initrd" ]]
    [[ ! -e "$work/initrd/opt/initos/bin/initos-init" ]]
    [[ -x "$work/initrd/opt/initos/bin/initos" ]]
    [[ ! -e "$work/initrd/opt/initos/bin/initos-login" ]]
    # Production initrd carries no BusyBox; the dev image does.
    [[ ! -e "$work/initrd/opt/busybox/bin/busybox" ]]
    mkdir -p "$work/initrd-dev"
    (cd "$work/initrd-dev"; gzip -dc "$signer/img/initrd-dev.img" | cpio --quiet -id --no-absolute-filenames)
    [[ -x "$work/initrd-dev/opt/busybox/bin/busybox" ]]
    [[ -f "$work/initrd-dev/init" ]]
    if cmp -s "$work/initrd/init" "$work/initrd/opt/initos/bin/initos"; then
        echo "FAIL: /init is still the full CLI" >&2; exit 1
    fi
    fsck.erofs --extract="$work/sidecar" "$signer/img/initos.erofs"
    [[ "$(readlink "$work/sidecar/opt/busybox/bin/sh")" = busybox ]]
    "$work/sidecar/opt/busybox/bin/sh" -c true
    local tool headers
    [[ -z "$(find "$work/sidecar/opt/initos/bin" -maxdepth 1 -type l -print)" ]]
    for tool in busybox sh umoci regctl fsverity crane jq cfs nix-cfs cfs-oci; do
        [[ ! -e "$work/sidecar/opt/initos/bin/$tool" ]]
    done
    for tool in bash bwrap; do
        [[ -x "$work/sidecar/opt/initos/bin/$tool" ]]
        headers=$(readelf -lW -dW "$work/sidecar/opt/initos/bin/$tool")
        ! grep -Eq 'INTERP|[(]NEEDED[)]' <<< "$headers"
        [[ "$(readlink "$work/sidecar/usr/bin/$tool")" = "/opt/initos/bin/$tool" ]]
    done
    for tool in cfs nix-cfs cfs-oci mesh-init ssh-mesh mesh; do
        [[ -x "$work/sidecar/opt/ssh-mesh/bin/$tool" ]]
        headers=$(readelf -lW -dW "$work/sidecar/opt/ssh-mesh/bin/$tool")
        ! grep -Eq 'INTERP|[(]NEEDED[)]' <<< "$headers"
    done
    login="$work/sidecar/opt/initos/bin/initos-login"
    [[ -x "$login" ]]
    [[ -x "$work/sidecar/opt/initos/bin/setup-initos-host" ]]
    [[ -x "$work/sidecar/opt/initos/bin/initos-boot-hook" ]]
    [[ ! -e "$work/sidecar/opt/initos/bin/initos-systemd-oneshot" ]]
    readelf -h "$login" >/dev/null
    cmp "$signer/bin/initos-login" "$login"
    [[ ! -e "$work/sidecar/opt/initos/share/mesh-init/defaults/initos-console.toml" ]]
    [[ ! -e "$work/sidecar/opt/initos/share/mesh-init/defaults/init-console.toml" ]]
    if "$login" boot >"$work/output" 2>&1; then
        echo "FAIL: login accepted boot dispatch" >&2; exit 1
    fi
    grep -q 'console-login: unknown argument: boot' "$work/output"
    stat -c '%n %s bytes' "$signer/img/initrd.img" "$work/initrd/init" "$login"
}

signing_boundary() {
    local work=${WORK} signer efi tools_dir tool n successes
    signer=$(_resolve_signer)
    efi=${INITOS_TEST_EFI:-"$signer/img/initos.EFI"}
    tools_dir=${INITOS_TEST_TOOLS:-"$signer/bin"}
    [[ -f "$efi" ]] || { echo "Missing EFI binary: $efi" >&2; return 1; }
    mkdir -p "$work"/{bin,sign-tools,keys,input/img,kernel,firmware,objects}
    for tool in "$tools_dir/"*; do
        [[ -e "$tool" ]] || continue
        ln -sf "$tool" "$work/bin/${tool##*/}"
    done
    cp --remove-destination "$INITOS_ROOT/sidecar/bin/"{sign.sh,initos-oci} "$work/bin/"
    printf '%0200d\n' 7 > "$work/firmware/fixture"
    PATH="$work/bin:$PATH" cfs mkimage --digest-store="$work/objects" "$work/firmware" "$work/kernel/firmware-light.composefs"
    mv "$work/objects" "$work/immutable-objects"
    mkdir "$work/objects"
    local f object
    for f in "$work/immutable-objects/"*/*; do
        object=${f#"$work/immutable-objects/"}
        mkdir -p "$work/objects/${object%/*}"
        ln -s "$f" "$work/objects/$object"
    done
    mkdir "$work/objects/00"
    ln -s /not-a-payload "$work/objects/00/$(printf '%062d' 0)"
    printf erofs > "$work/input/img/initos.erofs"
    printf initrd > "$work/input/img/initrd.img"
    cp "$efi" "$work/input/img/initos.EFI"
    printf kernel > "$work/kernel/bzImage"
    printf modules > "$work/kernel/modules-fixture.erofs"
    openssl req -new -x509 -newkey rsa:2048 -nodes -days 1 \
        -subj /CN=signing-boundary-fixture/ \
        -keyout "$work/keys/db.key" -out "$work/keys/db.crt" 2>/dev/null
    for tool in fsverity sbsign mformat mcopy; do
        local resolved
        resolved=$(PATH="$work/bin:$PATH" command -v "$tool")
        ln -s "$resolved" "$work/sign-tools/$tool"
    done
    (
        export PATH="$work/sign-tools:/usr/bin:/bin"
        ! command -v cfs
        SECRETS="$work/keys" SIGNING_KEYS_REQUIRED=0 \
            bash "$work/bin/sign.sh" sign-boot "$work/signed" "$work/kernel" "$work/input"
    )
    [[ ! -e "$work/signed/img/composefs" && ! -e "$work/signed/img/slot.composefs" ]]
    [[ ! -e "$work/keys/root.key" ]]
    SECRETS="$work/keys" PATH="$work/bin:$PATH" bash "$work/bin/initos-oci" pack \
        "$work/signed" "$work/objects" "$work/release"
    local name
    while IFS=$'\t' read -r object name; do
        [[ "$work/release/img/$name" -ef "$work/release/img/composefs/objects/$object" ]]
        [[ ! "$work/release/img/$name" -ef "$work/signed/img/$name" ]]
    done < "$work/release/img/slot.links"
    PATH="$work/bin:$PATH" cfs objects \
        "$work/release/img/slot.composefs" > "$work/slot.objects"
    while read -r object; do [[ -f "$work/release/img/composefs/objects/$object" ]]; done < "$work/slot.objects"
    PATH="$work/bin:$PATH" cfs objects "$work/kernel/firmware-light.composefs" > "$work/expected"
    cut -f1 "$work/release/img/slot.links" >> "$work/expected"
    sort -u "$work/expected" -o "$work/expected"
    find "$work/release/img/composefs/objects" -type f |
        sed "s#^$work/release/img/composefs/objects/##" | sort > "$work/actual"
    diff "$work/expected" "$work/actual"
    openssl x509 -in "$work/keys/db.crt" -pubkey -noout > "$work/pub"
    local digest
    for name in boot-initos-signed.vfat firmware-light.composefs slot.composefs; do
        digest=$(PATH="$work/bin:$PATH" fsverity digest "$work/release/img/$name")
        printf '%s' "${digest%% *}" | sed 's/^sha256://' | xxd -r -p > "$work/digest"
        openssl dgst -sha256 -verify "$work/pub" \
            -signature "$work/release/img/$name."*.db.sig "$work/digest"
    done
    local -a pids=()
    for n in 1 2; do
        SECRETS="$work/keys" PATH="$work/bin:$PATH" bash "$work/bin/initos-oci" pack \
            "$work/signed" "$work/objects" "$work/concurrent" > "$work/packer-$n.log" 2>&1 &
        pids[$n]=$!
    done
    successes=0
    for n in 1 2; do
        if wait "${pids[$n]}"; then successes=$((successes + 1)); fi
    done
    [[ "$successes" = 1 && -f "$work/concurrent/img/slot.links" ]]
    ! compgen -G "$work/concurrent.pack.????????" >/dev/null
    local before
    before=$(PATH="$work/bin:$PATH" fsverity digest "$work/release/img/initos.erofs")
    printf changed > "$work/signed/img/initos.erofs"
    [[ "$(PATH="$work/bin:$PATH" fsverity digest "$work/release/img/initos.erofs")" = "$before" ]]
}

update_package() {
    local work=${WORK} signer host_tools f unit base
    signer=$(_resolve_signer)
    host_tools=${HOST_TOOLS:-$(nix build "path:${INITOS_ROOT}#initos-host-tools" --no-link --print-out-paths)}
    fsck.erofs --extract="$work/root" "$signer/img/initos.erofs"
    for f in ssh-mesh.toml jobs/acme.toml; do
        test -f "$work/root/opt/ssh-mesh/share/mesh-init/defaults/$f"
    done
    # Sidecar packages mesh-init.service under /opt/initos/lib/systemd/system without
    # embedding /etc/systemd/system links in the shared image.
    [[ ! -e "$work/root/etc/systemd" ]]
    cmp "$INITOS_ROOT/sidecar/lib/systemd/system/mesh-init.service" \
        "$work/root/opt/initos/lib/systemd/system/mesh-init.service"
    for unit in initos-console.service initos-oneshot.service; do
        test ! -e "$work/root/opt/initos/lib/systemd/system/$unit"
    done
    cmp "$INITOS_ROOT/sidecar/share/mesh-init/defaults/ssh-mesh.toml" \
        "$work/root/opt/initos/share/mesh-init/defaults/ssh-mesh.toml"
    grep -q '^Type = "exec"$' "$work/root/opt/initos/share/mesh-init/defaults/ssh-mesh.toml"
    grep -q '^Restart = "always"$' "$work/root/opt/initos/share/mesh-init/defaults/ssh-mesh.toml"
    for base in "$INITOS_ROOT/sidecar" "$work/root/opt/initos" "$signer" "$host_tools"; do
        test ! -e "$base/share/initos/update" ||
            test -z "$(find "$base/share/initos/update" -type f -print)"
    done
    cmp "$INITOS_ROOT/sidecar/bin/setup-initos-host" "$work/root/opt/initos/bin/setup-initos-host"
    diff <(tail -n +2 "$INITOS_ROOT/sidecar/bin/setup-initos-host") \
         <(tail -n +2 "$host_tools/bin/setup-initos-host")
    ! grep -R '/nix/store' "$work/root/opt/initos/lib/systemd/system"
}

workload_tools() {
    local tmp=${WORK} bwrap_bin image
    if [[ -n "${BWRAP_PKG:-}" && -x "$BWRAP_PKG/bin/bwrap" ]]; then
        bwrap_bin="$BWRAP_PKG/bin/bwrap"
    elif [[ -n "${BWRAP_BIN:-}" && -x "$BWRAP_BIN" ]]; then
        bwrap_bin="$BWRAP_BIN"
    elif [[ -n "${INITOS_INPUTS:-}" && -x "$INITOS_INPUTS/bwrap" ]]; then
        bwrap_bin="$INITOS_INPUTS/bwrap"
    else
        local bwrap_pkg
        bwrap_pkg=$(nix build "path:${INITOS_ROOT}#initos-bwrap" --no-link --print-out-paths)
        bwrap_bin="$bwrap_pkg/bin/bwrap"
    fi
    bwrap_bin=$(realpath "$bwrap_bin")
    . "$INITOS_ROOT/scripts/build.sh" true
    image="$tmp/root"
    mkdir -p "$image"/{opt/initos/bin,usr/bin}
    BWRAP_BIN="$bwrap_bin" _stage_bwrap "$image"
    cmp "$bwrap_bin" "$image/opt/initos/bin/bwrap"
    [[ ! -L "$image/opt/initos/bin/bwrap" ]]
    [[ "$(readlink "$image/usr/bin/bwrap")" = /opt/initos/bin/bwrap ]]
    "$image/opt/initos/bin/bwrap" --version
    BWRAP_BIN= _stage_bwrap "$image"
    [[ -z "$(find "$image" ! -type d -print)" ]]
    if BWRAP_BIN="$(command -v bash)" _stage_bwrap "$image" 2>"$tmp/error"; then
        echo "dynamic executable was allowed into the image" >&2
        exit 1
    fi
    grep -q 'bwrap must be static' "$tmp/error"
    [[ ! -e "$image/opt/initos/bin/bwrap" ]]
}

mesh_slot_default() {
    local source_dir expected
    source_dir=${SSH_MESH_SRC:-$(nix eval --impure --raw --expr \
        "(builtins.getFlake \"path:${INITOS_ROOT}\").inputs.ssh-mesh.outPath")}
    source_dir=$(realpath "$source_dir")
    expected=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["nodes"]["ssh-mesh"]["locked"]["narHash"])' "$INITOS_ROOT/flake.lock")
    test "$(nix --extra-experimental-features nix-command hash path "$source_dir")" = "$expected"
    python3 - "$source_dir" "$INITOS_ROOT" <<'PY'
from pathlib import Path
import sys
import tomllib

source, root = map(Path, sys.argv[1:])
before = tomllib.loads((source / "crates/mesh-init/defaults/ssh-mesh.toml").read_text())
after = tomllib.loads((root / "sidecar/share/mesh-init/defaults/ssh-mesh.toml").read_text())
assert "Type" not in before["Service"], "review default when updating mesh input"
expected = before | {
    "Service": before["Service"] | {
        "Type": "exec", "Restart": "always", "RestartSec": "2s",
        "ExecStart": "ssh-mesh",
    },
    "Environment": before["Environment"] | {
        "PATH": "/mnt/initos/opt/ssh-mesh/bin:/opt/ssh-mesh/bin:/mnt/initos/opt/busybox/bin:/opt/busybox/bin",
    },
}
assert after == expected, "identity, auth environment, resources and sockets must remain unchanged"
assert before["Service"]["ExecStart"] == "/opt/ssh-mesh/bin/ssh-mesh"
assert after["Service"]["User"] == after["Service"]["Group"] == "150"
assert after["Environment"]["SSH_BASEDIR"] == "/home/ssh-mesh/.ssh"
ports = {s["Address"] for s in after["Socket"]["Listen"]}
assert "0.0.0.0:15022" in ports and "0.0.0.0:22" not in ports
PY
}

SUITE_ARGS=("$@")
run_suite_cases signer_artifacts \
    binary_package signing_boundary update_package workload_tools mesh_slot_default

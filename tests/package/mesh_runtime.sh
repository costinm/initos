#!/usr/bin/env bash
# Package tests in disposable unshare/bwrap namespaces (no QEMU, no host changes).
set -euo pipefail
source "$(cd "$(dirname "$0")/.." && pwd)/lib/harness.sh"
source "$INITOS_ROOT/tests/lib/busybox.sh"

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

layered_package() {
    local work=${WORK} signer image defaults mode
    signer=$(_resolve_signer)
    fsck.erofs --extract="$work/root" "$signer/img/initos.erofs" >/dev/null
    image="$work/root"
    defaults="$image/opt/initos/share/mesh-init/defaults"
    python3 - "$defaults" <<'PY'
from pathlib import Path
import sys, tomllib
p = Path(sys.argv[1])
assert sorted(f.name for f in p.glob("*.toml")) == [
    "init-console.toml", "init-host-hook.toml", "lmesh.toml", "ssh-mesh.toml",
]
for f in p.glob("*.toml"):
    tomllib.loads(f.read_text())
assert not (p / "initos-console.toml").exists()
PY
    [[ "$(readlink "$image/opt/busybox/bin/sh")" = busybox ]]
    mkdir -p "$image/home" "$image/run" "$image/proc" "$image/dev"
    run_mesh() {
        local m=$1
        python3 - "$image" "$work" "$m" <<'PY'
import os
import subprocess
import sys
import threading

image, work, mode = sys.argv[1:4]
master, slave = os.openpty()
slave_name = os.ttyname(slave)
captured = bytearray()

def drain():
    while True:
        try:
            chunk = os.read(master, 65536)
        except OSError:
            break
        if not chunk:
            break
        captured.extend(chunk)

reader = threading.Thread(target=drain, daemon=True)
reader.start()

inner = r'''
image=$1
busybox=$image/opt/busybox/bin/busybox
work=$2
mode=$3
slave_name=$4
mount --make-rprivate /
mkdir -p "$image/proc/sys/kernel"
touch "$image/proc/sys/kernel/osrelease"
mount --bind /proc/sys/kernel/osrelease "$image/proc/sys/kernel/osrelease"
mount -o remount,bind,ro "$image/proc/sys/kernel/osrelease"
mount -t tmpfs tmpfs "$image/run"
mount -t tmpfs tmpfs "$image/dev"
touch "$image/dev/null"
mount --bind /dev/null "$image/dev/null"
touch "$image/dev/console"
mount --bind "$slave_name" "$image/dev/console"
prefix=
if [[ "$mode" = nested* ]]; then
    mkdir -p "$work/distro/mnt/initos" "$work/distro/home" "$work/distro/dev" "$work/distro/run" "$work/distro/proc"
    mount --bind "$image" "$work/distro/mnt/initos"
    mount --bind "$image/home" "$work/distro/home"
    mount --rbind "$image/dev" "$work/distro/dev"
    mount --bind "$image/run" "$work/distro/run"
    mount --rbind "$image/proc" "$work/distro/proc"
    image="$work/distro"
    prefix=/mnt/initos
fi
"$busybox" chroot "$image" "$prefix/opt/busybox/bin/env" \
    HOME=/home/system \
    PATH="$prefix/opt/ssh-mesh/bin:$prefix/opt/initos/bin:$prefix/opt/dmesh/bin:$prefix/opt/busybox/bin" \
    MESH_SCHEMA_DIR="$prefix/opt/dmesh/etc/schemas" \
    MESH_INIT_DIR=/home/system/etc/mesh-init \
    MESH_INIT_FALLBACK_DIR="$prefix/opt/initos/share/mesh-init/defaults" \
    MESH_INIT_SEED=0 MESH_LOG_DIR=/home/test-logs RUST_LOG=info \
    "$prefix/opt/ssh-mesh/bin/mesh-init" "$prefix/opt/busybox/bin/sleep" 2
'''
proc = subprocess.run(
    ["timeout", "30", "unshare", "-Urnmpf", "bash", "-eu", "-c",
     inner, "bash", image, work, mode, slave_name],
    stdin=subprocess.DEVNULL,
    capture_output=True,
    text=True,
    check=False,
)
os.close(slave)
os.close(master)
reader.join(timeout=2)
with open(f"{work}/{mode}.console", "wb") as fh:
    fh.write(bytes(captured))
with open(f"{work}/{mode}.output", "w") as fh:
    fh.write(proc.stdout)
    fh.write(proc.stderr)
if proc.returncode != 0:
    sys.stderr.write(proc.stdout + proc.stderr)
    sys.exit(proc.returncode)
PY
    }
    assert_console_selected() {
        grep -q '/z/initos/c.age not found: STATE setup incomplete' "$work/$1.console"
    }
    run_mesh empty
    test ! -e "$image/home/system/etc/mesh-init"
    assert_console_selected empty
    rm -rf "$image/home/test-logs"
    run_mesh nested
    test ! -e "$image/home/system/etc/mesh-init"
    assert_console_selected nested
    mkdir -p "$image/home/system/etc/mesh-init"
    cat > "$image/home/system/etc/mesh-init/init-console.toml" <<'TOML'
[Service]
Type = "oneshot"
ExecStart = "touch /home/console-override-ran"

[Environment]
PATH = "/mnt/initos/opt/initos/bin:/opt/initos/bin"
TOML
    cp "$image/home/system/etc/mesh-init/init-console.toml" "$work/operator-before"
    run_mesh override
    test -f "$image/home/console-override-ran"
    test ! -s "$work/override.console"
    rm "$image/home/console-override-ran"
    run_mesh nested-override
    test -f "$image/home/console-override-ran"
    test ! -s "$work/nested-override.console"
    cmp "$work/operator-before" "$image/home/system/etc/mesh-init/init-console.toml"
    test "$(find "$image/home/system/etc/mesh-init" -name '*.toml' | wc -l)" = 1
}

init_install_copy() {
    local work=${WORK} bb before after iteration rc
    bb=$(initos_busybox)
    mkdir -p "$work"/{bin,etc,nix/store/generated/network,z/c/etc/network}
    cp "$bb" "$work/bin/busybox"
    printf 'generated\n' > "$work/nix/store/generated/hostname"
    printf 'generated-shadow\n' > "$work/nix/store/generated/shadow"
    printf 'generated-network\n' > "$work/nix/store/generated/network/interfaces"
    printf 'keep\n' > "$work/etc/issue"
    ln -s /nix/store/generated/hostname "$work/etc/hostname"
    ln -s /nix/store/generated/shadow "$work/etc/shadow"
    ln -s /nix/store/generated/network "$work/etc/network"
    printf 'local\n' > "$work/z/c/etc/hostname"
    printf 'fixture-secret\n' > "$work/z/c/etc/shadow"
    chmod 640 "$work/z/c/etc/shadow"
    printf 'local-network\n' > "$work/z/c/etc/network/interfaces"
    run_bwrap() {
        bwrap --unshare-all --die-with-parent --bind "$work" / -- \
            /bin/busybox cp -a "$@"
    }
    before=$(cd "$work/nix/store/generated"; sha256sum hostname shadow network/interfaces)
    for iteration in 1 2; do
        run_bwrap /z/c/etc/shadow /etc/shadow
        rc=0
        run_bwrap /z/c/etc/. /etc/ || rc=$?
        [ ! -L "$work/etc/shadow" ]
        [ "$(stat -c %a "$work/etc/shadow")" = 640 ]
        [ "$(cat "$work/etc/shadow")" = fixture-secret ]
        [ ! -L "$work/etc/hostname" ]
        [ "$(cat "$work/etc/hostname")" = local ]
        [ "$(cat "$work/etc/issue")" = keep ]
        if [ -L "$work/etc/network" ]; then
            [ "$rc" != 0 ]
        else
            [ "$rc" = 0 ]
            [ "$(cat "$work/etc/network/interfaces")" = local-network ]
        fi
    done
    after=$(cd "$work/nix/store/generated"; sha256sum hostname shadow network/interfaces)
    [ "$before" = "$after" ]
}

SUITE_ARGS=("$@")
run_suite_cases mesh_runtime layered_package init_install_copy

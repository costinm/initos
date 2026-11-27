#!/usr/bin/env bash
# Package tests evaluating real NixOS modules and Nix profile installation (no QEMU).
set -euo pipefail
source "$(cd "$(dirname "$0")/.." && pwd)/lib/harness.sh"

account_ids() {
    local work=${WORK}
    nix eval --impure --json --file "$INITOS_ROOT/tests/package/nix/account_ids.nix" > "$work/ids.json"
    python3 - "$work/ids.json" <<'PY'
import json
from pathlib import Path
import sys

data = json.loads(Path(sys.argv[1]).read_text())
assert set(data.keys()) == {"system", "ui", "build", "net", "llama"}, data
assert data["system"] == [1000, 1000]
assert data["ui"] == [1001, 1001]
PY
}

mesh_unit() {
    local work=${WORK}
    nix eval --impure --json --file "$INITOS_ROOT/tests/package/nix/nixos_base.nix" > "$work/nixos_base.json"
    python3 - "$work/nixos_base.json" "$INITOS_ROOT" <<'PY'
import json
from pathlib import Path
import subprocess
import sys
import tempfile

config = json.loads(Path(sys.argv[1]).read_text())
repo = Path(sys.argv[2])
mesh = config["mesh"]
assert mesh["wantedBy"] == ["sysinit.target"]
assert mesh["overrideStrategy"] == "asDropin"
assert "AssertPathExists=\n" in mesh["text"]
assert "MESH_INIT_DIR=/mnt/initos/opt/initos/share/mesh-init/defaults" in mesh["text"]
assert "DefaultLimitNOFILE" not in config["login"]
assert config["manager"]["DefaultLimitNOFILE"] == "524288:1048576"
assert config["hostname"] == ""
assert config["sshMeshUid"] == config["sshMeshGid"] == 150
assert not config["seatd"] and not config["labwc"] and not config["portal"]
assert "swaylock" not in config["pam"]
assert config["graphics"]
assert not {
    "dmesh", "lmesh", "mesh-tun", "wpa-supplicant-nan",
    "nix-composefs", "nixComposefs", "cfsctl", "composefs",
} & set(config["packages"])
assert "wpa_supplicant" in config["packages"]
assert not config["wireless"]
assert 'export PATH="$PATH:/opt/initos/bin:/opt/ssh-mesh/bin:/opt/dmesh/bin"' in config["shellInit"]
for name in ("initos", "ssh-mesh", "dmesh"):
    assert f"L /opt/{name} - - - - /mnt/initos/opt/{name}" in config["tmpfiles"]
source = repo / "sidecar/lib/systemd/system/mesh-init.service"
unit_text = source.read_text()
assert "MESH_SCHEMA_DIR=/mnt/initos/opt/dmesh/etc/schemas" in unit_text

tmp_root = repo / "target/tmp"
tmp_root.mkdir(parents=True, exist_ok=True)
with tempfile.TemporaryDirectory(prefix="initos-mesh-", dir=tmp_root) as directory:
    root = Path(directory)
    unit = root / "mesh-init.service"
    dropin = root / "mesh-init.service.d/overrides.conf"
    dropin.parent.mkdir()
    for destination, text in ((unit, unit_text), (dropin, mesh["text"])):
        lines = [
            line.replace("/mnt/initos/opt/ssh-mesh/bin/mesh-init", "/bin/true")
            .replace("/opt/ssh-mesh/bin/mesh-init", "/bin/true")
            for line in text.splitlines()
            if not line.startswith(("After=", "Before="))
        ]
        destination.write_text("\n".join(lines) + "\n")
    subprocess.run(["systemd-analyze", "verify", str(unit)], check=True)
PY
}

install_root() {
    local work=${WORK} system priv=""
    system=${NIXOS_SYSTEM_PATH:-}
    if [[ -z "$system" ]]; then
        if [[ -d "$INITOS_ROOT/target/nix/signer" ]]; then
            system=$(readlink -f "$INITOS_ROOT/target/nix/signer")
        else
            system=$(nix build "path:${INITOS_ROOT}#initos-host-tools" --no-link --print-out-paths)
        fi
    fi
    if [[ -n "${TEST_NIX_REMOTE:-}" ]]; then
        export NIX_REMOTE="$TEST_NIX_REMOTE"
    elif [[ -S /nix/var/nix/daemon-socket/socket ]]; then
        export NIX_REMOTE=daemon
    else
        export NIX_REMOTE=local
    fi
    export NIX_CONFIG="${NIX_CONFIG:-}
store = $NIX_REMOTE"

    if [[ "${INSTALL_ROOT_PRIVILEGED:-0}" = 1 ]]; then
        unshare --mount --propagation private bash -c '
            set -euo pipefail
            source "$1/sidecar/bin/setup-nixos"
            install_root_private "$2/root" "$3" "$2/profile"
            test "$(readlink -e "$2/profile")" = "$3"
            test "$(cat "$2/root/etc/initos/nixos-profile")" = "$2/profile"
            test -x "$2/root/sbin/init"
            test "$(readlink "$2/root/var/run")" = /run
        ' bash "$INITOS_ROOT" "$work" "$system"
    else
        source "$INITOS_ROOT/sidecar/bin/setup-nixos"
        mount() { printf 'mount %s\n' "$*" >> "$work/trace"; }
        mknod() { touch "$3"; }
        chroot() {
            test "$1" = "$work/root"
            test "$2" = "$system/activate"
            test "$(readlink -e "$work/profile")" = "$system"
            test "$(cat "$work/root/etc/initos/nixos-profile")" = "$work/profile"
            printf 'activate\n' >> "$work/trace"
        }
        install_root_private "$work/root" "$system" "$work/profile"
        test "$(readlink "$work/root/var/run")" = /run
        test "$(readlink "$work/root/bin/sh")" = "$system/sw/bin/sh"
        test -f "$work/root/etc/NIXOS"
        cmp "$INITOS_ROOT/sidecar/bin/initos-init-nixos" "$work/root/sbin/init"
        test "$(readlink -e "$work/profile-1-link")" = "$system"
        test "$(grep -c '^activate$' "$work/trace")" = 1
        test -f "$work/root/proc/sys/kernel/modprobe"
        if (install_root_private "$work/root" "$system" "$work/profile"); then
            echo "ERROR: accepted existing root" >&2
            exit 1
        fi
    fi
}

SUITE_ARGS=("$@")
run_suite_cases nixos_eval account_ids mesh_unit install_root

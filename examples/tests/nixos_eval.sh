#!/usr/bin/env bash
# Package tests evaluating optional NixOS example modules and setup-nixos install-root (no QEMU).
set -euo pipefail
source "$(cd "$(dirname "$0")" && pwd)/lib/harness.sh"

account_ids() {
    local work=${WORK}
    nix eval --impure --json --file "$EXAMPLES_ROOT/tests/nix/account_ids.nix" > "$work/ids.json"
    python3 - "$work/ids.json" <<'PY'
import json
from pathlib import Path
import sys

data = json.loads(Path(sys.argv[1]).read_text())
assert set(data.keys()) == {"system", "shell", "admin", "build", "net", "llama", "browser", "dev"}, data
assert data["system"] == [1000, 1000]
assert data["shell"] == [2000, 2000]
assert data["admin"] == [2900, 2900]
assert data["browser"] == [1008, 1008]
assert data["dev"] == [1009, 1009]
PY
}

mesh_unit() {
    local work=${WORK}
    nix eval --impure --json --file "$EXAMPLES_ROOT/tests/nix/nixos_base.nix" > "$work/nixos_base.json"
    python3 - "$work/nixos_base.json" "$EXAMPLES_ROOT" "${INITOS_ROOT:-}" "$work" <<'PY'
import json
from pathlib import Path
import subprocess
import sys
import tempfile

config_path, examples_root_str, initos_root_str, work_dir = sys.argv[1:]
config = json.loads(Path(config_path).read_text())
examples_root = Path(examples_root_str)
mesh = config["mesh"]
assert mesh["wantedBy"] == ["sysinit.target"]
assert mesh["overrideStrategy"] == "asDropin"
assert "AssertPathExists=\n" in mesh["text"]
assert "UnsetEnvironment=MESH_INIT_DIR" in mesh["text"]
assert "ExecStartPre=" in mesh["text"]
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

unit_file = Path(initos_root_str) / "sidecar/lib/systemd/system/mesh-init.service" if initos_root_str else None
if unit_file and unit_file.is_file():
    unit_text = unit_file.read_text()
    assert "MESH_SCHEMA_DIR=/mnt/initos/opt/dmesh/etc/schemas" in unit_text
else:
    unit_text = (
        "[Unit]\n"
        "Description=Fixture mesh-init\n"
        "DefaultDependencies=no\n"
        "[Service]\n"
        "ExecStart=/mnt/initos/opt/ssh-mesh/bin/mesh-init\n"
    )

conf = (examples_root / "etc/nixos/configuration.nix").read_text()
assert "systemd.services.initos-console" not in conf
assert "systemd.services.initos-oneshot" not in conf
for name in ("getty@.service", "serial-getty@.service", "console-getty.service"):
    assert f'systemd.units."{name}".enable = lib.mkForce false' not in conf
assert "/mnt/initos/opt/initos/lib/systemd/system/mesh-init.service" in conf

with tempfile.TemporaryDirectory(prefix="initos-mesh-", dir=work_dir) as directory:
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
    local work=${WORK} system launcher priv=""
    if [[ -n "${NIXOS_SYSTEM_PATH:-}" ]]; then
        system=$(readlink -f "$NIXOS_SYSTEM_PATH")
    elif [[ -n "${INITOS_ROOT:-}" && -d "$INITOS_ROOT/target/nix/signer" ]]; then
        system=$(readlink -f "$INITOS_ROOT/target/nix/signer")
    elif [[ -n "${INITOS_ROOT:-}" && -d "$INITOS_ROOT/result-signer" ]]; then
        system=$(readlink -f "$INITOS_ROOT/result-signer")
    else
        system=$(nix eval --impure --raw --expr "(builtins.getFlake \"path:${EXAMPLES_ROOT}\").inputs.nixpkgs.outPath")
    fi
    if [[ -n "${INITOS_ROOT:-}" && -f "$INITOS_ROOT/sidecar/bin/initos-init-nixos" ]]; then
        launcher="$INITOS_ROOT/sidecar/bin/initos-init-nixos"
    else
        launcher="$work/stub-initos-init-nixos"
        printf '#!/bin/sh\nexit 0\n' > "$launcher"
        chmod +x "$launcher"
        export INITOS_INIT_NIXOS="$launcher"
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
            source "$1/bin/setup-nixos"
            install_root_private "$2/root" "$3" "$2/profile"
            test "$(readlink -e "$2/profile")" = "$3"
            test "$(cat "$2/root/etc/initos/nixos-profile")" = "$2/profile"
            test -x "$2/root/sbin/init"
            test "$(readlink "$2/root/var/run")" = /run
        ' bash "$EXAMPLES_ROOT" "$work" "$system"
    else
        source "$EXAMPLES_ROOT/bin/setup-nixos"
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
        cmp "$launcher" "$work/root/sbin/init"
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

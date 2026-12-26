#!/usr/bin/env bash
# Offline tests for mesh-init unit ordering, console policy, and sidecar staging.
set -euo pipefail
source "$(cd "$(dirname "$0")/.." && pwd)/lib/harness.sh"

console_login_unit() {
    python3 - "$INITOS_ROOT" <<'PY'
from pathlib import Path
import sys
import tomllib

root = Path(sys.argv[1])
defaults = root / "sidecar/share/mesh-init/defaults"
def service(name):
    return tomllib.loads((defaults / name).read_text())["Service"]
assert not (defaults / "init-console.toml").exists()
assert not (defaults / "initos-console.toml").exists()
hook = service("init-host-hook.toml")
assert hook["Type"] == "oneshot"
assert hook["ExecStart"] == "initos-boot-hook"
units = root / "sidecar/lib/systemd/system"
assert sorted(p.name for p in units.glob("*.service")) == ["mesh-init.service"]
PY
}

mesh_boot() {
    local work=${WORK} root=${INITOS_ROOT} script unit image executable target service
    for script in initos-init initos-boot-hook setup-initos-host net-start.sh; do
        bash -n "$root/sidecar/bin/$script"
    done
    sh -n "$root/sidecar/bin/net-start.sh"
    bash -n "$root/scripts/build.sh"
    python3 - "$root/sidecar/share/mesh-init/defaults/lmesh.toml" <<'PY'
from pathlib import Path
import sys
import tomllib

data = tomllib.loads(Path(sys.argv[1]).read_text())
svc = data["Service"]
env = data["Environment"]
assert svc["WorkingDirectory"] == "/home/net", svc
assert svc["User"] == "1006" and svc["Group"] == "1006", svc
assert "CAP_NET_ADMIN" in svc["AmbientCapabilities"], svc
assert "CAP_NET_ADMIN" in svc["CapabilityBoundingSet"], svc
assert env["HOME"] == "/home/net", env
PY
    unit="$root/sidecar/lib/systemd/system/mesh-init.service"
    grep -q '^ExecStart=/mnt/initos/opt/ssh-mesh/bin/mesh-init$' "$unit"
    ! grep -q '/home/system/' "$unit"
    ! grep -Eq '^(ExecStartPre=|Environment=(MESH_INIT_SEED|MESH_INIT_DIR|MESH_RUN_BASE|MESH_INIT_SOCK)=)' "$unit"
    test "$(find "$root/sidecar/lib/systemd/system" -name '*.service' | wc -l)" = 1
    grep -q '^Environment=HOME=/home/admin$' "$unit"
    grep -q '^Environment=MESH_INIT_FALLBACK_DIR=/mnt/initos/opt/initos/share/mesh-init/defaults$' "$unit"

    image="$work/image"
    mkdir -p "$image/etc/systemd/system" "$image/mnt/initos/opt/initos/bin" \
        "$image/mnt/initos/opt/ssh-mesh/bin" "$image/mnt/initos/opt/busybox/bin"
    cp "$unit" "$image/etc/systemd/system/mesh-init.service"
    for executable in initos/bin/initos-boot-hook ssh-mesh/bin/mesh-init busybox/bin/sh; do
        printf '#!/bin/sh\nexit 0\n' > "$image/mnt/initos/opt/$executable"
        chmod +x "$image/mnt/initos/opt/$executable"
    done
    for target in sysinit local-fs shutdown; do
        printf '[Unit]\nDescription=Fixture\nDefaultDependencies=no\n' \
            > "$image/etc/systemd/system/$target.target"
    done
    for service in systemd-tmpfiles-setup systemd-modules-load systemd-udev-trigger; do
        cat > "$image/etc/systemd/system/$service.service" <<'UNIT'
[Unit]
Description=Fixture early service
DefaultDependencies=no
After=local-fs.target
Before=sysinit.target
[Service]
Type=oneshot
ExecStart=/mnt/initos/opt/initos/bin/initos-boot-hook
UNIT
    done
    systemd-analyze verify --root="$image" mesh-init.service

    sed 's|/mnt/initos/opt/ssh-mesh/bin/mesh-init|/bin/true|g' "$unit" > "$work/mesh-init.service"
    cat > "$work/mesh-ordering.target" <<'UNIT'
[Unit]
Description=Stock sysinit ordering transaction
DefaultDependencies=no
Requires=mesh-init.service sysinit.target systemd-modules-load.service systemd-udev-trigger.service network-pre.target
After=sysinit.target network-pre.target
UNIT
    systemd-analyze verify --man=no "$work/mesh-ordering.target" "$work/mesh-init.service" 2>"$work/verify.log"
    cat "$work/verify.log"
    ! grep -qiE 'ordering cycle|cyclic|deleted.*job' "$work/verify.log"
    python3 - "$unit" <<'PY'
from pathlib import Path
import sys
unit = Path(sys.argv[1]).read_text()
after = next(l for l in unit.splitlines() if l.startswith("After="))
before = next(l for l in unit.splitlines() if l.startswith("Before="))
for service in ("systemd-modules-load.service", "systemd-udev-trigger.service"):
    assert service in after and service not in before
assert "network-pre.target" in before
assert not any(l.startswith(("Wants=", "Requires=")) for l in unit.splitlines())
assert "network-online.target" not in unit and "systemd-udev-settle.service" not in unit
PY
}

mesh_slot_staging() {
    local work=${WORK} root=${INITOS_ROOT}
    . "$root/scripts/build.sh" true
    cat > "$work/busybox" <<'SH'
#!/bin/sh
printf '%s\n' sh cat env
SH
    chmod +x "$work/busybox"
    INITOS_BIN="$work/busybox"
    INITOS_LOGIN_BIN="$work/busybox"
    USE_BUSYBOX="$work/busybox"
    _stage_mesh_stack() {
        mkdir -p "$1/opt/ssh-mesh/share/mesh-init/defaults"
        printf '[Service]\nExecStart = "/upstream/unchanged"\n' \
            > "$1/opt/ssh-mesh/share/mesh-init/defaults/ssh-mesh.toml"
    }
    _stage_composefs_tools() { :; }
    _stage_nix_composefs() { :; }
    _stage_oci_runtime() { :; }
    _stage_bwrap() { :; }
    _stage_sidecar "$work/image"
    cmp "$root/sidecar/lib/systemd/system/mesh-init.service" \
        "$work/image/opt/initos/lib/systemd/system/mesh-init.service"
    [[ ! -e "$work/image/etc/systemd" ]]
    cmp "$root/sidecar/share/mesh-init/defaults/ssh-mesh.toml" \
        "$work/image/opt/initos/share/mesh-init/defaults/ssh-mesh.toml"
    cmp "$root/sidecar/share/mesh-init/defaults/ssh-mesh.toml" \
        "$work/image/opt/ssh-mesh/share/mesh-init/fallback/ssh-mesh.toml"
    grep -q '^ExecStart = "/upstream/unchanged"$' \
        "$work/image/opt/ssh-mesh/share/mesh-init/defaults/ssh-mesh.toml"
    [[ ! -e "$work/image/home/admin/etc/mesh-init" ]]
}

SUITE_ARGS=("$@")
run_suite_cases mesh_and_console console_login_unit mesh_boot mesh_slot_staging

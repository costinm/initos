#!/usr/bin/env bash
# Offline tests for sidecar/bin/initos-oci CLI/CAS/serve (no QEMU, mounts, or network).
set -euo pipefail
source "$(cd "$(dirname "$0")/.." && pwd)/lib/harness.sh"

boot_install_cas() {
    local work=${WORK}
    mkdir -p "$work/img" "$work/slot" "$work/bin"
    printf '%0200d\n' 9 > "$work/img/boot-initos-signed.vfat"
    printf metadata > "$work/img/slot.composefs"
    printf inline > "$work/img/small.sig"
    # Source definitions only; no signing, verification, or build command.
    source <(sed '/^case "${1:-}" in/,$d' "$INITOS_ROOT/sidecar/bin/initos-oci")
    slot_links "$work/img"
    [[ $(wc -l < "$work/img/slot.links") = 3 ]]
    while IFS=$'\t' read -r object name; do
        ln "$work/img/composefs/objects/$object" "$work/slot/$name"
        cmp "$work/img/$name" "$work/slot/$name"
        [[ "$work/img/$name" -ef "$work/img/composefs/objects/$object" ]]
        [[ $(stat -c %h "$work/slot/$name") = 3 ]]
    done < "$work/img/slot.links"
    # Re-running source preparation must not include its own previous link list.
    slot_links "$work/img"
    [[ $(wc -l < "$work/img/slot.links") = 3 ]]
}

pack_prerequisites() {
    local work=${WORK}
    local tools tool missing
    mkdir "$work/bin"
    cp "$INITOS_ROOT/sidecar/bin/initos-oci" "$work/bin/"
    tools=(mkcomposefs composefs-info fsverity sign.sh flock)
    for missing in "${tools[@]}"; do
        for tool in "${tools[@]}"; do
            rm -f "$work/bin/$tool"
            [ "$tool" = "$missing" ] && continue
            printf '#!/bin/sh\nexit 99\n' > "$work/bin/$tool"
            chmod +x "$work/bin/$tool"
        done
        if PATH="$work/bin" SECRETS="$work/unused-fixture-keys" /bin/bash \
            "$work/bin/initos-oci" pack "$work/no-input" "$work/no-objects" \
            "$work/output/release" > "$work/log" 2>&1; then
            echo "FAIL: accepted missing $missing" >&2
            exit 1
        fi
        grep -Fq "required command is missing: $missing" "$work/log"
        [[ ! -e "$work/output" ]]
    done
}

no_shell_gc() {
    python3 - "$INITOS_ROOT" <<'PY'
from pathlib import Path
import re
import subprocess
import sys

root = Path(sys.argv[1])
oci = root / "sidecar/bin/initos-oci"
host = root / "sidecar/bin/setup-initos-host"
help_result = subprocess.run(
    ["bash", str(oci), "--help"], capture_output=True, text=True, check=True
)
assert "initos-oci pack " in help_result.stderr
assert not re.search(r"initos-oci\s+gc\b", help_result.stderr)
assert not re.search(r"^\s*gc\s*\(\)|^\s*gc\)", oci.read_text(), re.MULTILINE)
assert not re.search(r"\bcas_gc\b", host.read_text())
PY
}

release_cli() {
    local work=${WORK} destination dir
    mkdir -p "$work/bin" "$work/keys"
    cp "$INITOS_ROOT/sidecar/bin/sign.sh" "$INITOS_ROOT/sidecar/bin/initos-oci" "$work/bin/"
    export CALLS="$work/calls"
    cat > "$work/bin/nix" <<'SH'
#!/bin/sh
echo unexpected-build >> "$CALLS"
exit 1
SH
    chmod +x "$work/bin/"*
    export PATH="$work/bin:$PATH"
    cd "$work"
    sign.sh --help >/dev/null
    initos-oci --help >/dev/null 2>&1
    if env -u SECRETS sign.sh sign-boot "$work/release" > "$work/error" 2>&1; then
        echo "FAIL: accepted implicit keys" >&2; exit 1
    fi
    grep -q 'requires an explicit SECRETS' "$work/error"
    [[ ! -e "$work/release" ]]
    if SECRETS="$work/keys" sign.sh sign-boot "$work/release" > "$work/error" 2>&1; then
        echo "FAIL: accepted missing keys" >&2; exit 1
    fi
    grep -q 'missing signing key' "$work/error"
    [[ ! -e "$work/release" ]]
    printf fixture > "$work/keys/db.key"
    if SECRETS="$work/keys" sign.sh sign-boot "$work/release" > "$work/error" 2>&1; then
        echo "FAIL: accepted missing certificate" >&2; exit 1
    fi
    grep -q 'db.crt missing' "$work/error"
    [[ ! -e "$work/release" ]]
    (
        export SECRETS="$work/keys" SIGNING_KEYS_REQUIRED=0
        source <(sed '/^    if \[\[ -z "${1+x}" \]\]; then/,$d' "$work/bin/sign.sh")
        require_signing_keys() { [[ "$SIGNING_KEYS_REQUIRED" = 1 ]]; return 1; }
        sign-boot "$work/release" && exit 1
        [[ "$SIGNING_KEYS_REQUIRED" = 0 && ! -e "$work/release" ]]
    )
    if INITOS_OCI='' initos-oci publish "$work/missing" > "$work/error" 2>&1; then
        echo "FAIL: accepted empty publish destination" >&2; exit 1
    fi
    grep -q 'publish requires REGISTRY/PREFIX or INITOS_OCI' "$work/error"
    [[ ! -e "$work/missing" ]]
    if env -u INITOS_OCI initos-oci publish "$work/missing" > "$work/error" 2>&1; then exit 1; fi
    grep -q 'publish requires REGISTRY/PREFIX or INITOS_OCI' "$work/error"
    for destination in positional env; do
        if (
            source <(sed '/^case "${1:-}" in/,$d' "$work/bin/initos-oci")
            need() { :; }
            if [[ "$destination" = positional ]]; then
                INITOS_OCI=ignored.example/team/initos publish "$work/missing" registry.example/team/initos
            else
                INITOS_OCI=registry.example/team/initos publish "$work/missing"
            fi
        ) > "$work/error" 2>&1; then exit 1; fi
        grep -q 'expected unpacked signed release' "$work/error"
        [[ ! -e "$work/missing" ]]
    done
    [[ ! -e "$CALLS" ]]
    export out="$work/output"
    mkdir -p "$out"/{artifacts,staging,qemu,disks,test_efi,cache,releases,nix}
    mkdir -p "$work/unsigned-output"
    ln -s "$work/unsigned-output" "$out/nix/fixture"
    bash "$INITOS_ROOT/scripts/build.sh" clean
    for dir in artifacts staging qemu disks test_efi; do [[ ! -e "$out/$dir" ]]; done
    [[ -d "$out/releases" && -d "$out/cache" && -L "$out/nix/fixture" ]]
    [[ -f "$work/keys/db.key" ]]
}

registry_serve() {
    python3 - "$INITOS_ROOT/sidecar/bin/initos-oci" "$WORK" <<'PY'
import os
from pathlib import Path
import subprocess
import sys

cli = Path(sys.argv[1])
work = Path(sys.argv[2])
crane = work / "crane"
crane.write_text("#!/bin/sh\nprintf '%s\\n' \"$@\"\n")
crane.chmod(0o755)
env = dict(os.environ, PATH=f"{work}:/usr/bin:/bin")
env.pop("INITOS_REGISTRY_DATA_DIR", None)

def serve(*args):
    return subprocess.run(
        ["bash", str(cli), "serve", *args], env=env,
        text=True, capture_output=True, check=True)

assert serve().stdout.splitlines() == ["registry", "serve", "--address", "127.0.0.1:5058"]
data = work / "blob storage"
env["INITOS_REGISTRY_DATA_DIR"] = str(data)
result = serve("192.0.2.1:5058")
assert data.is_dir()
assert result.stdout.splitlines() == [
    "registry", "serve", "--address", "192.0.2.1:5058", "--disk", str(data),
]
assert "manifests/tags remain volatile" in result.stderr
env["INITOS_REGISTRY_DATA_DIR"] = str(crane / "invalid")
failed = subprocess.run(["bash", str(cli), "serve"], env=env, text=True, capture_output=True)
assert failed.returncode != 0
PY
}

SUITE_ARGS=("$@")
run_suite_cases oci_packaging \
    boot_install_cas pack_prerequisites no_shell_gc release_cli registry_serve

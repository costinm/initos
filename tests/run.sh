#!/usr/bin/env bash
# Unified test driver for InitOS.
# Usage: ./tests/run.sh [--list] [unit|offline|package|qemu-kernel|qemu-e2e|qemu|non-qemu|all] [--nix-result DIR]
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"
export PYTHONDONTWRITEBYTECODE=1

NIX_RESULT_ARG=""
LIST_ONLY=0
TIERS=()

usage() {
    cat <<'EOF'
Usage: ./tests/run.sh [--list] [TIER...] [--nix-result DIR]

Tiers:
  unit         Cargo checks + Rust unit/integration tests (NO QEMU)
  offline      bash -n + 6 pure offline suites + distro_setup (NO QEMU, NO Nix builds)
  package      5 package/sandbox suites (NO QEMU)
  qemu-kernel  Direct-kernel targeted VM suite (tests/qemu/kernel.py, NOT E2E, 8 boots)
  qemu-e2e     Full UEFI Secure Boot + TPM + GPT + OCI E2E (tests/qemu/e2e.sh, 4 boots)
  qemu         qemu-kernel + qemu-e2e
  non-qemu     unit + offline + package (default if no tier is passed)
  all          non-qemu + qemu

Options:
  --list             List all suites and sub-cases per tier and exit
  --nix-result DIR   Forward --nix-result DIR to tests/qemu/e2e.sh
  -h, --help         Show this help
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --list) LIST_ONLY=1; shift ;;
        --nix-result)
            NIX_RESULT_ARG=${2:?--nix-result requires a path}
            shift 2 ;;
        -h|--help) usage; exit 0 ;;
        unit|offline|package|qemu-kernel|qemu-e2e|qemu|non-qemu|all)
            TIERS+=("$1"); shift ;;
        *)
            echo "Unknown argument: $1" >&2
            usage >&2
            exit 2 ;;
    esac
done

EXPLICIT_TIERS=1
if [[ ${#TIERS[@]} -eq 0 ]]; then
    TIERS=(non-qemu)
    EXPLICIT_TIERS=0
fi

# Expand meta-tiers without duplicates while preserving order.
RUN_UNIT=0 RUN_OFFLINE=0 RUN_PACKAGE=0 RUN_QEMU_KERNEL=0 RUN_QEMU_E2E=0
for tier in "${TIERS[@]}"; do
    case "$tier" in
        unit) RUN_UNIT=1 ;;
        offline) RUN_OFFLINE=1 ;;
        package) RUN_PACKAGE=1 ;;
        qemu-kernel) RUN_QEMU_KERNEL=1 ;;
        qemu-e2e) RUN_QEMU_E2E=1 ;;
        qemu) RUN_QEMU_KERNEL=1; RUN_QEMU_E2E=1 ;;
        non-qemu) RUN_UNIT=1; RUN_OFFLINE=1; RUN_PACKAGE=1 ;;
        all) RUN_UNIT=1; RUN_OFFLINE=1; RUN_PACKAGE=1; RUN_QEMU_KERNEL=1; RUN_QEMU_E2E=1 ;;
    esac
done

if [[ "$LIST_ONLY" = 1 ]]; then
    echo "=== unit ==="
    echo "cargo: check-uefi check-all test(-p initos)"
    echo "=== offline (NO QEMU, NO Nix builds) ==="
    echo "bash-n: scripts/*.sh sidecar/bin/* tests/run.sh tests/lib/*.sh tests/offline/*.sh tests/package/*.sh tests/qemu/*.sh tests/qemu/lib/*.sh"
    for f in tests/offline/*.sh; do
        bash "$f" --list
    done
    python3 tests/offline/distro_setup.py --list
    echo "=== package (NO QEMU, real Nix packages / namespaces) ==="
    for f in tests/package/*.sh; do
        bash "$f" --list
    done
    python3 tests/package/oci_registry.py --list
    echo "=== qemu-kernel (DIRECT KERNEL targeted VMs, NOT E2E) ==="
    python3 tests/qemu/kernel.py --list
    echo "=== qemu-e2e (FULL UEFI Secure Boot + TPM + GPT E2E) ==="
    bash tests/qemu/e2e.sh --list
    exit 0
fi

declare -a SUMMARY=()
FAILURES=0

run_step() {
    local tier=$1 label=$2
    shift 2
    local t0 t1 dt
    echo ""
    echo "=== [$tier] $label ==="
    t0=$(date +%s)
    if "$@"; then
        t1=$(date +%s)
        dt=$((t1 - t0))
        SUMMARY+=("$(printf '%-12s %-28s PASS (%3ds)' "$tier" "$label" "$dt")")
    else
        t1=$(date +%s)
        dt=$((t1 - t0))
        SUMMARY+=("$(printf '%-12s %-28s FAIL (%3ds)' "$tier" "$label" "$dt")")
        FAILURES=$((FAILURES + 1))
        return 1
    fi
}

run_bash_syntax() {
    bash -n \
        scripts/*.sh sidecar/bin/* \
        tests/run.sh tests/lib/*.sh tests/offline/*.sh tests/package/*.sh \
        tests/qemu/*.sh tests/qemu/lib/*.sh
}

use_env() {
    local env=$1 ref=$2 check=${3:-} p
    [[ -n $check ]] && command -v "$check" >/dev/null 2>&1 && return 0
    for p in "${HOME:-}/opt/$env/bin/activate" "/mnt/$env/bin/activate" "/opt/$env/bin/activate"; do
        if [[ -r $p ]]; then . "$p"; return 0; fi
    done
    printf 'Missing %s. Setup:\n  nix build %s -o ~/opt/%s\n' "$env" "$ref" "$env" >&2
    return 1
}

run_unit_tier() {
    use_env rust-dev "github:costinm/ssh-mesh?dir=devenv#rust-dev" cargo || { FAILURES=$((FAILURES + 1)); return 1; }
    run_step unit "cargo check uefi" cargo check --target x86_64-unknown-uefi --bin efi
    run_step unit "cargo check all-targets" cargo check --all-targets
    run_step unit "cargo test -p initos" cargo test -p initos
}

run_offline_tier() {
    if ! command -v mkfs.erofs >/dev/null 2>&1 || [[ -z "${USE_BUSYBOX:-}" ]]; then
        use_env initos-dev "path:devenv#initos-dev" || { FAILURES=$((FAILURES + 1)); return 1; }
    fi
    run_step offline "bash -n syntax check" run_bash_syntax
    local s
    for s in \
        tests/offline/installer.sh \
        tests/offline/host_updater.sh \
        tests/offline/boot_upgrade.sh \
        tests/offline/oci_packaging.sh \
        tests/offline/signing_and_images.sh \
        tests/offline/mesh_and_console.sh \
        tests/offline/qemu_harness.sh; do
        run_step offline "${s#tests/offline/}" bash "$s"
    done
    run_step offline "distro_setup.py" python3 tests/offline/distro_setup.py
}

run_package_tier() {
    if ! command -v mkfs.erofs >/dev/null 2>&1 || [[ -z "${USE_BUSYBOX:-}" ]]; then
        use_env initos-dev "path:devenv#initos-dev" || { FAILURES=$((FAILURES + 1)); return 1; }
    fi
    local s
    for s in \
        tests/package/signer_artifacts.sh \
        tests/package/sign_sandbox.sh \
        tests/package/oci_flow.sh \
        tests/package/mesh_runtime.sh; do
        run_step package "${s#tests/package/}" bash "$s"
    done
    run_step package "oci_registry.py" python3 tests/package/oci_registry.py
}

run_qemu_kernel_tier() {
    if ! command -v mkfs.erofs >/dev/null 2>&1 || [[ -z "${USE_BUSYBOX:-}" ]]; then
        use_env initos-dev "path:devenv#initos-dev" || { FAILURES=$((FAILURES + 1)); return 1; }
    fi
    run_step qemu-kernel "kernel.py" python3 tests/qemu/kernel.py
}

run_qemu_e2e_tier() {
    if ! command -v mkfs.erofs >/dev/null 2>&1 || [[ -z "${USE_BUSYBOX:-}" ]]; then
        use_env initos-dev "path:devenv#initos-dev" || { FAILURES=$((FAILURES + 1)); return 1; }
    fi
    local -a cmd=(bash tests/qemu/e2e.sh)
    if [[ -n "$NIX_RESULT_ARG" ]]; then
        cmd+=(--nix-result "$NIX_RESULT_ARG")
    elif [[ -n "${QEMU_E2E_NIX_RESULT:-}" ]]; then
        cmd+=(--nix-result "$QEMU_E2E_NIX_RESULT")
    elif [[ -z "${RESET_QEMU_STATE_FROM_ARTIFACTS:-}" && "${E2E_REBUILD_RUST:-0}" != 1 && -d target/nix/signer ]]; then
        cmd+=(--nix-result target/nix/signer)
    fi
    run_step qemu-e2e "e2e.sh" "${cmd[@]}"
}

set +e
if [[ "$RUN_UNIT" = 1 ]]; then run_unit_tier; fi
if [[ "$RUN_OFFLINE" = 1 ]]; then run_offline_tier; fi
if [[ "$RUN_PACKAGE" = 1 ]]; then run_package_tier; fi
if [[ "$RUN_QEMU_KERNEL" = 1 ]]; then run_qemu_kernel_tier; fi
if [[ "$RUN_QEMU_E2E" = 1 ]]; then run_qemu_e2e_tier; fi
set -e

echo ""
echo "================ TEST SUMMARY ================"
for line in "${SUMMARY[@]}"; do
    echo "  $line"
done
echo "=============================================="
if [[ "$EXPLICIT_TIERS" = 0 && "$FAILURES" = 0 ]]; then
    echo "Hint: QEMU suites skipped by default; run ./tests/run.sh qemu-kernel (direct-kernel), ./tests/run.sh qemu-e2e (UEFI/TPM E2E), or ./tests/run.sh all."
fi
[[ "$FAILURES" -eq 0 ]]

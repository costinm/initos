#!/usr/bin/env bash
# Standalone test driver for examples/.
# Usage: ./examples/tests/run.sh [--list] [offline|package|all]
set -euo pipefail

EXAMPLES_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$EXAMPLES_ROOT"
export PYTHONDONTWRITEBYTECODE=1

LIST_ONLY=0
TIERS=()

usage() {
    cat <<'EOF'
Usage: ./examples/tests/run.sh [--list] [TIER...]

Tiers:
  offline  bash -n + nixos_push.sh + distro_setup.py (NO Nix eval)
  package  nixos_eval.sh + example flake evaluation
  all      offline + package (default if no tier is passed)

Options:
  --list   List all example suites and exit
  -h, --help
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --list) LIST_ONLY=1; shift ;;
        -h|--help) usage; exit 0 ;;
        offline|package|all) TIERS+=("$1"); shift ;;
        *)
            echo "Unknown argument: $1" >&2
            usage >&2
            exit 2 ;;
    esac
done

if [[ ${#TIERS[@]} -eq 0 ]]; then
    TIERS=(all)
fi

RUN_OFFLINE=0 RUN_PACKAGE=0
for tier in "${TIERS[@]}"; do
    case "$tier" in
        offline) RUN_OFFLINE=1 ;;
        package) RUN_PACKAGE=1 ;;
        all) RUN_OFFLINE=1; RUN_PACKAGE=1 ;;
    esac
done

if [[ "$LIST_ONLY" = 1 ]]; then
    echo "=== examples/tests offline ==="
    echo "bash-n: examples/bin/* examples/tests/*.sh examples/tests/lib/*.sh"
    bash "$EXAMPLES_ROOT/tests/nixos_push.sh" --list
    python3 "$EXAMPLES_ROOT/tests/distro_setup.py" --list
    echo "=== examples/tests package ==="
    bash "$EXAMPLES_ROOT/tests/nixos_eval.sh" --list
    echo "flake-eval: nixos-root initos-system-user"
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
        SUMMARY+=("$(printf '%-10s %-28s PASS (%3ds)' "$tier" "$label" "$dt")")
    else
        t1=$(date +%s)
        dt=$((t1 - t0))
        SUMMARY+=("$(printf '%-10s %-28s FAIL (%3ds)' "$tier" "$label" "$dt")")
        FAILURES=$((FAILURES + 1))
        return 1
    fi
}

run_bash_syntax() {
    bash -n "$EXAMPLES_ROOT"/bin/* "$EXAMPLES_ROOT"/tests/*.sh "$EXAMPLES_ROOT"/tests/lib/*.sh
}

run_flake_eval() {
    local name initos_flake_root=""
    name=$(nix eval --raw "path:${EXAMPLES_ROOT}#nixos-root.name")
    echo "nixos-root: $name"
    [[ -n "$name" ]]
    if [[ -n "${INITOS_ROOT:-}" && -f "$INITOS_ROOT/flake.nix" ]]; then
        initos_flake_root="$INITOS_ROOT"
    elif [[ -f "$EXAMPLES_ROOT/../flake.nix" && -f "$EXAMPLES_ROOT/../sidecar/bin/initos-init-nixos" ]]; then
        initos_flake_root=$(cd "$EXAMPLES_ROOT/.." && pwd)
    fi
    if [[ -n "$initos_flake_root" ]]; then
        name=$(nix eval --no-write-lock-file \
            --override-input initos "path:${initos_flake_root}" \
            --raw "path:${EXAMPLES_ROOT}/profiles/system#initos-system-user.name")
        echo "initos-system-user: $name"
        [[ "$name" = initos-system-user ]]
    else
        echo "SKIP: initos-system-user flake eval (no local initos checkout; remote initos flake untested offline)"
    fi
}

set +e
if [[ "$RUN_OFFLINE" = 1 ]]; then
    run_step offline "bash -n" run_bash_syntax
    run_step offline "nixos_push.sh" bash "$EXAMPLES_ROOT/tests/nixos_push.sh"
    run_step offline "distro_setup.py" python3 "$EXAMPLES_ROOT/tests/distro_setup.py"
fi
if [[ "$RUN_PACKAGE" = 1 ]]; then
    run_step package "nixos_eval.sh" bash "$EXAMPLES_ROOT/tests/nixos_eval.sh"
    run_step package "flake-eval" run_flake_eval
fi
set -e

echo ""
echo "================ EXAMPLES TEST SUMMARY ================"
for line in "${SUMMARY[@]}"; do
    echo "  $line"
done
echo "======================================================="
[[ "$FAILURES" -eq 0 ]]

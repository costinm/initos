#!/usr/bin/env bash
# Shared sub-case harness for standalone example test suites under examples/tests/.
EXAMPLES_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
export EXAMPLES_ROOT

if [[ -z "${INITOS_ROOT:-}" && -f "$EXAMPLES_ROOT/../sidecar/bin/initos-init-nixos" ]]; then
    INITOS_ROOT=$(cd "$EXAMPLES_ROOT/.." && pwd)
    export INITOS_ROOT
fi

run_suite_cases() {
    local suite=$1
    shift
    local -a available=("$@")
    local -a selected=()
    local arg case_fn found tmp_root

    for arg in "${SUITE_ARGS[@]:-}"; do
        case "$arg" in
            --list)
                printf '%s:' "$suite"
                for case_fn in "${available[@]}"; do
                    printf ' %s' "$case_fn"
                done
                printf '\n'
                return 0
                ;;
            --help|-h)
                printf 'Usage: %s [--list] [CASE...]\nAvailable cases: %s\n' \
                    "$0" "${available[*]}"
                return 0
                ;;
            '')
                ;;
            *)
                found=0
                for case_fn in "${available[@]}"; do
                    if [[ "$case_fn" == "$arg" ]]; then
                        found=1
                        break
                    fi
                done
                if [[ "$found" -ne 1 ]]; then
                    echo "Unknown case '$arg' for suite '$suite'. Available: ${available[*]}" >&2
                    return 2
                fi
                selected+=("$arg")
                ;;
        esac
    done

    if [[ "${#selected[@]}" -eq 0 ]]; then
        selected=("${available[@]}")
    fi

    if [[ -n "${INITOS_ROOT:-}" && -d "$INITOS_ROOT/target" ]]; then
        tmp_root="$INITOS_ROOT/target/tmp"
    else
        tmp_root="${TMPDIR:-/tmp}/initos-examples-tmp"
    fi
    mkdir -p "$tmp_root"
    for case_fn in "${selected[@]}"; do
        (
            set -euo pipefail
            WORK=$(mktemp -d "$tmp_root/${suite}-${case_fn}.XXXXXX")
            export WORK
            trap 'rc=$?; if [[ $rc -ne 0 && -s "$WORK/log" ]]; then echo "--- $WORK/log tail ---" >&2; tail -60 "$WORK/log" >&2 || true; fi; chmod -R u+w "$WORK" 2>/dev/null || true; rm -rf "$WORK"; exit "$rc"' EXIT
            "$case_fn"
            echo "PASS: ${suite}/${case_fn}"
        )
    done
    rmdir "$tmp_root" 2>/dev/null || true
}

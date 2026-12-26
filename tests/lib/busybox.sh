#!/usr/bin/env bash
# Shared BusyBox resolver for InitOS tests.
initos_busybox() {
    local repo candidate
    repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
    for candidate in \
        "${BUSYBOX:-}" \
        "${USE_BUSYBOX:-}" \
        "${INITOS_TEST_BUSYBOX:-}" \
        "${BUNDBB:-}" \
        /mnt/initos/opt/busybox/bin/busybox \
        "${INITOS_INPUTS:+$INITOS_INPUTS/busybox}" \
        "${REPO_ROOT:+$REPO_ROOT/target/nix/signer/bin/busybox}" \
        "${repo}/target/nix/signer/bin/busybox" \
        /opt/busybox/bin/busybox; do
        if [[ -n "$candidate" && -x "$candidate" ]]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    candidate=$(command -v busybox 2>/dev/null || true)
    if [[ -n "$candidate" && -x "$candidate" ]]; then
        printf '%s\n' "$candidate"
        return 0
    fi
    echo "busybox not found; activate initos-dev (. ~/opt/initos-dev/bin/activate) or set BUSYBOX/USE_BUSYBOX" >&2
    return 1
}

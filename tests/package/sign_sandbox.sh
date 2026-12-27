#!/usr/bin/env bash
# Test initos-signer in an isolated bubblewrap sandbox (no network, host keys, or builds).
set -euo pipefail

if [[ "${1:-}" == --list ]]; then
    echo "sign_sandbox: default"
    exit 0
fi

PROJECT_ROOT=$(cd "$(dirname "$0")/../.." && pwd)
SIGNER="${1:-${SIGNER:-}}"
KERNEL_HOST="${2:-${KERNEL_DIR:-}}"

if [[ -z "$SIGNER" ]]; then
    for cand in "${PROJECT_ROOT}/target/nix/signer" "${PROJECT_ROOT}/result-signer"; do
        if [[ -d "$cand" ]]; then
            SIGNER="$cand"
            break
        fi
    done
fi
if [[ -z "${SIGNER}" || ! -d "${SIGNER}" ]]; then
    echo "ERROR: signer path not found. Build with: nix build path:.#initos-signer -o target/nix/signer" >&2
    exit 1
fi

if ! command -v bwrap >/dev/null 2>&1; then
    echo "ERROR: bubblewrap (bwrap) not found" >&2
    exit 1
fi

mkdir -p "${PROJECT_ROOT}/target/tmp"
WORK=$(mktemp -d "${PROJECT_ROOT}/target/tmp/sign-bwrap.XXXXXX")
trap 'chmod -R u+w "${WORK}" 2>/dev/null || true; rm -rf "${WORK}"' EXIT

echo "root:x:0:0:root:/root:/bin/sh" > "${WORK}/passwd"
echo "build:x:$(id -u):$(id -g):build:/out:/bin/sh" >> "${WORK}/passwd"
echo "root:x:0:" > "${WORK}/group"
echo "build:x:$(id -g):" >> "${WORK}/group"

SIGNER_REAL="$(readlink -f "${SIGNER}")"
BASH_PATH=$(head -n 1 "${SIGNER_REAL}/bin/sign.sh" | sed 's/^#!//' | awk '{print $1}')
COREUTILS_BIN=$(grep -o '/nix/store/[^:]*-coreutils-[^:]*/bin' "${SIGNER_REAL}/bin/sign.sh" | head -n 1)
ENV_PATH="${COREUTILS_BIN}/env"

BWRAP_ARGS=(
    --tmpfs /
    --proc /proc
    --dev /dev
    --tmpfs /tmp
    --dir /bin
    --dir /usr
    --dir /usr/bin
    --dir /etc
    --symlink "${BASH_PATH}" /bin/sh
    --symlink "${BASH_PATH}" /bin/bash
    --symlink "${ENV_PATH}" /usr/bin/env
    --ro-bind "${WORK}/passwd" /etc/passwd
    --ro-bind "${WORK}/group" /etc/group
    --ro-bind /nix/store /nix/store
    --ro-bind "${SIGNER_REAL}" "${SIGNER_REAL}"
    --bind "${WORK}" /out
    --unshare-net
    --unshare-pid
    --die-with-parent
)

KERNEL_TYPE=""
if [[ -n "${KERNEL_HOST}" ]]; then
    if [[ -d "${KERNEL_HOST}" ]]; then
        KERNEL_REAL="$(readlink -f "${KERNEL_HOST}")"
        KERNEL_TYPE="dir"
        BWRAP_ARGS+=(--ro-bind "${KERNEL_REAL}" /out/kernel)
    elif [[ -f "${KERNEL_HOST}" ]]; then
        KERNEL_REAL="$(readlink -f "${KERNEL_HOST}")"
        KERNEL_TYPE="file"
        BWRAP_ARGS+=(--ro-bind "${KERNEL_REAL}" /out/kernel/bzImage)
    fi
else
    for cand_dir in "${PROJECT_ROOT}/target/nix/kernel" "${PROJECT_ROOT}/result-kernel"; do
        if [[ -d "$cand_dir" ]]; then
            KERNEL_TYPE="dir"
            BWRAP_ARGS+=(--ro-bind "$(readlink -f "$cand_dir")" /out/kernel)
            break
        fi
    done
    if [[ -z "${KERNEL_TYPE}" ]]; then
        for cand_file in \
            "${PROJECT_ROOT}/target/img/bzImage" \
            "${PROJECT_ROOT}/target/linux/arch/x86/boot/bzImage" \
            "${PROJECT_ROOT}/target/linux/arch/x86_64/boot/bzImage"; do
            if [[ -f "$cand_file" ]]; then
                KERNEL_TYPE="file"
                BWRAP_ARGS+=(--ro-bind "$(readlink -f "$cand_file")" /out/kernel/bzImage)
                break
            fi
        done
    fi
fi

if [[ -z "${KERNEL_TYPE}" ]]; then
    echo "ERROR: No kernel found for sign_sandbox (set KERNEL_DIR or build target/nix/kernel)" >&2
    exit 1
fi

cat > "${WORK}/inner.sh" <<'INNER'
#!/bin/sh
set -eu
SIGNER_PATH="$1"
KERNEL_TYPE="$2"
COREUTILS_BIN="$3"
ARTIFACTS_PATH="${SIGNER_PATH}"
OUT=/out/result

export HOME=/out
export TMPDIR=/tmp
export PATH="${SIGNER_PATH}/bin:${COREUTILS_BIN}:$PATH"
export SECRETS="/out/keys"

if [ "${KERNEL_TYPE}" = "dir" ]; then
    if [ -d "/out/kernel/opt/kernel-image" ]; then
        export KERNEL_DIR="/out/kernel/opt/kernel-image"
    else
        export KERNEL_DIR="/out/kernel"
    fi
elif [ "${KERNEL_TYPE}" = "file" ]; then
    export KERNEL_BZIMAGE="/out/kernel/bzImage"
fi

sign.sh sign_init
sign.sh sign-boot "${OUT}" "${KERNEL_DIR:-${KERNEL_BZIMAGE%/*}}" "${ARTIFACTS_PATH}"

check_file() {
    if [ ! -f "$1" ]; then
        echo "FAIL: missing signed sandbox output $1" >&2
        exit 1
    fi
}

check_sig() {
    local image=$1
    local found=0 s
    for s in "${image}".*.db.sig; do
        if [ -f "$s" ]; then
            found=1
            break
        fi
    done
    if [ "$found" != 1 ]; then
        echo "FAIL: missing db.sig for $image" >&2
        exit 1
    fi
}

check_file "${OUT}/img/initos.erofs"
check_sig "${OUT}/img/initos.erofs"
if [ -n "${KERNEL_DIR:-}" ]; then
    if [ -d "${KERNEL_DIR}/firmware" ] || [ -f "${KERNEL_DIR}/firmware-light.composefs" ]; then
        check_file "${OUT}/img/firmware-light.composefs"
        check_sig "${OUT}/img/firmware-light.composefs"
    fi
    if [ -e "${OUT}/img/firmware.erofs" ]; then
        echo "FAIL: unexpected firmware.erofs" >&2
        exit 1
    fi
    for m in "${OUT}"/img/modules-*.erofs; do
        if [ -f "$m" ]; then
            check_file "$m"
            check_sig "$m"
        fi
    done
fi
check_file "${OUT}/img/boot-initos-signed.vfat"
check_file "${SECRETS}/PK.crt"
check_file "${SECRETS}/KEK.crt"
check_file "${SECRETS}/db.key"
check_file "${SECRETS}/db.crt"
INNER
chmod +x "${WORK}/inner.sh"

bwrap "${BWRAP_ARGS[@]}" /bin/sh /out/inner.sh "${SIGNER_REAL}" "${KERNEL_TYPE}" "${COREUTILS_BIN}"
echo "PASS: sign_sandbox"

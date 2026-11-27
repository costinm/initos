# Source from the repository root before running cargo, scripts, or QEMU tests.
# Shared SDK links and Cargo caches live under $DEV_ROOT/ssh-mesh-dev; repo
# build/test tempdirs live under target/tmp.

if [ -n "${BASH_SOURCE:-}" ]; then
    _env_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
else
    _env_dir="$(pwd)"
fi

export REPO_ROOT="${_env_dir}"
if [ -f "${REPO_ROOT}/target/setup-env.sh" ]; then
    . "${REPO_ROOT}/target/setup-env.sh"
fi

export DEV_ROOT="${DEV_ROOT:-${HOME}/opt}"
if [ -n "${_INITOS_ENV_DEV_ROOT:-}" ] && [ "${DEV_ROOT}" != "${_INITOS_ENV_DEV_ROOT}" ]; then
    _prev_mesh="${_INITOS_ENV_DEV_ROOT}/ssh-mesh-dev"
    _prev_rust="${_INITOS_ENV_DEV_ROOT}/rust"
    [ "${SSH_MESH_DEV:-}" = "${_prev_mesh}" ] && unset SSH_MESH_DEV
    [ "${RUST_SDK_ROOT:-}" = "${_prev_rust}" ] && unset RUST_SDK_ROOT
    [ "${INITOS_NIX_PROFILE:-}" = "${_prev_mesh}/nix/initos-deps" ] && unset INITOS_NIX_PROFILE NIX_PROFILE
    [ "${INITOS_INPUTS:-}" = "${_prev_mesh}/nix/initos-inputs" ] && unset INITOS_INPUTS
    [ "${RUSTUP_HOME:-}" = "${_prev_rust}/rustup" ] && unset RUSTUP_HOME
    [ "${CARGO_HOME:-}" = "${_prev_mesh}/cargo" ] || [ "${CARGO_HOME:-}" = "${_prev_rust}/cargo" ] && unset CARGO_HOME
    unset _prev_mesh _prev_rust
fi

export SSH_MESH_DEV="${SSH_MESH_DEV:-${DEV_ROOT}/ssh-mesh-dev}"
export RUST_SDK_ROOT="${RUST_SDK_ROOT:-${DEV_ROOT}/rust}"
export INITOS_NIX_PROFILE="${INITOS_NIX_PROFILE:-${SSH_MESH_DEV}/nix/initos-deps}"
export NIX_PROFILE="${INITOS_NIX_PROFILE}"
export INITOS_INPUTS="${INITOS_INPUTS:-${SSH_MESH_DEV}/nix/initos-inputs}"
export NIX_CONFIG="${NIX_CONFIG:-experimental-features = nix-command flakes}"
export TMPDIR="${INITOS_TMPDIR:-${REPO_ROOT}/target/tmp}"

if [ -n "${_INITOS_ENV_INPUTS:-}" ] && [ "${INITOS_INPUTS}" != "${_INITOS_ENV_INPUTS}" ]; then
    [ "${USE_BUSYBOX:-}" = "${_INITOS_ENV_INPUTS}/busybox" ] && unset USE_BUSYBOX
    [ "${BUSYBOX:-}" = "${_INITOS_ENV_INPUTS}/busybox" ] && unset BUSYBOX
    [ "${INITOS_TEST_BUSYBOX:-}" = "${_INITOS_ENV_INPUTS}/busybox" ] && unset INITOS_TEST_BUSYBOX
    [ "${COMPOSEFS_TOOLS_PKG:-}" = "${_INITOS_ENV_INPUTS}/composefs-tools" ] && unset COMPOSEFS_TOOLS_PKG
    [ "${CFSCTL_PKG:-}" = "${_INITOS_ENV_INPUTS}/cfsctl" ] && unset CFSCTL_PKG
    [ "${NIX_COMPOSEFS_PKG:-}" = "${_INITOS_ENV_INPUTS}/nix-composefs" ] && unset NIX_COMPOSEFS_PKG
    [ "${OCI_RUNTIME_PKG:-}" = "${_INITOS_ENV_INPUTS}/oci-runtime" ] && unset OCI_RUNTIME_PKG
    [ "${MESH_PKG:-}" = "${_INITOS_ENV_INPUTS}/ssh-mesh" ] && unset MESH_PKG
    [ "${DMESH_PKG:-}" = "${_INITOS_ENV_INPUTS}/dmesh" ] && unset DMESH_PKG
    [ "${BWRAP_BIN:-}" = "${_INITOS_ENV_INPUTS}/bwrap" ] && unset BWRAP_BIN
    [ "${QEMU_ACTIVATION_TOOLS:-}" = "${_INITOS_ENV_INPUTS}/qemu-activation-tools" ] && unset QEMU_ACTIVATION_TOOLS
fi

if [ -d "${RUST_SDK_ROOT}" ]; then
    export RUSTUP_HOME="${INITOS_RUSTUP_HOME:-${RUST_SDK_ROOT}/rustup}"
else
    export RUSTUP_HOME="${INITOS_RUSTUP_HOME:-${REPO_ROOT}/target/rustup}"
fi
if [ -d "${SSH_MESH_DEV}/cargo" ] || [ -d "${SSH_MESH_DEV}" ]; then
    export CARGO_HOME="${INITOS_CARGO_HOME:-${SSH_MESH_DEV}/cargo}"
elif [ -d "${RUST_SDK_ROOT}/cargo" ]; then
    export CARGO_HOME="${INITOS_CARGO_HOME:-${RUST_SDK_ROOT}/cargo}"
else
    export CARGO_HOME="${INITOS_CARGO_HOME:-${REPO_ROOT}/target/cargo}"
fi

mkdir -p \
    "${TMPDIR}" \
    "${CARGO_HOME}" \
    "${RUSTUP_HOME}" \
    "$(dirname "${NIX_PROFILE}")"

# Packaging inputs for scripts/build.sh and tests/build-qemu.sh when populated by setup-dev.sh.
if [ -d "${INITOS_INPUTS}" ]; then
    if [ -e "${INITOS_INPUTS}/busybox" ]; then
        export USE_BUSYBOX="${USE_BUSYBOX:-${INITOS_INPUTS}/busybox}"
        export BUSYBOX="${BUSYBOX:-${INITOS_INPUTS}/busybox}"
        export INITOS_TEST_BUSYBOX="${INITOS_TEST_BUSYBOX:-${INITOS_INPUTS}/busybox}"
    fi
    [ -d "${INITOS_INPUTS}/composefs-tools" ] && export COMPOSEFS_TOOLS_PKG="${COMPOSEFS_TOOLS_PKG:-${INITOS_INPUTS}/composefs-tools}"
    [ -d "${INITOS_INPUTS}/cfsctl" ] && export CFSCTL_PKG="${CFSCTL_PKG:-${INITOS_INPUTS}/cfsctl}"
    [ -d "${INITOS_INPUTS}/nix-composefs" ] && export NIX_COMPOSEFS_PKG="${NIX_COMPOSEFS_PKG:-${INITOS_INPUTS}/nix-composefs}"
    [ -d "${INITOS_INPUTS}/oci-runtime" ] && export OCI_RUNTIME_PKG="${OCI_RUNTIME_PKG:-${INITOS_INPUTS}/oci-runtime}"
    [ -d "${INITOS_INPUTS}/ssh-mesh" ] && export MESH_PKG="${MESH_PKG:-${INITOS_INPUTS}/ssh-mesh}"
    [ -d "${INITOS_INPUTS}/dmesh" ] && export DMESH_PKG="${DMESH_PKG:-${INITOS_INPUTS}/dmesh}"
    [ -e "${INITOS_INPUTS}/bwrap" ] && export BWRAP_BIN="${BWRAP_BIN:-${INITOS_INPUTS}/bwrap}"
    [ -d "${INITOS_INPUTS}/qemu-activation-tools" ] && export QEMU_ACTIVATION_TOOLS="${QEMU_ACTIVATION_TOOLS:-${INITOS_INPUTS}/qemu-activation-tools}"
fi

if [ ! -d "${INITOS_NIX_PROFILE}/bin" ] || [ ! -x "${INITOS_INPUTS}/busybox" ]; then
    echo "env.sh warning: dev SDK links incomplete under DEV_ROOT=${DEV_ROOT}; run ./scripts/setup-dev.sh" >&2
fi

if [ -z "${KERNEL_DIR:-}" ] && [ -z "${KERNEL_BZIMAGE:-}" ] \
    && [ -f "${REPO_ROOT}/target/nix/kernel/opt/kernel-image/bzImage" ]; then
    export KERNEL_DIR="${REPO_ROOT}/target/nix/kernel/opt/kernel-image"
fi

_path_force_prepend() {
    [ -d "$1" ] || return 0
    local _old _new="" _part
    local _ifs="${IFS}"
    _old="${PATH:-}"
    IFS=':'
    for _part in ${_old}; do
        [ -n "${_part}" ] || continue
        [ "${_part}" = "$1" ] && continue
        _new="${_new:+${_new}:}${_part}"
    done
    IFS="${_ifs}"
    PATH="$1${_new:+:${_new}}"
}

_path_force_prepend "/nix/var/nix/profiles/default/bin"
_path_force_prepend "${CARGO_HOME}/bin"
_path_force_prepend "${SSH_MESH_DEV}/bin"
_path_force_prepend "${INITOS_NIX_PROFILE}/bin"
_path_force_prepend "${REPO_ROOT}/target/x86_64-unknown-linux-musl/release"
export PATH
export _INITOS_ENV_DEV_ROOT="${DEV_ROOT}"
export _INITOS_ENV_INPUTS="${INITOS_INPUTS}"

unset _env_dir
unset -f _path_force_prepend

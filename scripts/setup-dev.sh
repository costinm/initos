#!/usr/bin/env bash
# Explicit dev environment setup. Reuses $DEV_ROOT/ssh-mesh-dev for shared cargo caches and Nix links.
set -euo pipefail
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [[ $# -gt 1 || ${1:-} == --help || ${1:-} == -h ]]; then
    echo "Usage: setup-dev.sh [DIR] (default: ~/opt)"
    [[ $# -le 1 ]] && exit 0 || exit 2
fi
if ! command -v nix >/dev/null 2>&1 && [[ -x /nix/var/nix/profiles/default/bin/nix ]]; then
    export PATH="/nix/var/nix/profiles/default/bin:${PATH}"
fi
mkdir -p "${1:-${DEV_ROOT:-$HOME/opt}}"
DEV_ROOT="$(cd "${1:-${DEV_ROOT:-$HOME/opt}}" && pwd)"
export DEV_ROOT
if [[ $# -eq 1 ]]; then
    export SSH_MESH_DEV="$DEV_ROOT/ssh-mesh-dev"
    export RUST_SDK_ROOT="$DEV_ROOT/rust"
    export INITOS_NIX_PROFILE="$SSH_MESH_DEV/nix/initos-deps"
    export INITOS_INPUTS="$SSH_MESH_DEV/nix/initos-inputs"
else
    export SSH_MESH_DEV="${SSH_MESH_DEV:-$DEV_ROOT/ssh-mesh-dev}"
    export RUST_SDK_ROOT="${RUST_SDK_ROOT:-$DEV_ROOT/rust}"
fi
export NIX_CONFIG="${NIX_CONFIG:-experimental-features = nix-command flakes}"

mkdir -p "$SSH_MESH_DEV"/{bin,cargo,etc/schemas,nix} "$RUST_SDK_ROOT/rustup/toolchains" "$REPO/target/tmp"

nix build "path:$REPO#dev-deps" --out-link "$SSH_MESH_DEV/nix/initos-deps"
nix build "path:$REPO#dev-inputs" --out-link "$SSH_MESH_DEV/nix/initos-inputs"
nix build "path:$REPO#rust-sdk" --out-link "$SSH_MESH_DEV/nix/initos-rust-sdk"
if [[ ! -e "$SSH_MESH_DEV/nix/runtime-deps" ]]; then
    nix build "path:$REPO#ssh-mesh-runtime-deps" --out-link "$SSH_MESH_DEV/nix/runtime-deps"
fi

# Register an initos-specific toolchain name so ssh-mesh/dmesh toolchains stay intact.
initos_tc="$RUST_SDK_ROOT/rustup/toolchains/initos-x86_64-unknown-linux-gnu"
if [[ -e "$initos_tc" && ! -L "$initos_tc" ]]; then
    echo "Keeping existing Rust toolchain directory: $initos_tc"
else
    ln -sfn "$SSH_MESH_DEV/nix/initos-rust-sdk" "$initos_tc"
fi

printf 'export DEV_ROOT=${DEV_ROOT:-%q}\n' "$DEV_ROOT" > "$REPO/target/setup-env.sh"

(
    cd "$REPO"
    unset CARGO_TARGET_DIR SSH_MESH_DEV RUST_SDK_ROOT INITOS_NIX_PROFILE NIX_PROFILE INITOS_INPUTS
    . ./env.sh
    cargo fetch --offline 2>/dev/null || CARGO_NET_OFFLINE=false cargo fetch
)
echo "Ready. Source ./env.sh then run ./scripts/build.sh or tests (SDKs: $DEV_ROOT)."

#!/usr/bin/env bash
# Builds unsigned boot artifacts for developers and Nix derivations.
# Kept as the shared iterative build/staging entrypoint for binaries and boot images.
#
# Output layout (under $out/artifacts/):
#   boot/EFI/BOOT/  — initrd.img, initrd-dev.img, initos.EFI (unsigned, will be moved to BOOTX84.EFI and signed)
#   img/            — initos.erofs
#   bin/            — initos binary, sidecar scripts
#
# Environment variables for Nix integration:
#   INITOS_BIN    — path to pre-built initos binary
#   INITOS_INITRD_BIN — fixed-entry boot ELF (installed directly as /init)
#   INITOS_LOGIN_BIN  — post-mount authenticated console ELF
#   EFI_BIN       — path to pre-built efi.efi binary
#   USE_BUSYBOX   — path to static busybox binary (sidecar + dev initrd only)
#   BASH_BIN      — path to static bash binary (sidecar only)
#   BWRAP_BIN     — path to static bwrap binary (sidecar only)
#   KERNEL_BZIMAGE — path to a kernel bzImage
#   KERNEL_DIR     — directory containing bzImage
# For sidecar and tool packaging, also supply NIX_COMPOSEFS_PKG (and OCI_RUNTIME_PKG for build_bin).
# Auto-sources rust-dev and initos-dev from $OPT when build tools are not already on PATH.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

src=${src:-${PROJECT_ROOT}}
if [[ ! "$src" =~ ^/ ]]; then
    src="$(pwd)/$src"
fi
out=${out:-${src}/target}
if [[ ! "$out" =~ ^/ ]]; then
    out="$(pwd)/$out"
fi

PROFILE="release"
MUSL_TARGET="x86_64-unknown-linux-musl"
TMPDIR="${TMPDIR:-${out}/tmp}"
mkdir -p "${TMPDIR}"

export src out

ARTIFACTS="${out}/artifacts"

if [[ -z ${OPT:-} ]]; then
    [[ -d ${HOME:-}/opt ]] && OPT="$HOME/opt" || OPT=/opt
fi

use_env() {
    local env=$1 ref=$2 check=${3:-}
    [[ -n $check ]] && command -v "$check" >/dev/null 2>&1 && return 0
    [[ -r "$OPT/$env/bin/activate" ]] && { . "$OPT/$env/bin/activate"; return 0; }
    printf 'Missing %s. Setup:\n  nix build %s -o %s/%s\n' "$env" "$ref" "$OPT" "$env" >&2
    return 1
}

build() {
    use_env rust-dev "github:costinm/ssh-mesh?dir=devenv#rust-dev" cargo
    (cd "${src}" && cargo build --release --target "${MUSL_TARGET}" --bin initos --bin initos-initrd --bin initos-login)
}

efi() {
    use_env rust-dev "github:costinm/ssh-mesh?dir=devenv#rust-dev" cargo
    (cd "${src}" && cargo build --release --target x86_64-unknown-uefi --bin efi)
}


_verify_static_bin() {
    local path="$1" label="${2:-$1}" headers
    headers=$(readelf -lW -dW "$path") || return 1
    if grep -Eq 'INTERP|[(]NEEDED[)]' <<< "$headers"; then
        echo "ERROR: ${label} is dynamically linked; must be static (no interpreter or shared libraries)" >&2
        return 1
    fi
}

_stage_bin_dir() {
    local src_dir="$1" dest_dir="$2" label="$3" src_f dest_f
    mkdir -p "$dest_dir"
    for src_f in "$src_dir"/*; do
        [ -f "$src_f" ] || continue
        dest_f="$dest_dir/$(basename "$src_f")"
        cp -L --remove-destination "$src_f" "$dest_f" || return 1
        if readelf -h "$dest_f" >/dev/null 2>&1; then
            _verify_static_bin "$dest_f" "$label $(basename "$src_f")" || {
                rm -f "$dest_f"
                return 1
            }
        elif [ "$(head -c 2 "$dest_f")" = '#!' ] && head -n 1 "$dest_f" | grep -q '/nix/store/'; then
            echo "ERROR: ${label} script $(basename "$src_f") has /nix/store shebang" >&2
            rm -f "$dest_f"
            return 1
        fi
    done
    chmod 755 "$dest_dir"/*
}

# Stage the optional mesh packages supplied by the caller.
_stage_mesh_stack() {
    local staging_dir="$1" f
    if { [ -n "${MESH_PKG:-}" ] && [ -d "${MESH_PKG}/bin" ]; } ||
       { [ -n "${DMESH_PKG:-}" ] && [ -d "${DMESH_PKG}/bin" ]; }; then
        command -v readelf >/dev/null 2>&1 || {
            echo "ERROR: readelf is required to verify static mesh binaries" >&2
            return 1
        }
    fi
    if [ -n "${MESH_PKG:-}" ] && [ -d "${MESH_PKG}/bin" ]; then
        _stage_bin_dir "${MESH_PKG}/bin" "${staging_dir}/opt/ssh-mesh/bin" "ssh-mesh" || return 1
        if [ -d "${MESH_PKG}/share/mesh-init/defaults" ]; then
            mkdir -p "${staging_dir}/opt/ssh-mesh/share/mesh-init/defaults"
            cp -r "${MESH_PKG}"/share/mesh-init/defaults/. "${staging_dir}"/opt/ssh-mesh/share/mesh-init/defaults/
        fi
        if [ -d "${MESH_PKG}/share/mesh/schemas" ]; then
            mkdir -p "${staging_dir}/opt/ssh-mesh/share/mesh"
            cp -rL "${MESH_PKG}/share/mesh/schemas" "${staging_dir}/opt/ssh-mesh/share/mesh/"
        fi
        if [ -d "${MESH_PKG}/etc" ]; then
            mkdir -p "${staging_dir}/opt/ssh-mesh/etc"
            cp -rL "${MESH_PKG}/etc/." "${staging_dir}/opt/ssh-mesh/etc/"
        fi
        # Retain the old lookup location for existing local callers.
        rm -rf "${staging_dir}/opt/ssh-mesh/defaults"
        ln -s share/mesh-init/defaults "${staging_dir}/opt/ssh-mesh/defaults"
        # Compatibility fallback while locked ssh-mesh predates bundled cfs/nix-cfs/cfs-oci.
        if [ ! -x "${staging_dir}/opt/ssh-mesh/bin/cfs" ] && [ -n "${NIX_COMPOSEFS_PKG:-}" ]; then
            _stage_nix_composefs "${staging_dir}/opt/ssh-mesh/bin" || return 1
        fi
        # Keep the staging tree removable on the next build.
        chmod -R u+w "${staging_dir}"/opt/ssh-mesh
    fi
    if [ -n "${DMESH_PKG:-}" ] && [ -d "${DMESH_PKG}/bin" ]; then
        for f in lmesh mesh-tun wpa_supplicant wpa_cli; do
            [ -x "${DMESH_PKG}/bin/${f}" ] || {
                echo "ERROR: dmesh package missing $f" >&2
                return 1
            }
        done
        _stage_bin_dir "${DMESH_PKG}/bin" "${staging_dir}/opt/dmesh/bin" "dmesh" || return 1
        mkdir -p "${staging_dir}/opt/dmesh/etc"
        mkdir -p "${staging_dir}/opt/dmesh/share/mesh"
        cp -rL "${DMESH_PKG}/share/mesh/schemas" "${staging_dir}/opt/dmesh/share/mesh/"
        if [ -d "${DMESH_PKG}/etc/mesh-init" ]; then
            cp -rL "${DMESH_PKG}/etc/mesh-init" "${staging_dir}/opt/dmesh/etc/"
        fi
        ln -sfn ../share/mesh/schemas "${staging_dir}/opt/dmesh/etc/schemas"
        chmod -R u+w "${staging_dir}/opt/dmesh"
    fi
}

# The pinned input builds OpenSSL-free static musl binaries (cfs, nix-cfs,
# and optional cfs-oci; or older nix-cfs + cfs-sync / legacy nix-composefs + composefs-sync).
# Explicit paths let the Nix or local signer stage them without nested nix builds.
_stage_nix_composefs() {
    local dest="${1:?Usage: _stage_nix_composefs <bin-dir>}"
    local output="${NIX_COMPOSEFS_PKG:-}" headers tool
    local -a tools=()
    local compat_links=0
    if [ -z "${output}" ]; then
        echo "ERROR: set NIX_COMPOSEFS_PKG" >&2
        return 1
    fi
    if [ -x "${output}/bin/cfs" ] && [ -x "${output}/bin/nix-cfs" ]; then
        tools=(cfs nix-cfs)
        if [ -x "${output}/bin/cfs-oci" ]; then
            tools+=(cfs-oci)
        fi
    elif [ -x "${output}/bin/nix-cfs" ] && [ -x "${output}/bin/cfs-sync" ]; then
        tools=(nix-cfs cfs-sync)
        if [ -x "${output}/bin/cfs-oci" ]; then
            tools+=(cfs-oci)
        fi
        compat_links=1
    else
        tools=(nix-composefs composefs-sync)
    fi
    for tool in "${tools[@]}"; do
        [ -x "${output}/bin/$tool" ] || {
            echo "ERROR: ${output} is missing $tool" >&2
            return 1
        }
        headers=$(readelf -lW -dW "${output}/bin/$tool") || return 1
        if grep -Eq 'INTERP|[(]NEEDED[)]' <<< "${headers}"; then
            echo "ERROR: $tool must be static (no interpreter or shared libraries)" >&2
            return 1
        fi
    done
    mkdir -p "${dest}"
    for tool in "${tools[@]}"; do
        cp -L --remove-destination "${output}/bin/${tool}" "${dest}/${tool}"
        chmod 755 "${dest}/${tool}"
    done
    if [ "${compat_links}" -eq 1 ]; then
        ln -sf nix-cfs "${dest}/nix-composefs"
        ln -sf cfs-sync "${dest}/composefs-sync"
    fi
}

# Ship the same standalone shell, applets and OCI dependencies in loose
# artifacts and the verified root. Never copy Nix wrappers into either tree.
_stage_oci_runtime() {
    [ "${INITOS_NO_OCI_TOOLS:-0}" != 1 ] || return 0
    local dest="$1" runtime="${OCI_RUNTIME_PKG:-}"
    [ -x "$runtime/bin/bash" ] && [ -x "$runtime/bin/initos-oci" ] || {
        echo "ERROR: portable OCI runtime missing; set OCI_RUNTIME_PKG" >&2
        return 1
    }
    mkdir -p "$dest"
    cp -a --remove-destination "$runtime/bin/." "$dest/"
    chmod u+w "$dest"
}

# Optional for standalone staging; the Nix signer supplies BASH_BIN.
_stage_bash() {
    local root="$1" bin="${BASH_BIN:-}" headers
    if [ -z "$bin" ]; then
        rm -f "$root/opt/initos/bin/bash" || return 1
        if [ "$(readlink "$root/usr/bin/bash" 2>/dev/null || true)" = /opt/initos/bin/bash ]; then
            rm -f "$root/usr/bin/bash" || return 1
        fi
        return 0
    fi
    if [ ! -f "$bin" ] || [ ! -x "$bin" ]; then
        echo "ERROR: BASH_BIN must point to an executable bash" >&2
        return 1
    fi
    headers=$(readelf -lW -dW "$bin") || return 1
    if grep -Eq 'INTERP|[(]NEEDED[)]' <<< "$headers"; then
        echo "ERROR: bash must be static (no interpreter or shared libraries)" >&2
        return 1
    fi
    install -m755 "$bin" "$root/opt/initos/bin/bash" || return 1
    if [ ! -e "$root/usr/bin/bash" ] && [ ! -L "$root/usr/bin/bash" ]; then
        ln -s /opt/initos/bin/bash "$root/usr/bin/bash" || return 1
    fi
}

# Optional for standalone staging; the Nix signer supplies BWRAP_BIN.
_stage_bwrap() {
    local root="$1" bin="${BWRAP_BIN:-}" headers
    if [ -z "$bin" ]; then
        rm -f "$root/opt/initos/bin/bwrap" || return 1
        if [ "$(readlink "$root/usr/bin/bwrap" 2>/dev/null || true)" = /opt/initos/bin/bwrap ]; then
            rm -f "$root/usr/bin/bwrap" || return 1
        fi
        return 0
    fi
    if [ ! -f "$bin" ] || [ ! -x "$bin" ]; then
        echo "ERROR: BWRAP_BIN must point to an executable bwrap" >&2
        return 1
    fi
    headers=$(readelf -lW -dW "$bin") || return 1
    if grep -Eq 'INTERP|[(]NEEDED[)]' <<< "$headers"; then
        echo "ERROR: bwrap must be static (no interpreter or shared libraries)" >&2
        return 1
    fi
    install -m755 "$bin" "$root/opt/initos/bin/bwrap" || return 1
    if [ ! -e "$root/usr/bin/bwrap" ] && [ ! -L "$root/usr/bin/bwrap" ]; then
        ln -s /opt/initos/bin/bwrap "$root/usr/bin/bwrap" || return 1
    fi
}

# Shared filesystem layout for the initrd and signed sidecar.
# $2: "no-busybox" skips the BusyBox payload and applet symlinks. The
# production initrd uses it; the sidecar and the dev initrd keep BusyBox.
_stage_base() (
    local root=$1 no_busybox=${2:-} busybox applet applets
    if [ -z "$no_busybox" ]; then
        busybox=${USE_BUSYBOX:?set USE_BUSYBOX to a static BusyBox binary}
    fi
    mkdir -p "$root"
    cd "$root"
    mkdir -p dev/shm proc sys sysroot home mnt media/{cdrom,usb} run etc tmp \
        x data z a nix src initos boot/efi var/{cache,log} \
        opt/{initos,busybox}/bin usr/{bin,sbin,lib,lib64} usr/lib/{modules,firmware}
    ln -s /usr/bin bin
    ln -s /usr/sbin sbin
    ln -s /usr/lib lib
    ln -s /usr/lib64 lib64
    if [ -z "$no_busybox" ]; then
        install -m755 "$busybox" opt/busybox/bin/busybox || return 1
        applets=$(opt/busybox/bin/busybox --list) || return 1
        for applet in $applets; do
            if [ "$applet" != busybox ]; then
                # Relative symlink works both at /opt/busybox/bin and when the sidecar is mounted at /mnt/initos.
                ln -s busybox "opt/busybox/bin/$applet"
            fi
            ln -s "/opt/busybox/bin/$applet" "usr/bin/$applet"
        done
    fi
    install -m755 "${INITOS_BIN:-$src/target/$MUSL_TARGET/$PROFILE/initos}" opt/initos/bin/initos
)

_stage_boot_units() {
    local root=$1 units="$src/sidecar/lib/systemd"
    mkdir -p "$root/opt/initos/lib/systemd/system"
    cp "$units"/system/* "$root/opt/initos/lib/systemd/system/"
}

_stage_sidecar() {
    local root=$1 bin="$1/opt/initos/bin"
    _stage_base "$root"
    cp "$src"/sidecar/bin/* "$bin/"
    install -m755 "${INITOS_LOGIN_BIN:-$src/target/$MUSL_TARGET/$PROFILE/initos-login}" "$bin/initos-login"
    chmod 755 "$bin/"*

    _stage_mesh_stack "$root"
    _stage_boot_units "$root"
    cp -r "$src/sidecar/share" "$root/opt/initos/share"
    chmod -R u+w "$root/opt/initos/share"
    if [ -d "$root/opt/ssh-mesh/share/mesh-init" ]; then
        ln -s ../../../initos/share/mesh-init/defaults "$root/opt/ssh-mesh/share/mesh-init/fallback"
    fi
    _stage_bash "$root"
    _stage_bwrap "$root"
}

_stage_initrd() {
    _stage_base "$1" no-busybox || return 1
    install -m755 "${INITOS_INITRD_BIN:-$src/target/$MUSL_TARGET/$PROFILE/initos-initrd}" "$1/init"
}

# Dev initrd: same as production plus BusyBox for the emergency shell. The
# EFI loader picks initrd-dev.img only when Secure Boot is off.
_stage_initrd_dev() {
    _stage_base "$1" || return 1
    install -m755 "${INITOS_INITRD_BIN:-$src/target/$MUSL_TARGET/$PROFILE/initos-initrd}" "$1/init"
}

# 2. Build the read-only rootfs erofs image.
# Outputs: artifacts/img/initos.erofs
build_initos() {
    STAGING=${out}/staging/initos
    mkdir -p "${ARTIFACTS}/img"

    chmod -R u+w "${STAGING}" 2>/dev/null || true
    rm -rf "${STAGING}"
    _stage_sidecar "${STAGING}"

    mkfs.erofs --all-root --force-uid=0 -T0 -zlz4 "${ARTIFACTS}/img/initos.erofs" "${STAGING}"

    echo "  Created: ${ARTIFACTS}/img/initos.erofs ($(du -h "${ARTIFACTS}/img/initos.erofs" | cut -f1))"
}

# 3. initrd images - using initos layout and cpio
# Outputs: artifacts/boot/EFI/BOOT/initrd.img (production, no BusyBox)
#          artifacts/boot/EFI/BOOT/initrd-dev.img (BusyBox emergency shell)
build_initrd() {
    local boot_path="${ARTIFACTS}/boot"
    mkdir -p "${boot_path}/EFI/BOOT"

    # Always clean and rebuild staging to avoid stale files
    chmod -R u+w "${out}/staging/initrd" "${out}/staging/initrd-dev" 2>/dev/null || true
    rm -rf "${out}/staging/initrd" "${out}/staging/initrd-dev"

    _stage_initrd "${out}/staging/initrd" || return 1
    (cd "${out}/staging/initrd" && find . | \
      sort | cpio --quiet --renumber-inodes -o -H newc | gzip \
        > "${boot_path}/EFI/BOOT/initrd.img" ) || return 1

    _stage_initrd_dev "${out}/staging/initrd-dev" || return 1
    (cd "${out}/staging/initrd-dev" && find . | \
      sort | cpio --quiet --renumber-inodes -o -H newc | gzip \
        > "${boot_path}/EFI/BOOT/initrd-dev.img" ) || return 1
}

# 3.1 Build standard boot directory layout under artifacts/boot
build_boot() {
    build_initrd

    local boot_path="${ARTIFACTS}/boot"
    mkdir -p "${boot_path}/EFI/BOOT"

    # Copy custom loader as initos.EFI - unsigned
    # Stale destinations from Nix store copies are read-only regular files;
    # cp cannot replace them.  Drop them first so rebuilds never stall.
    rm -f "${boot_path}/EFI/BOOT/initos.EFI"
    cp "${EFI_BIN:-$src/target/x86_64-unknown-uefi/$PROFILE/efi.efi}" "${boot_path}/EFI/BOOT/initos.EFI"

    local kernel_bzimage=${KERNEL_BZIMAGE:-${KERNEL_DIR:+$KERNEL_DIR/bzImage}}
    rm -f "${boot_path}/EFI/BOOT/bzImage"
    cp "${kernel_bzimage:?set KERNEL_BZIMAGE or KERNEL_DIR}" "${boot_path}/EFI/BOOT/bzImage"
}

# 3.2 Copy sidecar scripts and initos binary to artifacts/bin
build_bin() {
    mkdir -p "${ARTIFACTS}/bin" "${ARTIFACTS}/lib/systemd/system"
    chmod -R u+w "${ARTIFACTS}/bin" "${ARTIFACTS}/lib/systemd/system" "${ARTIFACTS}/share" 2>/dev/null || true
    rm -f "${ARTIFACTS}/bin/initos-systemd-oneshot"
    cp --remove-destination "${src}"/sidecar/bin/* "${ARTIFACTS}/bin/"
    cp --remove-destination "${src}"/sidecar/lib/systemd/system/* "${ARTIFACTS}/lib/systemd/system/"
    mkdir -p "${ARTIFACTS}/share"
    cp -r --remove-destination "${src}/sidecar/share/." "${ARTIFACTS}/share/"
    chmod -R u+w "${ARTIFACTS}/share"
    cp --remove-destination "${INITOS_BIN:-$src/target/$MUSL_TARGET/$PROFILE/initos}" "${ARTIFACTS}/bin/initos"
    install -m755 "${INITOS_LOGIN_BIN:-$src/target/$MUSL_TARGET/$PROFILE/initos-login}" "${ARTIFACTS}/bin/initos-login" || return 1
    _stage_nix_composefs "${ARTIFACTS}/bin"
    _stage_oci_runtime "${ARTIFACTS}/bin"
    chmod 755 "${ARTIFACTS}/bin/"*
}

# Remove incremental packaging outputs only; retain signed releases and caches.
# Signing keys belong outside the disposable output tree (see docs/1-sign.md).
clean() {
    chmod -R u+w "${out}/artifacts" "${out}/staging" "${out}/qemu" "${out}/disks" "${out}/test_efi" "${out}/nix-qemu" 2>/dev/null || true
    rm -rf -- "${out}/artifacts" "${out}/staging" "${out}/qemu" "${out}/disks" "${out}/test_efi" "${out}/nix-qemu"
}

if [[ "${BASH_SOURCE[0]}" != "$0" ]]; then
    return
fi

cd "${src}"
[[ $# -gt 0 ]] || set -- build
case "$1" in
    build|efi|clean) "$@" ;;
    build_initos|build_initrd|build_boot|build_bin)
        if ! command -v mkfs.erofs >/dev/null 2>&1 || [[ -z "${USE_BUSYBOX:-}" ]]; then
            use_env initos-dev "path:devenv#initos-dev"
        fi
        "$@"
        ;;
    --help|-h) echo 'Usage: scripts/build.sh [build|efi|build_initos|build_initrd|build_boot|build_bin|clean]' ;;
    *) echo 'Usage: scripts/build.sh [build|efi|build_initos|build_initrd|build_boot|build_bin|clean]' >&2; exit 2 ;;
esac

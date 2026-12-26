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
#   KERNEL_BZIMAGE — path to a kernel bzImage
#   KERNEL_DIR     — directory containing bzImage
# For sidecar and tool packaging, also supply COMPOSEFS_TOOLS_PKG,
# CFSCTL_PKG, NIX_COMPOSEFS_PKG and OCI_RUNTIME_PKG.
# Build tools must already be on PATH.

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

# 1. Rust binaries: EFI loader and the helper binary.
# May run directly in a dev container.
build_rust() {
    (
        cd "${src}"
        cargo build --release --target "${MUSL_TARGET}" --bin initos --bin initos-initrd --bin initos-login
        cargo build --release --target x86_64-unknown-uefi --bin efi
    )
}


# Stage the optional mesh packages supplied by the caller.
_stage_mesh_stack() {
    local staging_dir="$1" f
    if [ -n "${MESH_PKG:-}" ] && [ -d "${MESH_PKG}/bin" ]; then
        mkdir -p "${staging_dir}"/opt/ssh-mesh/bin "${staging_dir}"/opt/ssh-mesh/share/mesh-init/defaults
        for f in mesh-init ssh-mesh mesh meshkeys mesh9p h2t mesh-schema mesh-api-gen sftp-server ssh-config; do
            [ -f "${MESH_PKG}/bin/${f}" ] && cp "${MESH_PKG}/bin/${f}" "${staging_dir}"/opt/ssh-mesh/bin/
        done
        chmod 755 "${staging_dir}"/opt/ssh-mesh/bin/*
        cp -r "${MESH_PKG}"/share/mesh-init/defaults/. "${staging_dir}"/opt/ssh-mesh/share/mesh-init/defaults/
        if [ -d "${MESH_PKG}/share/mesh/schemas" ]; then
            mkdir -p "${staging_dir}/opt/ssh-mesh/share/mesh"
            cp -rL "${MESH_PKG}/share/mesh/schemas" "${staging_dir}/opt/ssh-mesh/share/mesh/"
        fi
        if [ -d "${MESH_PKG}/opt" ]; then
            cp -rL "${MESH_PKG}/opt/." "${staging_dir}/opt/"
        fi
        # Retain the old lookup location for existing local callers.
        rm -rf "${staging_dir}/opt/ssh-mesh/defaults"
        ln -s share/mesh-init/defaults "${staging_dir}/opt/ssh-mesh/defaults"
        # Keep the staging tree removable on the next build.
        chmod -R u+w "${staging_dir}"/opt/ssh-mesh
    fi
    if [ -n "${DMESH_PKG:-}" ] && [ -d "${DMESH_PKG}/bin" ]; then
        local headers
        command -v readelf >/dev/null 2>&1 || {
            echo "ERROR: readelf is required to verify static dmesh binaries" >&2
            return 1
        }
        mkdir -p "${staging_dir}"/opt/dmesh/bin
        for f in lmesh mesh-tun wpa_supplicant wpa_cli; do
            [ -x "${DMESH_PKG}/bin/${f}" ] || {
                echo "ERROR: dmesh package missing $f" >&2
                return 1
            }
            # No loader exists in this root: never hide a packaging error
            # by silently omitting an automatically acquired runtime app.
            headers=$(readelf -lW -dW "${DMESH_PKG}/bin/${f}") || return 1
            if grep -Eq 'INTERP|[(]NEEDED[)]' <<< "${headers}"; then
                echo "ERROR: ${DMESH_PKG}/bin/${f} is dynamically linked; dmesh must ship musl static-pie" >&2
                exit 1
            fi
            cp -L "${DMESH_PKG}/bin/${f}" "${staging_dir}"/opt/dmesh/bin/
        done
        chmod 755 "${staging_dir}"/opt/dmesh/bin/*
        mkdir -p "${staging_dir}/opt/dmesh/etc"
        mkdir -p "${staging_dir}/opt/dmesh/share/mesh"
        cp -rL "${DMESH_PKG}/share/mesh/schemas" "${staging_dir}/opt/dmesh/share/mesh/"
        ln -s ../share/mesh/schemas "${staging_dir}/opt/dmesh/etc/schemas"
        chmod -R u+w "${staging_dir}/opt/dmesh"
    fi
}

# Required host CAS tools belong in both the sidecar and artifacts/bin.
# Never reuse a stale artifact or silently produce an incomplete sidecar.
_stage_composefs_tools() {
    local dest="${1:?Usage: _stage_composefs_tools <bin-dir>}"
    local pkg tools tool output headers
    command -v readelf >/dev/null 2>&1 || {
        echo "ERROR: readelf is required to verify static composefs tools" >&2
        return 1
    }
    mkdir -p "${dest}"
    for pkg in composefsTools cfsctl; do
        case "${pkg}" in
            composefsTools) tools="composefs-info mount.composefs"; output="${COMPOSEFS_TOOLS_PKG:-}" ;;
            cfsctl) tools="cfsctl"; output="${CFSCTL_PKG:-}" ;;
        esac
        if [ -z "${output}" ]; then
            echo "ERROR: set COMPOSEFS_TOOLS_PKG and CFSCTL_PKG" >&2
            return 1
        fi
        for tool in ${tools}; do
            [ -x "${output}/bin/${tool}" ] || {
                echo "ERROR: ${pkg} is missing required tool ${tool}" >&2
                return 1
            }
            headers=$(readelf -lW -dW "${output}/bin/${tool}") || return 1
            if grep -Eq 'INTERP|[(]NEEDED[)]' <<< "${headers}"; then
                echo "ERROR: ${tool} must be static (no interpreter or shared libraries)" >&2
                return 1
            fi
            cp -L --remove-destination "${output}/bin/${tool}" "${dest}/${tool}"
            chmod 755 "${dest}/${tool}"
        done
    done
    # cfsctl's multicall entry point implements the tested C-compatible
    # mkcomposefs CLI. Keep C inspection/mount helpers until separately tested.
    ln -sf cfsctl "${dest}/mkcomposefs"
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

# Optional for standalone staging; the Nix signer supplies BWRAP_BIN.
_stage_bwrap() {
    local root="$1" bin="${BWRAP_BIN:-}" headers
    if [ -z "$bin" ]; then
        rm -f "$root/opt/initos/bin/bwrap" || return 1
        if [ "$(readlink "$root/usr/bin/bwrap")" = /opt/initos/bin/bwrap ]; then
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
    _stage_composefs_tools "$bin"
    _stage_nix_composefs "$bin"
    _stage_oci_runtime "$bin"
    _stage_bwrap "$root"
    if [ -x "$bin/bash" ] && [ ! -e "$root/usr/bin/bash" ] && [ ! -L "$root/usr/bin/bash" ]; then
        ln -s /opt/initos/bin/bash "$root/usr/bin/bash"
    fi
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
    _stage_composefs_tools "${ARTIFACTS}/bin"
    _stage_nix_composefs "${ARTIFACTS}/bin"
    _stage_oci_runtime "${ARTIFACTS}/bin"
    chmod 755 "${ARTIFACTS}/bin/"*
}

deps() {
    echo "Activate initos-dev (nix build path:devenv#initos-dev -o ~/opt/initos-dev && . ~/opt/initos-dev/bin/activate)" >&2
    exit 2
}

# Remove incremental packaging outputs only; retain signed releases and caches.
# Signing keys belong outside the disposable output tree (see docs/1-sign.md).
clean() {
    chmod -R u+w "${out}/artifacts" "${out}/staging" "${out}/qemu" "${out}/disks" "${out}/test_efi" "${out}/nix-qemu" 2>/dev/null || true
    rm -rf -- "${out}/artifacts" "${out}/staging" "${out}/qemu" "${out}/disks" "${out}/test_efi" "${out}/nix-qemu"
}

help() {
    cat <<'EOF'
Usage: scripts/build.sh [FUNCTION [ARGS...]]
  clean
      Remove incremental packaging outputs, not signed releases or caches.
      Keep signing keys outside target, in $HOME/.config/initos/signing/<keyid>.
  build_rust | build_initos | build_boot | build_bin
Without arguments: iterative unsigned build.
For QEMU fixtures: bash tests/qemu/lib/build-fixture.sh
To run tests:      ./tests/run.sh [unit|offline|package|qemu-kernel|qemu-e2e|all]
EOF
}

if [[ "${BASH_SOURCE[0]}" != "$0" ]]; then
    return
fi

cd "${src}"
if [[ $# -gt 0 ]]; then
    case "$1" in --help|-h) help ;; *) "$@" ;; esac
else
    build_rust
    build_initos
    build_boot
    build_bin
fi

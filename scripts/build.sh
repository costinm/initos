#!/usr/bin/env bash
#
# build.sh — Build the artifacts using build_NAME:
# - rust 'initos' binary
# - initrd.img - containing the binary
# - initos.erofs - containing the scripts, binary and busybox
# - kernel/modules for host and cloud
#
# Output layout (under $out/artifacts/):
#   boot/EFI/BOOT/  — initrd.img, initos.EFI (unsigned, will be moved to BOOTX84.EFI and signed)
#   img/            — initos.erofs
#   bin/            — initos binary, sidecar scripts
#
# Environment variables for Nix integration:
#   INITOS_BIN    — path to pre-built initos binary
#   INITOS_INITRD_BIN — fixed-entry boot ELF (installed directly as /init)
#   INITOS_LOGIN_BIN  — post-mount authenticated console ELF
#   EFI_BIN       — path to pre-built efi.efi binary
#   USE_BUSYBOX   — path to static busybox binary
#   KERNEL_BZIMAGE — path to a kernel bzImage
#   KERNEL_DIR     — directory containing bzImage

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
TMPDIR="${TMPDIR:-/tmp}"

cd "${src}"
export src out

# Prepend Nix profile tools if available (target/nix/profiles/profile)
# This provides erofs-utils, swtpm, mtools, e2fsprogs, sbsigntool, etc.
if [ -d "${out}/nix/profiles/profile/bin" ]; then
    PATH="${out}/nix/profiles/profile/bin:${PATH}"
fi

PATH=${src}/prebuilt/bin:${src}/sidecar/bin:/sbin:/usr/sbin:$PATH

ARTIFACTS="${out}/artifacts"

# Resolve initos binary: env var > cargo target
_resolve_initos_bin() {
    if [ -n "${INITOS_BIN:-}" ] && [ -f "${INITOS_BIN}" ]; then
        echo "${INITOS_BIN}"
    elif [ -f "${src}/target/${MUSL_TARGET}/${PROFILE}/initos" ]; then
        echo "${src}/target/${MUSL_TARGET}/${PROFILE}/initos"
    else
        echo "ERROR: initos binary not found. Set INITOS_BIN or run build_rust first." >&2
        return 1
    fi
}

# Resolve split binaries: explicit override > sibling of INITOS_BIN > cargo target.
_resolve_runtime_bin() {
    local name="${1:?binary name}" override="${2:-}"
    if [ -n "$override" ]; then
        [ -f "$override" ] || { echo "ERROR: missing $name: $override" >&2; return 1; }
        echo "$override"
    elif [ -n "${INITOS_BIN:-}" ] && [ -f "$(dirname "$INITOS_BIN")/$name" ]; then
        echo "$(dirname "$INITOS_BIN")/$name"
    elif [ -f "${src}/target/${MUSL_TARGET}/${PROFILE}/$name" ]; then
        echo "${src}/target/${MUSL_TARGET}/${PROFILE}/$name"
    else
        echo "ERROR: $name not found; set its binary override or run build_rust." >&2
        return 1
    fi
}

# Resolve EFI binary: env var > cargo target
_resolve_efi_bin() {
    if [ -n "${EFI_BIN:-}" ] && [ -f "${EFI_BIN}" ]; then
        echo "${EFI_BIN}"
    elif [ -f "${src}/target/x86_64-unknown-uefi/${PROFILE}/efi.efi" ]; then
        echo "${src}/target/x86_64-unknown-uefi/${PROFILE}/efi.efi"
    else
        echo "ERROR: efi.efi binary not found. Set EFI_BIN or run build_rust first." >&2
        return 1
    fi
}

# Resolve busybox: env var > static binary in target/nix > system (static preferred)
_resolve_busybox() {
    if [ -n "${USE_BUSYBOX:-}" ] && [ -f "${USE_BUSYBOX}" ]; then
        echo "${USE_BUSYBOX}"
        return 0
    fi

    # Prefer statically linked busybox for initrd
    local busybox_path=""

    # Check target/nix for static busybox
    if [ -f "${out}/nix/busybox-static/bin/busybox" ]; then
        busybox_path="${out}/nix/busybox-static/bin/busybox"
    # Check Nix profile for static busybox
    elif [ -L "${out}/nix/profiles/profile/bin/busybox" ] 2>/dev/null; then
        local linked_target
        linked_target=$(readlink -f "${out}/nix/profiles/profile/bin/busybox" 2>/dev/null || true)
        if [ -n "${linked_target}" ] && file "$linked_target" 2>/dev/null | grep -q "statically linked"; then
            busybox_path="${linked_target}"
        fi
    # Check system busybox for static linking
    elif command -v busybox >/dev/null 2>&1; then
        local sys_busybox
        sys_busybox=$(command -v busybox)
        if file "$sys_busybox" 2>/dev/null | grep -q "statically linked"; then
            busybox_path="$sys_busybox"
        fi
    fi

    if [ -n "${busybox_path}" ]; then
        echo "${busybox_path}"
        return 0
    fi

    # The development profile can contain glibc BusyBox. Acquire the same
    # static runtime the signer uses instead of producing an unbootable root.
    if command -v nix >/dev/null 2>&1; then
        local package
        package=$(nix build --no-link --print-out-paths --impure --expr \
            "let f = builtins.getFlake \"${src}\"; p = import f.inputs.nixpkgs { system = \"x86_64-linux\"; }; in p.pkgsStatic.busybox") || return 1
        echo "$package/bin/busybox"
        return 0
    fi

    echo "ERROR: statically linked busybox not found. Set USE_BUSYBOX or install one via:" >&2
    echo "  nix build nixpkgs#pkgsStatic.busybox --out-link ${out}/nix/busybox-static" >&2
    return 1
}

_resolve_kernel_bzimage() {
    if [ -n "${KERNEL_BZIMAGE:-}" ] && [ -f "${KERNEL_BZIMAGE}" ]; then
        echo "${KERNEL_BZIMAGE}"
        return 0
    fi

    if [ -n "${KERNEL_DIR:-}" ] && [ -f "${KERNEL_DIR}/bzImage" ]; then
        echo "${KERNEL_DIR}/bzImage"
        return 0
    fi

    local candidate
    for candidate in \
        "${out}/opt/kernel-image/bzImage" \
        "${out}/nix/kernel/opt/kernel-image/bzImage" \
        "${out}/img/bzImage" \
        "${out}/linux/arch/x86/boot/bzImage" \
        "${out}/linux/arch/x86_64/boot/bzImage" \
        "${src}/target/nix/profiles/opt/kernel-image/bzImage" \
        "${src}/result-kernel/opt/kernel-image/bzImage" \
        "${src}/result-kernel/bzImage"; do
        if [ -f "${candidate}" ]; then
            echo "${candidate}"
            return 0
        fi
    done

    echo "ERROR: kernel bzImage not found. Run './scripts/build.sh kernel' first, or set KERNEL_BZIMAGE/KERNEL_DIR." >&2
    return 1
}

_resolve_kernel_dir() {
    if [ -n "${KERNEL_DIR:-}" ] && [ -f "${KERNEL_DIR}/bzImage" ]; then
        echo "${KERNEL_DIR}"
        return 0
    fi

    if [ -n "${KERNEL_BZIMAGE:-}" ] && [ -f "${KERNEL_BZIMAGE}" ]; then
        dirname "${KERNEL_BZIMAGE}"
        return 0
    fi

    local candidate
    for candidate in \
        "${out}/opt/kernel-image" \
        "${out}/nix/kernel/opt/kernel-image" \
        "${src}/target/nix/profiles/opt/kernel-image" \
        "${src}/result-kernel/opt/kernel-image" \
        "${src}/result-kernel"; do
        if [ -f "${candidate}/bzImage" ]; then
            echo "${candidate}"
            return 0
        fi
    done

    return 1
}

_resolve_qemu_kernel_release() {
    if [ -n "${INITOS_QEMU_KERNEL_RELEASE:-}" ]; then
        echo "${INITOS_QEMU_KERNEL_RELEASE}"
        return 0
    fi

    local kernel_dir
    if kernel_dir=$(_resolve_kernel_dir); then
        local module_dir
        for module_dir in "${kernel_dir}"/modules-*; do
            if [ -d "${module_dir}" ]; then
                basename "${module_dir}" | sed 's/^modules-//'
                return 0
            fi
        done
    fi

    echo "7.1.3"
}

# 1. Rust binaries: EFI loader and the helper binary.
# May run directly in a dev container.
build_rust() {
    cargo build --release --target "${MUSL_TARGET}" --bin initos --bin initos-initrd --bin initos-login
    cargo build --release --target x86_64-unknown-uefi --bin efi
}


# Stage the optional mesh stack into a root staging dir (called from
# _populate_staging). All binaries must be musl static-pie - this root has
# no loader. Resolution order: explicit MESH_PKG/DMESH_PKG env (nix builds
# set these), then this flake's locked static packages. Without nix (debian
# sidecar container) the whole stack is skipped silently.
_stage_mesh_stack() {
    local staging_dir="$1"
    # Optional mesh stack (flake paths passed via env; the minimal system
    # can boot with mesh-init as PID1 + ssh-mesh server - no systemd).
    # MESH_PKG and DMESH_PKG binaries must be musl static-pie; staging
    # refuses dynamic ones (no loader exists in this root).
    # Without env (plain scripts/build.sh on a nix machine) resolve from
    # the flake; without nix at all (debian sidecar container) skip silently.
    if [ -z "${MESH_PKG:-}" ] && command -v nix >/dev/null 2>&1; then
        MESH_PKG=$(nix build "path:${src}#initosDeps.x86_64-linux.ssh-mesh.packages.x86_64-linux.default" \
            --no-link --print-out-paths 2>/dev/null || true)
    fi
    if [ -z "${DMESH_PKG:-}" ] && command -v nix >/dev/null 2>&1; then
        # The raw upstream input is glibc. Use our musl derivation of the
        # same locked source/vendor tree, also when MESH_PKG was supplied.
        DMESH_PKG=$(nix build "path:${src}#dmeshPkg" --no-link --print-out-paths)
    fi
    if [ -n "${MESH_PKG:-}" ] && [ -d "${MESH_PKG}/bin" ]; then
        mkdir -p "${staging_dir}"/opt/ssh-mesh/bin "${staging_dir}"/opt/ssh-mesh/share/mesh-init/defaults
        for f in mesh-init ssh-mesh mesh meshkeys mesh9p h2t mesh-api-gen sftp-server ssh-config; do
            [ -f "${MESH_PKG}/bin/${f}" ] && cp "${MESH_PKG}/bin/${f}" "${staging_dir}"/opt/ssh-mesh/bin/
        done
        chmod 755 "${staging_dir}"/opt/ssh-mesh/bin/*
        cp -r "${MESH_PKG}"/share/mesh-init/defaults/. "${staging_dir}"/opt/ssh-mesh/share/mesh-init/defaults/
        # Retain the old lookup location for existing local callers.
        rm -rf "${staging_dir}/opt/ssh-mesh/defaults"
        ln -s share/mesh-init/defaults "${staging_dir}/opt/ssh-mesh/defaults"
        # store perms are 0555 dirs / 0444 files; staging trees must stay
        # rm-able by later rebuilds (build_qemu_initos does rm -rf).
        chmod -R u+w "${staging_dir}"/opt/ssh-mesh
    fi
    if [ -n "${DMESH_PKG:-}" ] && [ -d "${DMESH_PKG}/bin" ]; then
        mkdir -p "${staging_dir}"/opt/dmesh/bin
        for f in lmesh mesh-tun; do
            [ -x "${DMESH_PKG}/bin/${f}" ] || {
                echo "ERROR: dmesh package missing $f" >&2
                return 1
            }
            # No loader exists in this root: never hide a packaging error
            # by silently omitting an automatically acquired runtime app.
            if ldd "${DMESH_PKG}/bin/${f}" 2>/dev/null | grep -q " => /"; then
                echo "ERROR: ${DMESH_PKG}/bin/${f} is dynamically linked; dmesh must ship musl static-pie" >&2
                exit 1
            fi
            cp -L "${DMESH_PKG}/bin/${f}" "${staging_dir}"/opt/dmesh/bin/
        done
        chmod 755 "${staging_dir}"/opt/dmesh/bin/*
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
            command -v nix >/dev/null 2>&1 || {
                echo "ERROR: set COMPOSEFS_TOOLS_PKG/CFSCTL_PKG or install nix" >&2
                return 1
            }
            output=$(nix build "path:${src}#${pkg}" --no-link --print-out-paths) || return 1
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

# The pinned input builds nix-composefs for musl with vendored OpenSSL.
# Explicit store paths let the Nix signer stage it without nested nix builds.
_stage_nix_composefs() {
    local dest="${1:?Usage: _stage_nix_composefs <bin-dir>}"
    local output="${NIX_COMPOSEFS_PKG:-}" headers
    if [ -z "${output}" ]; then
        command -v nix >/dev/null 2>&1 || {
            echo "ERROR: set NIX_COMPOSEFS_PKG or install nix to build nix-composefs" >&2
            return 1
        }
        output=$(nix build "path:${src}#nixComposefs" --no-write-lock-file --no-link --print-out-paths) || return 1
    fi
    [ -x "${output}/bin/nix-composefs" ] || {
        echo "ERROR: ${output} is missing nix-composefs" >&2
        return 1
    }
    headers=$(readelf -lW -dW "${output}/bin/nix-composefs") || return 1
    if grep -Eq 'INTERP|[(]NEEDED[)]' <<< "${headers}"; then
        echo "ERROR: nix-composefs must be static (no interpreter or shared libraries)" >&2
        return 1
    fi
    mkdir -p "${dest}"
    cp -L --remove-destination "${output}/bin/nix-composefs" "${dest}/nix-composefs"
    chmod 755 "${dest}/nix-composefs"
}

# Ship the same standalone shell, applets and OCI dependencies in loose
# artifacts and the verified root. Never copy Nix wrappers into either tree.
_stage_oci_runtime() {
    [ "${INITOS_NO_OCI_TOOLS:-0}" != 1 ] || return 0
    local dest="$1" runtime="${OCI_RUNTIME_PKG:-}"
    if [ -z "$runtime" ] && command -v nix >/dev/null 2>&1; then
        runtime=$(nix build "path:${src}#initos-registry-tools" --no-link --print-out-paths) || return 1
    fi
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

# Populate a staging directory with the initos layout.
_populate_staging() {
    local staging_dir="${1:?Usage: _populate_staging <staging_dir>}"
    local layout="${2:-sidecar}"
    local initos_bin
    initos_bin=$(_resolve_initos_bin)
    local busybox
    busybox=$(_resolve_busybox)

    # Base rootfs and busybox in /opt/busybox
    if [ ! -f "${staging_dir}/opt/busybox/bin/busybox" ] || [ -L "${staging_dir}/opt/busybox/bin/busybox" ]; then
        mkdir -p "${staging_dir}"/{dev,dev/shm,proc,sys,sysroot,home,mnt,media/cdrom,media/usb,run,etc,tmp,x,data,z,a,nix,src,initos,boot/efi,var/cache,var/log,opt/initos/bin,opt/busybox/bin,usr/bin,usr/sbin,usr/lib,usr/lib64}
        mkdir -p "${staging_dir}"/usr/lib/modules "${staging_dir}"/usr/lib/firmware

        rm -f "${staging_dir}/opt/busybox/bin/busybox"
        cp "${busybox}" "${staging_dir}/opt/busybox/bin/busybox"
        chmod 755 "${staging_dir}/opt/busybox/bin/busybox"

        (
            cd "${staging_dir}"
            ln -sf /usr/bin bin
            ln -sf /usr/sbin sbin
            ln -sf /usr/lib lib
            ln -sf /usr/lib64 lib64
        )
        (
            cd "${staging_dir}/opt/busybox/bin"
            for applet in $(./busybox --list); do
                [ "${applet}" = busybox ] && continue
                ln -sf /opt/busybox/bin/busybox "$applet"
            done
        )
    fi

    # Delegated SSH terminals intentionally construct a standard system PATH
    # rather than accepting the caller's PATH. Expose bundled applets there in
    # the minimal signed root too; never replace a distro/tool-provided entry.
    for applet in $("${busybox}" --list); do
        if [ ! -e "${staging_dir}/usr/bin/$applet" ] && [ ! -L "${staging_dir}/usr/bin/$applet" ]; then
            ln -s "/opt/busybox/bin/$applet" "${staging_dir}/usr/bin/$applet"
        fi
    done

    # Early boot uses the static Rust binary for verification, TPM, fscrypt
    # and mounts (including modules). Keep busybox and the dev-only recovery
    # scripts, but load distribution/mesh/CAS tools from signed initos.erofs
    # after verification, rather than duplicating the whole sidecar on ESP.
    cp "${initos_bin}" "${staging_dir}/opt/initos/bin/initos"
    chmod 755 "${staging_dir}/opt/initos/bin/initos"
    if [ "${layout}" = initrd ]; then
        # The dev fallback below still invokes initos-init, whose legacy
        # unlock flow needs CLI decrypt/unseal/fscrypt. Retain the CLI until
        # that flow is retired; normal Rust boot never self-execs it.
        local initrd_bin
        initrd_bin=$(_resolve_runtime_bin initos-initrd "${INITOS_INITRD_BIN:-}") || return 1
        rm -f "${staging_dir}/init"
        install -m755 "$initrd_bin" "${staging_dir}/init" || return 1
        cp "${src}"/sidecar/bin/initos-init{,rd} "${staging_dir}/opt/initos/bin/"
        chmod 755 "${staging_dir}"/opt/initos/bin/initos-init*
        return
    fi

    # Remove the retired installer name when reusing an iterative staging tree.
    rm -f "${staging_dir}/opt/initos/bin/initos-usb-install"
    # The VMM now lives in vm.erofs, including for reused staging trees.
    rm -f "${staging_dir}/opt/initos/bin/cloud-hypervisor"
    if [ "$(readlink "${staging_dir}/usr/bin/cloud-hypervisor")" = /opt/initos/bin/cloud-hypervisor ]; then
        rm -f "${staging_dir}/usr/bin/cloud-hypervisor"
    fi
    cp "${src}"/sidecar/bin/* "${staging_dir}"/opt/initos/bin/
    local login_bin
    login_bin=$(_resolve_runtime_bin initos-login "${INITOS_LOGIN_BIN:-}") || return 1
    install -m755 "$login_bin" "${staging_dir}/opt/initos/bin/initos-login" || return 1
    # VM PID 1: the sidecar is the VM rootfs (root=/dev/vda), so the VM init
    # ships in it (source of truth stays under vm/, next to the VM kernel).
    cp "${src}/vm/bin/initos-init-vm" "${staging_dir}"/opt/initos/bin/
    chmod 755 "${staging_dir}"/opt/initos/bin/*

    _stage_mesh_stack "${staging_dir}"

    # Checked-in boot units, laid out like the nix package they mirror
    # (lib/systemd/system). The sidecar erofs is mounted at /mnt/initos on
    # every boot and its /opt subtrees are bound into distro roots that
    # don't provide their own (src/boot.rs mount_sidecar) - so a Debian
    # host sees the unit at /opt/initos/lib/systemd/system/ and enables it
    # with a symlink into /etc/systemd/system/sysinit.target.wants/; NixOS
    # ships the same tree through the initos-sidecar package instead.
    mkdir -p "${staging_dir}"/opt/initos/lib/systemd/system
    cp "${src}"/sidecar/lib/systemd/system/* "${staging_dir}"/opt/initos/lib/systemd/system/
    sh "${src}/sidecar/bin/initos-mesh-units" "${staging_dir}"
    mkdir -p "${staging_dir}/opt/initos/share"
    cp -r "${src}/sidecar/share/." "${staging_dir}/opt/initos/share/"
    chmod -R u+w "${staging_dir}/opt/initos/share"

    _stage_composefs_tools "${staging_dir}/opt/initos/bin"
    _stage_nix_composefs "${staging_dir}/opt/initos/bin"
    _stage_oci_runtime "${staging_dir}/opt/initos/bin"
    _stage_bwrap "${staging_dir}" || return 1
    if [ -x "${staging_dir}/opt/initos/bin/bash" ] && [ ! -e "${staging_dir}/usr/bin/bash" ]; then
        ln -s /opt/initos/bin/bash "${staging_dir}/usr/bin/bash"
    fi

}

# 2. Build the read-only rootfs erofs image.
# Outputs: artifacts/img/initos.erofs
build_initos() {
    STAGING=${out}/staging/initos
    mkdir -p "${ARTIFACTS}/img"

    _populate_staging "${STAGING}" || return 1

    mkfs.erofs --all-root --force-uid=0 -T0 -zlz4 "${ARTIFACTS}/img/initos.erofs" "${STAGING}"

    echo "  Created: ${ARTIFACTS}/img/initos.erofs ($(du -h "${ARTIFACTS}/img/initos.erofs" | cut -f1))"
}

build_qemu_initos() {
    STAGING=${out}/staging/initos-qemu
    mkdir -p "${ARTIFACTS}/img"
    rm -rf "${STAGING}"

    _populate_staging "${STAGING}" || return 1
    cp "${STAGING}/opt/initos/bin/initos-init" "${STAGING}/opt/initos/bin/initos-init-base"
    cp "${src}/sidecar/bin/initos-init-qemu" "${STAGING}/opt/initos/bin/initos-init"
    chmod 755 "${STAGING}/opt/initos/bin/initos-init"
    chmod 755 "${STAGING}/opt/initos/bin/initos-init-base"

    mkfs.erofs --all-root --force-uid=0 -T0 -zlz4 "${ARTIFACTS}/img/initos.erofs" "${STAGING}"

    echo "  Created QEMU test rootfs: ${ARTIFACTS}/img/initos.erofs ($(du -h "${ARTIFACTS}/img/initos.erofs" | cut -f1))"
}

# 3. initrd.img - using initos layout and cpio
# Output: artifacts/boot/EFI/BOOT/initrd.img
build_initrd() {
    local boot_path="${ARTIFACTS}/boot"
    mkdir -p "${boot_path}/EFI/BOOT"

    STAGING=${out}/staging/initrd
    # Always clean and rebuild staging for initrd to avoid stale files
    rm -rf "${STAGING}"
    _populate_staging "${STAGING}" initrd

    # /init is the fixed-entry ELF; /opt/initos/bin/initos-initrd remains
    # the distinct, development-only shell fallback.
    if [ "${INITOS_BUILD_TEST_PROVISION:-0}" = 1 ]; then
        # Non-secret test fixture, never copied to production initrd by default.
        mkdir -p "${STAGING}/etc"
        printf '%s\n' 'initos-qemu-recovery-fixture' > "${STAGING}/etc/initos-test-password"
    fi

    (cd "${STAGING}" && find . | \
      sort | cpio --quiet --renumber-inodes -o -H newc | gzip \
        > "${boot_path}/EFI/BOOT/initrd.img" )
}

# 3.1 Build standard boot directory layout under artifacts/boot
build_boot() {
    build_initrd

    local boot_path="${ARTIFACTS}/boot"
    mkdir -p "${boot_path}/EFI/BOOT"

    # Copy custom loader as initos.EFI - unsigned
    local efi_bin
    efi_bin=$(_resolve_efi_bin)
    # Stale destinations from Nix store copies are read-only regular files;
    # cp cannot replace them.  Drop them first so rebuilds never stall.
    rm -f "${boot_path}/EFI/BOOT/initos.EFI"
    cp "${efi_bin}" "${boot_path}/EFI/BOOT/initos.EFI"

    local kernel_bzimage
    kernel_bzimage=$(_resolve_kernel_bzimage)
    rm -f "${boot_path}/EFI/BOOT/bzImage"
    cp "${kernel_bzimage}" "${boot_path}/EFI/BOOT/bzImage"
}

# 3.2 Copy sidecar scripts and initos binary to artifacts/bin
build_bin() {
    local initos_bin
    initos_bin=$(_resolve_initos_bin)

    mkdir -p "${ARTIFACTS}/bin" "${ARTIFACTS}/lib/systemd/system"
    cp "${src}"/sidecar/bin/* "${ARTIFACTS}/bin/"
    cp "${src}"/sidecar/lib/systemd/system/* "${ARTIFACTS}/lib/systemd/system/"
    mkdir -p "${ARTIFACTS}/share"
    cp -r "${src}/sidecar/share/." "${ARTIFACTS}/share/"
    cp "${initos_bin}" "${ARTIFACTS}/bin/initos"
    local login_bin
    login_bin=$(_resolve_runtime_bin initos-login "${INITOS_LOGIN_BIN:-}") || return 1
    install -m755 "$login_bin" "${ARTIFACTS}/bin/initos-login" || return 1
    _stage_composefs_tools "${ARTIFACTS}/bin"
    _stage_nix_composefs "${ARTIFACTS}/bin"
    _stage_oci_runtime "${ARTIFACTS}/bin"
    chmod 755 "${ARTIFACTS}/bin/"*
}

# --- Boot functions are now in sidecar/bin/sign.sh ---

# 4. Build a test env for qemu validation.
build_qemu_test() {
    local keys="${src}/prebuilt/testdata/uefi-keys"
    mkdir -p "${out}/disks"

    build_qemu_initos

    SECRETS="${keys}" "${src}/sidecar/bin/sign.sh" image "${ARTIFACTS}/img" "initos.erofs"
    build_qemu_mount_fixtures "${keys}"

    # Build the three boot variants — sign.sh reads from artifacts/
    # "${src}/sidecar/bin/sign.sh" build_boot_limine_unsigned "${ARTIFACTS}/boot" "${out}/disks" "${keys}"
    # "${src}/sidecar/bin/sign.sh" build_boot_limine_signed "${ARTIFACTS}/boot" "${out}/disks" "${keys}"
    "${src}/sidecar/bin/sign.sh" build_boot_initos_signed "${ARTIFACTS}/boot" "${out}/disks" "${keys}"

    build_qemu_state
}

build_qemu_mount_fixtures() {
    local keys="${1:?Usage: build_qemu_mount_fixtures <keys-dir>}"
    local fixture_root="${out}/staging/qemu-mount-fixtures"
    local kernel_release
    kernel_release=$(_resolve_qemu_kernel_release)

    mkdir -p "${ARTIFACTS}/img"
    rm -rf "${fixture_root}"

    mkdir -p "${fixture_root}/firmware/test"
    printf 'initos qemu firmware fixture\n' > "${fixture_root}/firmware/test/fixture.txt"
    # companion file >64B: fixture.txt alone would be inlined by
    # mkcomposefs and the digest store would end up with no objects
    printf 'initos qemu composefs backing object padded past the inline threshold aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n' \
        > "${fixture_root}/firmware/test/fixture_pad.txt"
    mkfs.erofs --all-root --force-uid=0 -T0 -zlz4 \
        "${ARTIFACTS}/img/firmware.erofs" \
        "${fixture_root}/firmware"
    SECRETS="${keys}" "${src}/sidecar/bin/sign.sh" image "${ARTIFACTS}/img" "firmware.erofs"

    mkdir -p "${fixture_root}/modules/kernel"
    printf 'initos qemu modules fixture for %s\n' "${kernel_release}" \
        > "${fixture_root}/modules/kernel/fixture.txt"
    mkfs.erofs --all-root --force-uid=0 -T0 -zlz4 \
        "${ARTIFACTS}/img/modules-${kernel_release}.erofs" \
        "${fixture_root}/modules"
    SECRETS="${keys}" "${src}/sidecar/bin/sign.sh" image \
        "${ARTIFACTS}/img" "modules-${kernel_release}.erofs"

    # The metadata image is attached to QEMU as a block device. Its backing
    # objects stay in the QEMU 9p share, exercising composefs without making
    # fs-verity part of this transport/mount smoke test.
    mkdir -p "${out}/qemu/composefs-source/test" "${out}/qemu/composefs-objects"
    # >64 bytes so the digest store gets a real object (<=64B is inlined).
    printf 'initos qemu composefs fixture - padded past the inline threshold so a digest-store object exists aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n' \
        > "${out}/qemu/composefs-source/test/fixture.txt"
    if command -v mkcomposefs >/dev/null 2>&1; then
        mkcomposefs --use-epoch --threads=1 \
            --digest-store="${out}/qemu/composefs-objects" \
            "${out}/qemu/composefs-source" "${out}/qemu/composefs.erofs"
        # STATE-side composefs firmware: metadata image + shared digest
        # objects, exactly the layout sign.sh artifacts produces
        # (img/firmware-light.composefs + img/composefs/objects). Without
        # this the verified boot path fails "light image ... missing".
        rm -rf "${ARTIFACTS}/img/composefs" "${ARTIFACTS}/img/firmware-light.composefs"*
        mkdir -p "${ARTIFACTS}/img/composefs/objects"
        mkcomposefs --use-epoch --threads=1 \
            --digest-store="${ARTIFACTS}/img/composefs/objects" \
            "${fixture_root}/firmware" "${ARTIFACTS}/img/firmware-light.composefs"
    else
        # Same fallback as tests/run_qemu.sh: pull composefs from the flake deps.
        mkdir -p "${ARTIFACTS}/img/composefs/objects"
        nix shell "${src}/.#deps" --command \
            mkcomposefs --use-epoch --threads=1 \
            --digest-store="${out}/qemu/composefs-objects" \
            "${out}/qemu/composefs-source" "${out}/qemu/composefs.erofs"
        nix shell "${src}/.#deps" --command \
            mkcomposefs --use-epoch --threads=1 \
            --digest-store="${ARTIFACTS}/img/composefs/objects" \
            "${fixture_root}/firmware" "${ARTIFACTS}/img/firmware-light.composefs"
    fi
    SECRETS="${keys}" "${src}/sidecar/bin/sign.sh" image \
        "${ARTIFACTS}/img" "firmware-light.composefs"
}

# 4.1 Pack a STATE rootfs containing all image artifacts.
# Creates target/qemu/state.ext4 with initos/<slot> payloads and the shared
# initos/boot-cfs/objects store. The FAT-exported QEMU ESP has no slot id,
# so by default its payload lives directly under initos/.
build_qemu_state() {
    local rootfs_img="${ARTIFACTS}/img/initos.erofs"
    local qemu_dir="${out}/qemu"
    local state_staging="${out}/staging/state"
    local slot="${INITOS_QEMU_SLOT:-}"
    local payload_dir="${state_staging}/initos"
    local data_img="state.ext4"
    local img_size_bytes img_size_mb state_size_mb

    if [[ -n "${slot}" ]]; then
        [[ "${slot}" =~ ^[0-9]+$ ]] || {
            echo "ERROR: INITOS_QEMU_SLOT must be a numeric slot id" >&2
            return 1
        }
        payload_dir="${payload_dir}/${slot}"
    fi

    # Artifact img/ is a build layout, not the installed STATE layout.
    rm -rf "${state_staging}"
    mkdir -p "${payload_dir}"
    cp "${rootfs_img}" "${payload_dir}/initos.erofs"

    # Also copy signed artifacts if they exist (modules, firmware, sigs)
    for f in "${ARTIFACTS}"/img/modules-*.erofs "${ARTIFACTS}"/img/firmware.erofs \
             "${ARTIFACTS}"/img/firmware-light.composefs \
             "${ARTIFACTS}"/img/*.sig; do
        [ -f "$f" ] && cp "$f" "${payload_dir}/"
    done
    if [ -f "${payload_dir}/firmware-light.composefs" ]; then
        local basedir="boot-cfs/objects"
        [ -z "${slot}" ] || basedir="../${basedir}"
        printf '%s\n' "${basedir}" > "${payload_dir}/firmware-light.basedir"
    fi
    # Only the firmware closure belongs in the boot CAS. The OS CAS at
    # /z/composefs is separate and is never staged here.
    if [ -d "${ARTIFACTS}/img/composefs/objects" ]; then
        mkdir -p "${state_staging}/initos/boot-cfs"
        cp -a "${ARTIFACTS}/img/composefs/objects" \
            "${state_staging}/initos/boot-cfs/objects"
    fi

    img_size_bytes=$(du -sb "${state_staging}" | cut -f1)
    img_size_mb=$(( (img_size_bytes + 1048575) / 1048576 ))
    state_size_mb=$(( img_size_mb + 32 + 64 ))
    echo "STATE_SIZE_MB: ${state_size_mb} (staging: ${state_staging})"

    mkdir -p "${qemu_dir}"
    dd if=/dev/zero of="${qemu_dir}/${data_img}" bs=1M count="${state_size_mb}" status=none

    # NO inline_data: ext4 inline tail bytes are not zeroed, so the
    # kernel's fs-verity Merkle digest of a small object differs from the
    # userspace `fsverity digest` its filename claims -> verity=require
    # mounts fail digest validation. Create STATE with encrypt+verity only.
    mkfs.ext4 -q -F -b 4096 \
        -O extents,uninit_bg,dir_index,has_journal,verity,encrypt \
        -L "STATE" -d "${state_staging}" \
        "${qemu_dir}/${data_img}"
}

# 4.2 (optional) Build the GPT disk.
build_qemu_gpt() {
    local genimage_dir="${out}/qemu"

    PATH="/usr/sbin:/sbin:${PATH}"
    mkdir -p "${genimage_dir}/tmp"

    cat > "${genimage_dir}/config.ini" <<EOF
image disk.img {
    hdimage { partition-table-type = "gpt" }
    partition INITOS {
        image = "${ARTIFACTS}/img/initos.erofs"
    }
}
EOF

    echo "Running genimage..."
    (
        cd "${genimage_dir}"
        genimage --config config.ini \
            --rootpath "${out}" --tmppath tmp \
            --outputpath "${genimage_dir}" \
            --inputpath "${genimage_dir}"
    )

    echo "  Disk image:       ${genimage_dir}/disk.img"
}

sign_qemu_efi() {
    local esp_dir="${out}/test_efi"
    local keys="${src}/prebuilt/testdata/uefi-keys"

    "${src}/sidecar/bin/sign.sh" efi "${keys}" "${esp_dir}/"
}

### Kernel and firmware targets.
# These run in the current environment. Use scripts/container_build.sh for
# container orchestration.
kernel() {
    "${src}/scripts/setup-kernel" kernel
}

nvidia() {
    "${src}/scripts/setup-kernel" nvidia
}

firmware() {
    "${src}/scripts/setup-kernel" add_firmware
}

deps() {
    rustup target add x86_64-unknown-uefi
    mkdir -p target/nix
    #nix profile add nixpkgs#erofs-utils nixpkgs#mtools --profile target/nix/profile
    nix profile add .#deps --profile target/nix/profile
}

align_flake_locks() {
    nix flake lock ./linux --reference-lock-file flake.lock
}

# Remove incremental packaging outputs only; retain signed releases and caches.
# Signing keys belong outside the disposable output tree (see docs/BUILD.md).
clean() {
    rm -rf -- "${out}/artifacts" "${out}/staging" "${out}/qemu" "${out}/disks" "${out}/test_efi"
}

help() {
    cat <<'EOF'
Usage: scripts/build.sh [FUNCTION [ARGS...]]
  clean
      Remove incremental packaging outputs, not signed releases or caches.
      Keep signing keys outside target, in $HOME/.config/initos/signing/<keyid>.
  build_rust | build_initos | build_boot | build_bin | kernel
Without arguments: iterative unsigned build and QEMU test images.
EOF
}

nix_all() {
    # initos, efi, kernel-cloud, kernel-host, firmware-erofs
    # 
    # initos-artifacts / -with-kernels
    # vm-cloud-profile - pulls initos, kernel-cloud, crosvm, etc.
    # docker-image
    
    mkdir -p "${out}/nix"
    nix build ./linux#kernel-host -o "${out}/nix/kernel"
    nix build path:.#initos-signer -o "${out}/nix/signer"


    nix build path:.#docker-image -o "${out}/nix/docker-image"

    # nix build .#initos -o target/result-initos
    # nix build .#efi -o target/result-efi
    

    # --no-link --print-out-paths
}

test() {
    echo "=== Building artifacts ==="
    build_rust
    build_initos
    build_boot
    build_bin
    build_qemu_test

    echo "=== Running Cargo Tests ==="
    INITOS_BINARY="$(_resolve_initos_bin)" cargo test --workspace -- --include-ignored

    echo "=== Running Age Encrypt/Decrypt Script Test ==="
    "${src}/tests/test_encrypt_decrypt.sh"

    echo "=== Running QEMU Integration Test ==="
    "${src}/tests/run_qemu.sh"

    echo "✅ ALL TESTS PASSED!"
}

if [[ $# -gt 0 ]]; then
    case "$1" in --help|-h) help ;; *) "$@" ;; esac
else
    build_rust
    build_initos
    build_boot
    build_bin
    build_qemu_test
fi

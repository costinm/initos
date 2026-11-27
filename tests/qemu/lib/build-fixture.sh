#!/usr/bin/env bash
# Build disposable QEMU fixtures using the normal boot packaging functions.
set -euo pipefail

source "$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)/scripts/build.sh" true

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
        "${src}/target/nix/kernel/opt/kernel-image" \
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

build_qemu_initos() {
    STAGING=${out}/staging/initos-qemu
    mkdir -p "${ARTIFACTS}/img"
    chmod -R u+w "${STAGING}" 2>/dev/null || true
    rm -rf "${STAGING}"

    _stage_sidecar "${STAGING}"
    cp "${STAGING}/opt/initos/bin/initos-init" "${STAGING}/opt/initos/bin/initos-init-base"
    cp "${src}/sidecar/bin/initos-init-qemu" "${STAGING}/opt/initos/bin/initos-init"
    chmod 755 "${STAGING}/opt/initos/bin/initos-init"
    chmod 755 "${STAGING}/opt/initos/bin/initos-init-base"

    mkfs.erofs --all-root --force-uid=0 -T0 -zlz4 "${ARTIFACTS}/img/initos.erofs" "${STAGING}"

    echo "  Created QEMU test rootfs: ${ARTIFACTS}/img/initos.erofs ($(du -h "${ARTIFACTS}/img/initos.erofs" | cut -f1))"
}

build_qemu_test() {
    local keys="${src}/prebuilt/testdata/uefi-keys"
    mkdir -p "${out}/disks"

    if [[ "${INITOS_BUILD_TEST_PROVISION:-0}" = 1 ]]; then
        local fixture="${out}/staging/qemu-firstboot"
        mkdir -p "${fixture}/etc"
        printf '%s\n' initos-qemu-recovery-fixture > "${fixture}/etc/initos-test-password"
        (cd "${fixture}" && printf '%s\n' etc etc/initos-test-password |
            cpio --quiet -o -H newc | gzip -n) >> "${ARTIFACTS}/boot/EFI/BOOT/initrd.img"
    fi

    build_qemu_initos

    SECRETS="${keys}" "${src}/sidecar/bin/sign.sh" image "${ARTIFACTS}/img" "initos.erofs"
    build_qemu_mount_fixtures "${keys}"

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

    mkdir -p "${out}/qemu/composefs-source/test" "${out}/qemu/composefs-objects"
    printf 'initos qemu composefs fixture - padded past the inline threshold so a digest-store object exists aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n' \
        > "${out}/qemu/composefs-source/test/fixture.txt"
    if command -v mkcomposefs >/dev/null 2>&1; then
        mkcomposefs --use-epoch --threads=1 \
            --digest-store="${out}/qemu/composefs-objects" \
            "${out}/qemu/composefs-source" "${out}/qemu/composefs.erofs"
        rm -rf "${ARTIFACTS}/img/composefs" "${ARTIFACTS}/img/firmware-light.composefs"*
        mkdir -p "${ARTIFACTS}/img/composefs/objects"
        mkcomposefs --use-epoch --threads=1 \
            --digest-store="${ARTIFACTS}/img/composefs/objects" \
            "${fixture_root}/firmware" "${ARTIFACTS}/img/firmware-light.composefs"
    else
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

    rm -rf "${state_staging}"
    mkdir -p "${payload_dir}"
    cp "${rootfs_img}" "${payload_dir}/initos.erofs"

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

    mkfs.ext4 -q -F -b 4096 \
        -O extents,uninit_bg,dir_index,has_journal,verity,encrypt \
        -L "STATE" -d "${state_staging}" \
        "${qemu_dir}/${data_img}"
}

build_qemu_artifacts() {
    build_rust
    build_boot
    build_bin
    build_qemu_test
}

test_all() {
    build_qemu_artifacts
    "${src}/tests/run.sh" all
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    case "${1:-}" in
        '') build_qemu_artifacts ;;
        build_qemu_test|test_all) "$@" ;;
        *) echo "Usage: tests/qemu/lib/build-fixture.sh [build_qemu_test|test_all]" >&2; exit 2 ;;
    esac
fi

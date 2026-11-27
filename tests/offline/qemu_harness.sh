#!/usr/bin/env bash
# Host-side unit tests for the QEMU test harness (does NOT boot QEMU).
set -euo pipefail
source "$(cd "$(dirname "$0")/.." && pwd)/lib/harness.sh"

boot_smoke() {
    local work=${WORK} line failure
    check() (
        local log=$1
        do_check() { assert_boot_smoke "$log" || exit $?; }
        set -- do_check
        source "$INITOS_ROOT/tests/qemu/e2e.sh"
    )
    cat > "$work/good" <<'EOF'
InitOS EFI starting
initos: boot start pid=1 kernel=fixture
initos: EFI SecureBoot=1 verified_boot=true
initos: boot device info: partition=101,
initos: verifying image /z/initos/101/firmware-light.composefs
initos: verifying image /z/initos/101/modules-fixture.erofs
initos: image db signature verified OK
BOOT-SMOKE-PASS firmware modules layout pid1
EOF
    check "$work/good"
    for line in {1..8}; do
        sed "${line}d" "$work/good" > "$work/bad"
        if check "$work/bad" > "$work/result" 2>&1; then
            echo "FAIL: accepted missing boot assertion $line" >&2
            exit 1
        fi
    done
    for failure in 'Kernel panic' 'initos: boot failed:'; do
        { cat "$work/good"; echo "$failure"; } > "$work/bad"
        if check "$work/bad" > "$work/result" 2>&1; then
            echo "FAIL: accepted $failure" >&2
            exit 1
        fi
    done
}

fixture_selection() {
    local work=${WORK}
    (
        set -- true
        source "$INITOS_ROOT/tests/qemu/e2e.sh"
        QEMU_INSTALLER_DISK="$work/installer.raw"
        STATE_IMG="$work/stale.ext4"
        if run 1 > "$work/result" 2>&1; then
            echo "FAIL: ambiguous fixture accepted" >&2
            exit 1
        fi
        grep -q 'Refusing ambiguous fixture' "$work/result"
    )
}

state_staging() {
    export out="$WORK"
    source "$INITOS_ROOT/tests/qemu/lib/build-fixture.sh"

    mkdir -p "${ARTIFACTS}/img/composefs/objects/ab"
    printf 'root image\n' > "${ARTIFACTS}/img/initos.erofs"
    printf 'signature\n' > "${ARTIFACTS}/img/initos.erofs.test.db.sig"
    printf 'firmware\n' > "${ARTIFACTS}/img/firmware-light.composefs"
    printf 'object\n' > "${ARTIFACTS}/img/composefs/objects/ab/cdef"

    check_payload() {
        local payload="${1:?}"
        cmp "${ARTIFACTS}/img/initos.erofs" "${payload}/initos.erofs"
        cmp "${ARTIFACTS}/img/initos.erofs.test.db.sig" \
            "${payload}/initos.erofs.test.db.sig"
        cmp "${ARTIFACTS}/img/firmware-light.composefs" \
            "${payload}/firmware-light.composefs"
        cmp "${ARTIFACTS}/img/composefs/objects/ab/cdef" \
            "${out}/staging/state/initos/boot-cfs/objects/ab/cdef"
        cmp "${ARTIFACTS}/img/composefs/objects/ab/cdef" \
            "${payload}/$(cat "${payload}/firmware-light.basedir")/ab/cdef"
        [ ! -e "${out}/staging/state/img" ]
        [ ! -e "${out}/staging/state/composefs" ]
        debugfs -R "stat /${payload#"${out}/staging/state/"}/initos.erofs" \
            "${out}/qemu/state.ext4" 2>/dev/null | grep -q 'Type: regular'
    }

    INITOS_QEMU_SLOT= build_qemu_state
    check_payload "${out}/staging/state/initos"
    INITOS_QEMU_SLOT=101 build_qemu_state
    check_payload "${out}/staging/state/initos/101"
    [ ! -e "${out}/staging/state/initos/initos.erofs" ]
    if INITOS_QEMU_SLOT=../101 build_qemu_state; then
        echo "FAIL: invalid slot accepted" >&2
        exit 1
    fi
    check_payload "${out}/staging/state/initos/101"
    printf 'root image\n' | cmp - "${ARTIFACTS}/img/initos.erofs"
    printf 'object\n' | cmp - "${ARTIFACTS}/img/composefs/objects/ab/cdef"
}

SUITE_ARGS=("$@")
run_suite_cases qemu_harness boot_smoke fixture_selection state_staging

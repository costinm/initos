#!/usr/bin/env bash
# Offline mock and real CFS/OCI end-to-end tests for initos-upgrade and sign.sh import-cfs/import-signer.
set -euo pipefail
source "$(cd "$(dirname "$0")/.." && pwd)/lib/harness.sh"
source "$(cd "$(dirname "$0")/.." && pwd)/lib/busybox.sh"

_write_script() {
    local path=$1
    shift
    printf '%s\n' '#!/bin/sh' 'set -eu' "$@" > "$path"
    chmod 755 "$path"
}

mock_upgrade() {
    local busybox_bin script="$INITOS_ROOT/sidecar/bin/initos-upgrade"
    busybox_bin=$(initos_busybox)
    mkdir -p "$WORK"/{c-initos,state/101,state/102,state/boot-cfs,signer-cas/images/refs,mnt-signer/bin,run-initos,mock-bin}

    # Poison /z/initos/boot-cfs/{config,worker.conf} to prove initos-upgrade never uses them.
    printf 'remote = evil-untrusted\nunverified = true\n' > "$WORK/state/boot-cfs/config"
    printf 'remote = evil-untrusted\nunverified = true\n' > "$WORK/state/boot-cfs/worker.conf"
    printf 'remote = signer\n' > "$WORK/c-initos/cfs.conf"

    ln -s "$WORK/state/101" "$WORK/run-initos/current"
    ln -s "$WORK/state/102" "$WORK/run-initos/next"
    truncate -s 4096 "$WORK/esp102"
    ln -s "$WORK/esp102" "$WORK/run-initos/next-esp"
    printf 'stale\n' > "$WORK/state/102/modules-old.erofs"
    printf '0101\n' > "$WORK/run-initos/current-bootnum"
    printf '0102\n' > "$WORK/run-initos/next-bootnum"
    printf '1\n' > "$WORK/run-initos/verified"

    printf 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n' > "$WORK/digest"
    printf '1\n' > "$WORK/fw-missing"
    printf '0101,0102\n' > "$WORK/bootorder"
    : > "$WORK/bootnext"
    : > "$WORK/calls.log"
    printf '1111111111111111111111111111111111111111111111111111111111111111\n' > "$WORK/signer-digest"

    _write_script "$WORK/mock-bin/blockdev" \
        'case "${1:-}" in --getsize64) stat -c %s "$2" ;; *) exit 1 ;; esac'

    _write_script "$WORK/mock-bin/systemctl" \
        'echo "systemctl $*" >> "$MOCK_LOG"'

    _write_script "$WORK/mock-bin/reboot" \
        'echo "reboot $*" >> "$MOCK_LOG"'

    _write_script "$WORK/mock-bin/initos" \
        'echo "verify ${2##*/}" >> "$MOCK_LOG"'

    _write_script "$WORK/mock-bin/cfs-oci" \
        'echo "cfs-oci $*" >> "$MOCK_LOG"'

    _write_script "$WORK/mock-bin/efibootmgr" \
        'if [ "$#" -eq 0 ]; then' \
        '  printf "BootCurrent: 0101\nBootOrder: %s\n" "$(cat "$MOCK_STATE/bootorder")"' \
        '  bn=$(cat "$MOCK_STATE/bootnext")' \
        '  [ -z "$bn" ] || printf "BootNext: %s\n" "$bn"' \
        '  exit 0' \
        'fi' \
        'echo "efibootmgr $*" >> "$MOCK_LOG"' \
        'case "$1" in' \
        '  -n) printf "%s\n" "$2" > "$MOCK_STATE/bootnext" ;;' \
        '  -o) printf "%s\n" "$2" > "$MOCK_STATE/bootorder" ;;' \
        'esac'

    _write_script "$WORK/mock-bin/cfs" \
        'echo "CFS_CAS=${CFS_CAS:-} cfs $*" >> "$MOCK_LOG"' \
        'case "$1" in' \
        '  pull)' \
        '    case "${CFS_CONFIG:-}" in */c-initos/cfs.conf) ;; *) echo "BAD_CFS_CONFIG=${CFS_CONFIG:-}" >&2; exit 1 ;; esac' \
        '    cas="${CFS_CAS:-}" dest="" targ=""' \
        '    while [ "$#" -gt 0 ]; do' \
        '      case "$1" in' \
        '        --cas) echo "UNEXPECTED_CAS_FLAG" >&2; exit 1 ;;' \
        '        --dest-image) dest=$2; shift 2 ;;' \
        '        --require-verity) shift ;;' \
        '        pull) shift ;;' \
        '        *) targ=$1; shift ;;' \
        '      esac' \
        '    done' \
        '    if [ "$targ" = initos-signer ]; then' \
        '      sd=$(cat "$MOCK_STATE/signer-digest")' \
        '      mkdir -p "$cas/images/refs"' \
        '      printf "signer:%s\n" "$sd" > "$cas/images/$sd"' \
        '      ln -sfn "../$sd" "$cas/images/refs/initos-signer.cfs"' \
        '      exit 0' \
        '    fi' \
        '    case "$targ" in *-firmware) printf "0\n" > "$MOCK_STATE/fw-missing" ;; esac' \
        '    mkdir -p "$cas/images/refs"' \
        '    d=$(cat "$MOCK_STATE/digest")' \
        '    printf "img:%s:%s\n" "$targ" "$d" > "$cas/images/$d"' \
        '    ln -sfn "../$d" "$cas/images/refs/${dest}.cfs"' \
        '    ;;' \
        '  checkout)' \
        '    for a in "$@"; do case "$a" in --subpath*|--cas) echo "UNEXPECTED_FLAG:$a" >&2; exit 1 ;; esac; done' \
        '    dest=""; for a in "$@"; do dest=$a; done' \
        '    mkdir -p "$dest"' \
        '    d=$(cat "$MOCK_STATE/digest")' \
        '    printf "vfat:%s\n" "$d" > "$dest/boot-initos-signed.vfat"' \
        '    printf "erofs:%s\n" "$d" > "$dest/initos.erofs"' \
        '    printf "fw:%s\n" "$d" > "$dest/firmware-light.composefs"' \
        '    printf "mods:%s\n" "$d" > "$dest/modules-6.18.test.erofs"' \
        '    ;;' \
        '  info)' \
        '    printf "objects: unique=1 total_bytes=4096 missing=%s\n" "$(cat "$MOCK_STATE/fw-missing")"' \
        '    ;;' \
        '  mount)' \
        '    mkdir -p "$MOCK_STATE/mnt-signer/bin"' \
        '    cp "$MOCK_SCRIPT" "$MOCK_STATE/mnt-signer/bin/initos-upgrade"' \
        '    printf "\n# signer-v1\n" >> "$MOCK_STATE/mnt-signer/bin/initos-upgrade"' \
        '    chmod 755 "$MOCK_STATE/mnt-signer/bin/initos-upgrade"' \
        '    printf "#!/bin/sh\necho verify \${2##*/} >> \"\$MOCK_LOG\"\n" > "$MOCK_STATE/mnt-signer/bin/initos"' \
        '    chmod 755 "$MOCK_STATE/mnt-signer/bin/initos"' \
        '    echo "SIGNER_MOUNTED" >> "$MOCK_LOG"' \
        '    ;;' \
        '  umount)' \
        '    echo "SIGNER_UMOUNT" >> "$MOCK_LOG"' \
        '    ;;' \
        'esac'

    local env_vars=(
        env
        "PATH=$WORK/mock-bin:$PATH"
        "INITOS_RUN_DIR=$WORK/run-initos"
        "INITOS_BOOT_CAS=$WORK/state/boot-cfs"
        "CFS_CAS=$WORK/signer-cas"
        "INITOS_SIGNER_DIR=$WORK/mnt-signer"
        "CFS_CONFIG=$WORK/c-initos/cfs.conf"
        "MOCK_LOG=$WORK/calls.log"
        "MOCK_STATE=$WORK"
        "MOCK_SCRIPT=$script"
    )

    # 1. First run: pulls initos-boot, checks out flat, pulls initos-boot-firmware (missing=1),
    #    verifies payloads, removes stale modules-old.erofs, writes ESP, arms BootNext.
    "${env_vars[@]}" "$busybox_bin" sh "$script"
    grep -q '^CFS_CAS=.* cfs pull --dest-image slot-102 --require-verity initos-boot$' "$WORK/calls.log"
    grep -q '^CFS_CAS=.* cfs checkout --require-verity slot-102 ' "$WORK/calls.log"
    ! grep -q -- '--subpath' "$WORK/calls.log"
    grep -q '^CFS_CAS=.* cfs pull --dest-image firmware-light-102 --require-verity initos-boot-firmware$' "$WORK/calls.log"
    grep -q '^verify boot-initos-signed.vfat$' "$WORK/calls.log"
    grep -q '^efibootmgr -n 0102$' "$WORK/calls.log"
    [ ! -e "$WORK/state/102/modules-old.erofs" ]
    head -c "$(stat -c %s "$WORK/state/102/boot-initos-signed.vfat")" "$WORK/esp102" | cmp -s - "$WORK/state/102/boot-initos-signed.vfat"

    # 2. Second run with unchanged release skips verify, ESP write, firmware pull, and efibootmgr -n.
    : > "$WORK/calls.log"
    "${env_vars[@]}" "$busybox_bin" sh "$script"
    ! grep -Eq '^(verify|efibootmgr)|-firmware' "$WORK/calls.log"

    # 3. --no-arm updates ESP cleanly when fw-missing=0 without pulling firmware or calling efibootmgr -n.
    printf 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n' > "$WORK/digest"
    : > "$WORK/calls.log"
    "${env_vars[@]}" "$busybox_bin" sh "$script" --no-arm
    ! grep -q '^efibootmgr -n' "$WORK/calls.log"
    ! grep -q -- '-firmware' "$WORK/calls.log"
    [ -e "$WORK/state/boot-cfs/images/refs/firmware-light-102.cfs" ] || [ -f "$WORK/state/boot-cfs/images/refs/firmware-light-102.composefs" ]
    grep -q 'vfat:bbbb' "$WORK/state/102/boot-initos-signed.vfat"

    # 4. Trial-slot protection refuses overwriting first BootOrder entry without --promote.
    printf 'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc\n' > "$WORK/digest"
    printf '0102,0101\n' > "$WORK/bootorder"
    : > "$WORK/calls.log"
    if "${env_vars[@]}" "$busybox_bin" sh "$script"; then
        echo "FAIL: overwrote first BootOrder entry without --promote" >&2
        exit 1
    fi
    grep -q 'vfat:bbbb' "$WORK/state/102/boot-initos-signed.vfat"

    # 5. With --promote, moves 0101 to front before overwriting slot 102 and arming BootNext.
    : > "$WORK/calls.log"
    : > "$WORK/bootnext"
    "${env_vars[@]}" "$busybox_bin" sh "$script" --promote
    grep -q '^efibootmgr -o 0101,0102$' "$WORK/calls.log"
    grep -q '^efibootmgr -n 0102$' "$WORK/calls.log"
    grep -q 'vfat:cccc' "$WORK/state/102/boot-initos-signed.vfat"

    # 6. Already running current release short-circuits without touching slot 102.
    printf 'dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd\n' > "$WORK/digest"
    printf 'vfat:%s\n' "$(cat "$WORK/digest")" > "$WORK/state/101/boot-initos-signed.vfat"
    printf 'erofs:%s\n' "$(cat "$WORK/digest")" > "$WORK/state/101/initos.erofs"
    printf 'fw:%s\n' "$(cat "$WORK/digest")" > "$WORK/state/101/firmware-light.composefs"
    printf 'mods:%s\n' "$(cat "$WORK/digest")" > "$WORK/state/101/modules-6.18.test.erofs"
    : > "$WORK/calls.log"
    "${env_vars[@]}" "$busybox_bin" sh "$script"
    ! grep -Eq '^(verify|efibootmgr)' "$WORK/calls.log"
    grep -q 'vfat:cccc' "$WORK/state/102/boot-initos-signed.vfat"

    # 7. --signer pulls & mounts initos-signer once, re-execs it, and skips remount when unchanged.
    rm -f "$WORK/state/101/"*
    : > "$WORK/bootnext"
    printf 'eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee\n' > "$WORK/digest"
    : > "$WORK/calls.log"
    "${env_vars[@]}" "$busybox_bin" sh "$script" --signer
    grep -q '^SIGNER_MOUNTED$' "$WORK/calls.log"
    grep -q '^efibootmgr -n 0102$' "$WORK/calls.log"
    grep -q 'vfat:eeee' "$WORK/state/102/boot-initos-signed.vfat"

    : > "$WORK/calls.log"
    "${env_vars[@]}" "$busybox_bin" sh "$script" --signer
    ! grep -q '^SIGNER_MOUNTED$' "$WORK/calls.log"
    ! grep -Eq '^(verify|efibootmgr)' "$WORK/calls.log"
}

real_cfs_oci_e2e() {
    local tool busybox_bin script="$INITOS_ROOT/sidecar/bin/initos-upgrade"
    for tool in cfs cfs-oci mkcomposefs composefs-info fsverity openssl xxd; do
        if ! command -v "$tool" >/dev/null 2>&1; then
            echo "SKIP: real CFS/OCI boot_upgrade e2e ($tool missing)"
            return 0
        fi
    done
    busybox_bin=$(initos_busybox)

    local real="$WORK/real"
    mkdir -p "$real"/{c-initos,keys,signed/img,fw-tree,fw-store,fw-objects,signer-cas,oci-cache,target/101,target/102,target/boot-cfs,signer-src/bin,worker-signer-cas,mnt-signer,run-initos,mock-bin}

    openssl req -new -x509 -newkey rsa:2048 -nodes -days 1 \
        -subj /CN=initos-cfs-test/ -keyout "$real/keys/db.key" -out "$real/keys/db.crt" 2>/dev/null
    python3 -c 'import sys; open(sys.argv[1],"wb").write(b"fw"*4096)' "$real/fw-tree/test.bin"
    mkcomposefs --use-epoch --threads=1 --digest-store="$real/fw-store" \
        "$real/fw-tree" "$real/signed/img/firmware-light.composefs"
    local f obj
    for f in "$real/fw-store"/*/*; do
        obj=${f#"$real/fw-store/"}
        mkdir -p "$real/fw-objects/${obj%/*}"
        ln -s "$f" "$real/fw-objects/$obj"
    done
    python3 -c 'import sys; [open(p,"wb").write(p.encode()*1024) for p in sys.argv[1:]]' \
        "$real/signed/img/boot-initos-signed.vfat" \
        "$real/signed/img/initos.erofs" \
        "$real/signed/img/modules-6.18.test.erofs"
    local img
    for img in boot-initos-signed.vfat initos.erofs firmware-light.composefs modules-6.18.test.erofs; do
        SECRETS="$real/keys" SIGNING_KEYS_REQUIRED=1 bash "$INITOS_ROOT/sidecar/bin/sign.sh" image "$real/signed/img" "$img"
    done

    SECRETS="$real/keys" bash "$INITOS_ROOT/sidecar/bin/sign.sh" import-cfs --cas "$real/signer-cas" "$real/signed" "$real/fw-objects"
    [ -L "$real/signer-cas/images/refs/initos-boot.cfs" ]
    [ -L "$real/signer-cas/images/refs/initos-boot-firmware.cfs" ]

    # Build a minimal signer tree and import it with sign.sh import-signer.
    cp "$script" "$real/signer-src/bin/initos-upgrade"
    printf '\n# from-signer-cfs\n' >> "$real/signer-src/bin/initos-upgrade"
    cp "$INITOS_ROOT/sidecar/bin/setup-initos-host" "$real/signer-src/bin/setup-initos-host"
    cp "$INITOS_ROOT/sidecar/bin/sign.sh" "$real/signer-src/bin/sign.sh"
    _write_script "$real/signer-src/bin/initos" \
        'img=$2' \
        'd=$(fsverity digest "$img" | awk "{print \$1}" | sed "s/^sha256://")' \
        'printf "%s" "$d" | xxd -r -p > "$REAL_DIR/check.digest"' \
        'openssl x509 -in "$REAL_DIR/keys/db.crt" -pubkey -noout > "$REAL_DIR/check.pub"' \
        'sig=$(ls "$img".*.db.sig | head -1)' \
        'openssl dgst -sha256 -verify "$REAL_DIR/check.pub" -signature "$sig" "$REAL_DIR/check.digest" >/dev/null'
    chmod 755 "$real/signer-src/bin/"*
    SECRETS="$real/keys" bash "$INITOS_ROOT/sidecar/bin/sign.sh" import-signer --cas "$real/signer-cas" "$real/signer-src"
    [ -L "$real/signer-cas/images/refs/initos-signer.cfs" ]

    # Mocks only for kernel blockdev/EFI/mount primitives unavailable without root.
    _write_script "$real/mock-bin/blockdev" \
        'case "${1:-}" in --getsize64) stat -c %s "$2" ;; *) exit 1 ;; esac'
    _write_script "$real/mock-bin/dd" \
        'case " $* " in *" of=$REAL_DIR/esp102 "*) echo "ESP_WRITE" >> "$REAL_DIR/efi.log" ;; esac' \
        'exec "'"$(command -v dd)"'" "$@"'
    _write_script "$real/mock-bin/efibootmgr" \
        'case "${1:-}" in' \
        '  "")' \
        '    printf "BootCurrent: 0101\nBootOrder: 0101,0102\n"' \
        '    [ ! -s "$REAL_DIR/bootnext" ] || printf "BootNext: %s\n" "$(cat "$REAL_DIR/bootnext")"' \
        '    ;;' \
        '  -n)' \
        '    printf "%s\n" "$2" > "$REAL_DIR/bootnext"' \
        '    echo "ARMED:$2" >> "$REAL_DIR/efi.log"' \
        '    ;;' \
        'esac'
    _write_script "$real/mock-bin/initos" \
        'exec "$REAL_DIR/signer-src/bin/initos" "$@"'

    ln -s "$real/target/101" "$real/run-initos/current"
    ln -s "$real/target/102" "$real/run-initos/next"
    truncate -s 262144 "$real/esp102"
    ln -s "$real/esp102" "$real/run-initos/next-esp"
    printf '0101\n' > "$real/run-initos/current-bootnum"
    printf '0102\n' > "$real/run-initos/next-bootnum"

    # Poison /z/initos/boot-cfs/{config,worker.conf}; real config lives in $real/c-initos/cfs.conf.
    printf 'remote = http://127.0.0.1:1/poison\nunverified = true\n' > "$real/target/boot-cfs/config"
    printf 'remote = http://127.0.0.1:1/poison\nunverified = true\n' > "$real/target/boot-cfs/worker.conf"
    local key_id
    key_id=$(openssl x509 -in "$real/keys/db.crt" -pubkey -noout | openssl pkey -pubin -outform DER | sha256sum | cut -c1-16)
    mkdir -p "$real/target/boot-cfs/trust" "$real/worker-signer-cas/trust"
    cp "$real/keys/db.crt" "$real/target/boot-cfs/trust/$key_id"
    cp "$real/keys/db.crt" "$real/worker-signer-cas/trust/$key_id"

    local port oci_pid="" srv_pid=""
    trap '[[ -z "${oci_pid:-}" ]] || kill "$oci_pid" 2>/dev/null || true; [[ -z "${srv_pid:-}" ]] || kill "$srv_pid" 2>/dev/null || true' RETURN

    # Part 1: Real HTTP OCI server (cfs-oci serve) -> initos-upgrade
    port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')
    CFS_CAS="$real/signer-cas" cfs-oci serve --listen "127.0.0.1:$port" > "$real/oci.log" 2>&1 &
    oci_pid=$!
    python3 -c 'import socket,sys,time
for _ in range(100):
    try:
        with socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=0.1): break
    except OSError: time.sleep(0.05)
else: raise SystemExit("cfs-oci serve failed")' "$port"

    printf 'remote = http://127.0.0.1:%s/composefs\n' "$port" > "$real/c-initos/cfs.conf"
    : > "$real/efi.log"
    env PATH="$real/mock-bin:$PATH" INITOS_RUN_DIR="$real/run-initos" INITOS_BOOT_CAS="$real/target/boot-cfs" \
        CFS_CONFIG="$real/c-initos/cfs.conf" REAL_DIR="$real" \
        "$busybox_bin" sh "$script"
    grep -qx 'ARMED:0102' "$real/efi.log"
    grep -qx 'ESP_WRITE' "$real/efi.log"
    cmp -s "$real/signed/img/boot-initos-signed.vfat" "$real/target/102/boot-initos-signed.vfat"
    head -c "$(stat -c %s "$real/signed/img/boot-initos-signed.vfat")" "$real/esp102" | cmp -s - "$real/signed/img/boot-initos-signed.vfat"
    [ -z "$(composefs-info --basedir="$real/target/boot-cfs/objects" missing-objects "$real/target/102/firmware-light.composefs")" ]

    # Second run is idempotent.
    : > "$real/efi.log"
    env PATH="$real/mock-bin:$PATH" INITOS_RUN_DIR="$real/run-initos" INITOS_BOOT_CAS="$real/target/boot-cfs" \
        CFS_CONFIG="$real/c-initos/cfs.conf" REAL_DIR="$real" \
        "$busybox_bin" sh "$script"
    [ ! -s "$real/efi.log" ]
    kill "$oci_pid" 2>/dev/null || true
    oci_pid=""

    # Part 2: Real cfs serve over unix:// with --signer (checkout via real cfs).
    local sock="$real/sync.sock" real_cfs
    real_cfs=$(command -v cfs)
    python3 -c 'import os,socket,subprocess,sys
srv=socket.socket(socket.AF_UNIX,socket.SOCK_STREAM); srv.bind(sys.argv[1]); srv.listen(8)
env={**os.environ, "CFS_CAS": sys.argv[2]}
while True:
    c,_=srv.accept(); fd=c.fileno()
    subprocess.Popen(["cfs","serve"], stdin=fd, stdout=fd, close_fds=True, env=env)
    c.close()' "$sock" "$real/signer-cas" &
    srv_pid=$!
    python3 -c 'import os,sys,time
for _ in range(100):
    if os.path.exists(sys.argv[1]): break
    time.sleep(0.05)
else: raise SystemExit("unix cfs server failed")' "$sock"

    printf 'remote = unix://%s\n' "$sock" > "$real/c-initos/cfs.conf"
    # Wrap cfs mount/umount to materialize initos-signer into $real/mnt-signer via real cfs checkout.
    _write_script "$real/mock-bin/cfs" \
        'if [ "${1:-}" = umount ]; then exit 0; fi' \
        'if [ "${1:-}" = mount ]; then' \
        '  echo "SIGNER_MOUNT" >> "$REAL_DIR/signer.log"' \
        '  rm -rf "$REAL_DIR/mnt-signer"' \
        "  CFS_CAS=\"\$REAL_DIR/worker-signer-cas\" \"$real_cfs\" checkout initos-signer \"\$REAL_DIR/mnt-signer\"" \
        '  exit 0' \
        'fi' \
        "exec \"$real_cfs\" \"\$@\""

    # Clear ESP / slot 102 and run initos-upgrade --signer via unix:// cfs!
    rm -f "$real/target/102/"* "$real/bootnext"
    : > "$real/efi.log"
    : > "$real/signer.log"
    env PATH="$real/mock-bin:$PATH" INITOS_RUN_DIR="$real/run-initos" INITOS_BOOT_CAS="$real/target/boot-cfs" \
        CFS_CAS="$real/worker-signer-cas" INITOS_SIGNER_DIR="$real/mnt-signer" \
        CFS_CONFIG="$real/c-initos/cfs.conf" REAL_DIR="$real" \
        "$busybox_bin" sh "$script" --signer
    grep -qx 'SIGNER_MOUNT' "$real/signer.log"
    grep -qx 'ARMED:0102' "$real/efi.log"
    [ -L "$real/worker-signer-cas/images/refs/initos-signer.cfs" ]

    # Second --signer run skips signer remount and ESP rewrite.
    : > "$real/signer.log"
    : > "$real/efi.log"
    env PATH="$real/mock-bin:$PATH" INITOS_RUN_DIR="$real/run-initos" INITOS_BOOT_CAS="$real/target/boot-cfs" \
        CFS_CAS="$real/worker-signer-cas" INITOS_SIGNER_DIR="$real/mnt-signer" \
        CFS_CONFIG="$real/c-initos/cfs.conf" REAL_DIR="$real" \
        "$busybox_bin" sh "$script" --signer
    [ ! -s "$real/signer.log" ]
    [ ! -s "$real/efi.log" ]

    kill "$srv_pid" 2>/dev/null || true
    srv_pid=""
    trap - RETURN
}

SUITE_ARGS=("$@")
run_suite_cases boot_upgrade mock_upgrade real_cfs_oci_e2e

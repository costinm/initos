#!/usr/bin/env bash
# Offline tests for examples/bin/setup-nixos push, daemon probe, and local etc allowlist.
set -euo pipefail
source "$(cd "$(dirname "$0")" && pwd)/lib/harness.sh"

local_etc() {
    local work=${WORK} key file
    source "$EXAMPLES_ROOT/bin/setup-nixos"
    mkdir -p "$work/source/ssh" "$work/root/etc" "$work/outside"
    printf 'fixture-host\n' > "$work/source/hostname"
    printf 'immutable hostname\n' > "$work/outside/hostname"
    for key in ed25519 rsa ecdsa; do
        printf 'fixture-private-%s\n' "$key" > "$work/source/ssh/ssh_host_${key}_key"
        printf 'fixture-public-%s\n' "$key" > "$work/source/ssh/ssh_host_${key}_key.pub"
    done
    for file in passwd group shadow sudoers rc.local wpa_supplicant.conf; do
        touch "$work/source/$file"
    done
    mkdir "$work/source/network"
    install() {
        test "$1" = -T
        test "$2" = -o && test "$3" = 0
        test "$4" = -g && test "$5" = 0
        if [ "$(id -u)" = 0 ]; then
            command install "$@"
        else
            shift 5
            command install -T "$@"
        fi
    }
    check_identity() {
        local item mode
        for item in hostname ssh/ssh_host_ed25519_key ssh/ssh_host_ed25519_key.pub \
            ssh/ssh_host_rsa_key ssh/ssh_host_rsa_key.pub; do
            cmp "$work/source/$item" "$work/root/etc/$item"
            test ! -L "$work/root/etc/$item"
            mode=644
            case "$item" in ssh/*_key) mode=600 ;; esac
            test "$(stat -c %a "$work/root/etc/$item")" = "$mode"
            if [ "$(id -u)" = 0 ]; then
                test "$(stat -c %u:%g "$work/root/etc/$item")" = 0:0
            fi
        done
        test "$(find "$work/root/etc" -type f | wc -l)" = 5
    }
    ln -s "$work/outside/hostname" "$work/root/etc/hostname"
    install_local_etc "$work/root" "$work/source" > "$work/log"
    check_identity
    test "$(cat "$work/outside/hostname")" = "immutable hostname"
    ! grep -q fixture-private "$work/log"
    rm "$work/root/etc/hostname"
    ln -s /nix/store/absent-fixture/hostname "$work/root/etc/hostname"
    install_local_etc "$work/root" "$work/source" > "$work/log"
    install_local_etc "$work/root" "$work/source" >> "$work/log"
    check_identity
    install_local_etc "$work/root" "$work/absent" > "$work/missing"
    test "$(grep -c 'Skipping missing local identity:' "$work/missing")" = 5

    mv "$work/root/etc" "$work/saved-etc"
    ln -s "$work/outside" "$work/root/etc"
    if (install_local_etc "$work/root" "$work/source"); then exit 1; fi
    rm "$work/root/etc"
    mv "$work/saved-etc" "$work/root/etc"
    mv "$work/root/etc/ssh" "$work/saved-ssh"
    ln -s "$work/outside" "$work/root/etc/ssh"
    if (install_local_etc "$work/root" "$work/source"); then exit 1; fi
    rm "$work/root/etc/ssh"
    mv "$work/saved-ssh" "$work/root/etc/ssh"
    rm "$work/root/etc/ssh/ssh_host_ed25519_key"
    ln -s "$work/outside/hostname" "$work/root/etc/ssh/ssh_host_ed25519_key"
    if (install_local_etc "$work/root" "$work/source"); then exit 1; fi
    test "$(cat "$work/outside/hostname")" = "immutable hostname"
    rm "$work/root/etc/ssh/ssh_host_ed25519_key"
    mv "$work/source/hostname" "$work/source/saved-hostname"
    ln -s "$work/outside/hostname" "$work/source/hostname"
    if (install_local_etc "$work/root" "$work/source"); then exit 1; fi

    nix-env() { :; }
    readlink() { printf '%s\n' /nix/store/fixture-system; }
    mount() { :; }
    install_mounts() { :; }
    post_install() { printf 'activation\n' > "$1/etc/order"; }
    install_local_etc() {
        test "$(cat "$1/etc/order")" = activation
        test "$#" = 1
        printf 'copy\n' >> "$1/etc/order"
    }
    install_root_private "$work/staged" /nix/store/fixture-system "$work/profile"
    test "$(cat "$work/staged/etc/order")" = $'activation\ncopy'
}

push_daemon() {
    local work=${WORK}
    mkdir "$work/bin"
    export CALLS="$work/calls"
    cat > "$work/bin/nix-store" <<'EOF'
#!/usr/bin/env bash
echo "nix-store $*" >> "$CALLS"
case "$1" in
  -qR) echo /nix/store/fake-initos ;;
  --export) echo fake-nar ;;
  *) exit 1 ;;
esac
EOF
    cat > "$work/bin/ssh" <<'EOF'
#!/usr/bin/env bash
echo "ssh $*" >> "$CALLS"
case "$*" in
  *'nix path-info --json'*) cat >/dev/null; echo '{"/nix/store/fake-initos":null}' ;;
  *'nix-store --import'*) cat >/dev/null; exit "${TEST_IMPORT_FAIL:-0}" ;;
  *'xargs -r nix-store --query --hash'*) cat >/dev/null; exit "${TEST_QUERY_FAIL:-0}" ;;
esac
EOF
    chmod +x "$work/bin/"*
    export PATH="$work/bin:$PATH" NIX_PUSH_DAEMON=1
    bash "$EXAMPLES_ROOT/bin/setup-nixos" push example /nix/store/fake-initos > "$work/result"
    grep -q PUSH-DAEMON-DONE "$work/result"
    grep -q 'timeout 300 env NIX_REMOTE=daemon' "$CALLS"
    if grep -q 'remount\|xargs -P' "$CALLS"; then
        echo "FAIL: remount or parallel probe" >&2; exit 1
    fi
    if TEST_IMPORT_FAIL=1 bash "$EXAMPLES_ROOT/bin/setup-nixos" push example /nix/store/fake-initos > "$work/failed" 2>&1; then
        echo "FAIL: failed import accepted" >&2; exit 1
    fi
    if grep -q PUSH-DAEMON-DONE "$work/failed"; then
        echo "FAIL: reported success after failed import" >&2; exit 1
    fi
    if TEST_QUERY_FAIL=1 bash "$EXAMPLES_ROOT/bin/setup-nixos" push example /nix/store/fake-initos > "$work/query-failed" 2>&1; then
        echo "FAIL: failed validity query accepted" >&2; exit 1
    fi
    if grep -q PUSH-DAEMON-DONE "$work/query-failed"; then
        echo "FAIL: reported success after failed validity query" >&2; exit 1
    fi
}

setup_nixos_push() {
    local work=${WORK} setup_nixos="$EXAMPLES_ROOT/bin/setup-nixos"
    local mock="$work/mock" PA PB PC out imports mode operation role
    export MOCK_LOG="$work/calls.log"
    export MOCK_TARGET_HAS="$work/target-has"
    export MOCK_NESTED="$work/nested"
    export MOCK_SIZES="$work/sizes"
    export MOCK_DEPS="$work/deps"

    fail() { echo "FAIL: $1" >&2; exit 1; }
    mkdir -p "$mock"
    PA=/nix/store/paaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-package-a
    PB=/nix/store/pbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-package-b
    PC=/nix/store/pccccccccccccccccccccccccccccccc-package-c
    printf '%s\n' "$PA" > "$MOCK_TARGET_HAS"
    printf '%s\n' "$PB" > "$MOCK_NESTED"
    {
        printf '%s\t%s\n' "$PA" 1000000
        printf '%s\t%s\n' "$PB" 1000000
        printf '%s\t%s\n' "$PC" 1000000
    } > "$MOCK_SIZES"
    printf '%s\n' "$PA" "$PB" "$PC" > "$MOCK_DEPS"

    cat > "$mock/ssh" <<'EOF'
#!/bin/bash
echo "SSH $*" >> "${MOCK_LOG:?}"
cmd="${!#}"
case "$cmd" in
    *"nix-store --import"*)
        data=$(cat)
        echo "IMPORT chars=${#data} first=${data%%$'\n'*}" >> "${MOCK_LOG:?}"
        if [[ "$cmd" == *'store = daemon'* ]]; then
            sed -n 's/^EXPORT-DATA //p' <<< "$data" >> "$MOCK_TARGET_HAS"
        fi
        exit 0 ;;
    *"--query --hash"*)
        cat > /dev/null; exit 0 ;;
    *"nix store ping"*)
        exit 0 ;;
    *"path-info --json"*)
        case "${MOCK_PROBE:-normal}" in
            ssh-failure) cat >/dev/null; exit 255 ;;
            query-failure) cat >/dev/null; printf '{}'; exit 123 ;;
            malformed) cat >/dev/null; printf '{'; exit 0 ;;
            partial) cat >/dev/null; printf '{}'; exit 0 ;;
            invalid-entry) cat >/dev/null; printf '{"bogus":true}'; exit 0 ;;
            array-nulls)
                jq -Rn '[inputs | if . == env.PA then {path: .} else null end]'
                exit 0 ;;
        esac
        nested=0
        case "$cmd" in *"store = /nix/store"*) nested=1 ;; esac
        printf '{'
        first=1
        while IFS= read -r p; do
            [ -n "$p" ] || continue
            [ "$first" = 1 ] || printf ','
            first=0
            if { [ "$nested" = 1 ] && grep -Fxq -- "$p" "${MOCK_NESTED:-/dev/null}"; } \
               || grep -Fxq -- "$p" "${MOCK_TARGET_HAS:-/dev/null}"; then
                printf '"%s":{"narSize":1000}' "$p"
            else
                printf '"%s":null' "$p"
            fi
        done
        printf '}' ;;
    *)
        exit 0 ;;
esac
EOF
    cat > "$mock/nix" <<'EOF'
#!/bin/bash
echo "NIX $*" >> "${MOCK_LOG:?}"
case "$*" in
    path-info*)
        printf '{'
        first=1
        for a in "$@"; do
            case "$a" in -*) continue ;; esac
            [ "$a" = path-info ] && continue
            sz=$(awk -F'\t' -v p="$a" '$1 == p { print $2; exit }' \
                "${MOCK_SIZES:-/dev/null}" 2>/dev/null)
            sz=${sz:-1000000}
            [ "$first" = 1 ] || printf ','
            first=0
            printf '"%s":{"narSize":%s}' "$a" "$sz"
        done
        printf '}' ;;
    *) exit 0 ;;
esac
EOF
    cat > "$mock/nix-store" <<'EOF'
#!/bin/bash
echo "NIX-STORE $*" >> "${MOCK_LOG:?}"
case "$1" in
    --query)
        cat "${MOCK_DEPS:?}"
        exit 0 ;;
    -qR)
        shift
        for p in "$@"; do echo "$p"; done
        cat "${MOCK_DEPS:-/dev/null}" 2>/dev/null
        exit 0 ;;
    --export)
        shift
        for p in "$@"; do echo "EXPORT-DATA $p"; done
        exit 0 ;;
esac
exit 0
EOF
    chmod 755 "$mock/ssh" "$mock/nix" "$mock/nix-store"
    cat > "$mock/nixos-rebuild" <<'EOF'
#!/bin/bash
if [ -n "${MOCK_BUILT_CONFIG:-}" ]; then
    cp "${3#nixos-config=}" "$MOCK_BUILT_CONFIG"
fi
ln -s /nix/store/paaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-package-a result
EOF
    printf '#!/bin/bash\nexit 1\n' > "$mock/scp"
    chmod 755 "$mock/nixos-rebuild" "$mock/scp"
    printf '{}\n' > "$work/configuration.nix"
    export PATH="$mock:$PATH"

    if grep -n 'NIX_CONFIG="store = /nix/store"' "$setup_nixos" >/dev/null; then
        fail "script still sets the buggy path-valued store string"
    fi
    grep -q 'store = local' "$setup_nixos" || fail "store = local is not used"
    grep -q 'store = daemon' "$setup_nixos" || fail "store = daemon is not used"

    : > "$MOCK_LOG"
    out=$(NIX_PUSH_DAEMON=0 NIX_BATCH_MB=1 "$setup_nixos" push t@h "$PA" "$PB" "$PC" 2>&1) \
        || fail "daemonless push failed: $out"
    echo "$out" | grep -q "PUSH-CLOSURE-DONE t@h 2 paths" \
        || fail "wrong missing count: $out"
    if grep -q 'store = /nix/store' "$MOCK_LOG"; then
        fail "delivery dialed the target with the path-valued store string"
    fi
    grep -q 'store = local' "$MOCK_LOG" || fail "probe/import did not use store = local"
    if grep -Eq -- '-P8|sh -c' "$MOCK_LOG"; then
        fail "probe is not the serial batched form"
    fi
    grep -q "NIX-STORE --export $PB" "$MOCK_LOG" || fail "nested-store path not re-delivered"
    grep -q "NIX-STORE --export $PC" "$MOCK_LOG" || fail "absent path not delivered"
    if grep -q "NIX-STORE --export $PA" "$MOCK_LOG"; then
        fail "already-present path was re-exported"
    fi
    imports=$(grep -c '^IMPORT ' "$MOCK_LOG")
    [ "$imports" = 2 ] || fail "expected 2 bounded batches, got $imports"

    local args
    for mode in ssh-failure query-failure malformed partial invalid-entry; do
      for operation in push build-push; do
        : > "$MOCK_LOG"
        args=(push t@h "$PA" "$PB" "$PC")
        if [ "$operation" = build-push ]; then
            args=(build-push "$work/configuration.nix" fixture t@h)
        fi
        if out=$(MOCK_PROBE="$mode" "$setup_nixos" "${args[@]}" 2>&1); then
            fail "accepted $mode probe in $operation"
        fi
        echo "$out" | grep -q 'ERROR: .*validity probe' || fail "no probe error: $out"
        if grep -Eq '^NIX-STORE --export|^IMPORT ' "$MOCK_LOG"; then
            fail "$mode probe triggered transfer"
        fi
      done
    done
    : > "$MOCK_LOG"
    out=$(export PA; MOCK_PROBE=array-nulls "$setup_nixos" push t@h "$PA" "$PB" "$PC" 2>&1) \
        || fail "array null probe failed: $out"
    echo "$out" | grep -q 'PUSH-DAEMON-DONE t@h 2 paths' || fail "array missing count: $out"
    if grep -q "NIX-STORE --export $PA" "$MOCK_LOG"; then
        fail "array probe re-exported present path"
    fi
    : > "$MOCK_LOG"
    out=$("$setup_nixos" build-push "$work/configuration.nix" fixture t@h 2>&1) \
        || fail "build-push with normal nulls failed: $out"
    echo "$out" | grep -q 'DELIVERED ' || fail "build-push did not complete: $out"
    if grep -q "NIX-STORE --export $PA" "$MOCK_LOG"; then
        fail "build-push re-exported present path"
    fi

    if [[ -f "$EXAMPLES_ROOT/etc/nixos/configuration.nix" ]]; then
        for role in ui server; do
            MOCK_BUILT_CONFIG="$work/built-$role.nix" \
                "$setup_nixos" build-push "$role" fixture t@h >/dev/null 2>&1 \
                || fail "legacy $role alias failed"
            cmp "$work/built-$role.nix" "$EXAMPLES_ROOT/etc/nixos/configuration.nix" \
                || fail "$role configuration was rendered instead of copied"
        done
    fi
    printf '{ networking.hostName = "$INITOS_HOSTNAME"; }\n' > "$work/legacy.nix"
    if "$setup_nixos" build-push "$work/legacy.nix" fixture t@h >"$work/legacy.log" 2>&1; then
        fail "legacy hostname placeholder was accepted"
    fi
    grep -q 'hostname belongs to installation' "$work/legacy.log" \
        || fail "missing hostname migration guidance"

    unset NIX_PUSH_DAEMON
    printf '%s\n' "$PA" > "$MOCK_TARGET_HAS"
    sed -i "1s/1000000/2147483648/" "$MOCK_SIZES"
    : > "$MOCK_LOG"
    out=$("$setup_nixos" push t@h "$PA" "$PB" "$PC" 2>&1) \
        || fail "daemon push failed: $out"
    echo "$out" | grep -q "PUSH-DAEMON-DONE" || fail "no daemon marker: $out"
    if grep -Eq 'store = (local|/nix/store)|remount|/proc/mounts' "$MOCK_LOG"; then
        fail "daemon push used direct-store operations"
    fi
    grep -q 'store = daemon.*path-info --json' "$MOCK_LOG" || fail "probe did not use daemon"
    grep -Fxq "NIX-STORE --export $PB $PC" "$MOCK_LOG" || fail "wrong export list"
    imports=$(grep -c '^IMPORT ' "$MOCK_LOG")
    [ "$imports" = 1 ] || fail "daemon push must be one serial import, got $imports"
    grep -q -- '--query --hash' "$MOCK_LOG" || fail "daemon push did not verify outputs"
    : > "$MOCK_LOG"
    out=$("$setup_nixos" push t@h "$PA" "$PB" "$PC" 2>&1) || fail "retry failed: $out"
    grep -q 'PUSH-DAEMON-DONE t@h 0 paths' <<< "$out" || fail "retry was not a no-op: $out"
    if grep -Eq '^NIX-STORE --export|^IMPORT |^NIX path-info' "$MOCK_LOG"; then
        fail "retry attempted a transfer"
    fi

    printf '%s\t%s\n' "$PA" 2147483648 > "$MOCK_SIZES"
    : > "$MOCK_TARGET_HAS"
    : > "$MOCK_LOG"
    if ! out=$(NIX_PUSH_DAEMON=1 "$setup_nixos" push t@h "$PA" 2>&1); then
        fail "large daemon transfer failed: $out"
    fi
    grep -q '^IMPORT ' "$MOCK_LOG" || fail "large closure was not imported"
    ! grep -q '^NIX path-info' "$MOCK_LOG" || fail "daemon push queried local NAR sizes"
    return 0
}

cli_boundaries() {
    if bash "$EXAMPLES_ROOT/bin/setup-nixos" configuration.nix hostname root@invalid; then
        echo "FAIL: implicit builder deployment accepted"; exit 1
    fi
    sed -n '/^main() {/,/^# Machine-side/p' "$EXAMPLES_ROOT/bin/setup-nixos" > "$WORK/main"
    ! grep -Eq 'run_upgrade|switch-to-configuration|efibootmgr|systemctl reboot' "$WORK/main"
}

SUITE_ARGS=("$@")
run_suite_cases nixos_push local_etc push_daemon setup_nixos_push cli_boundaries

#!/usr/bin/env bash
# Test the real launcher using any existing readable host mountpoint.
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
: "${VM_TREE:?set VM_TREE to a readable host mountpoint}"
: "${VIRT_ROOTFS:?set VIRT_ROOTFS to a sidecar with initos-init-vm}"
work=$(mktemp -d "${TMPDIR:-/tmp/opencode}/mounted-startup.XXXXXX")
trap 'rm -rf "$work"' EXIT
export POD=mounted-test WORK="$work/launcher" VM_STATE_DIR="$work/state" VM_HOOKS=1 VM_MESH=0
mkdir "$VM_STATE_DIR"
cat > "$VM_STATE_DIR/init" <<'EOF'
#!/opt/busybox/bin/sh
set -eu
mountpoint -q "$INITOS_VM_STATE"
mountpoint -q "$INITOS_VM_TREE"
awk -v tree="$INITOS_VM_TREE" '$2 == tree && $4 ~ /(^|,)ro(,|$)/ {ok=1} END {exit !ok}' /proc/mounts
boots=0
if [ -f "$INITOS_VM_STATE/boots" ]; then
    boots=$(cat "$INITOS_VM_STATE/boots")
fi
echo "$((boots + 1))" > "$INITOS_VM_STATE/boots"
echo init > "$INITOS_VM_STATE/order"
EOF
cat > "$VM_STATE_DIR/run" <<'EOF'
#!/opt/busybox/bin/sh
set -eu
[ "$(cat "$INITOS_VM_STATE/order")" = init ]
echo run >> "$INITOS_VM_STATE/order"
echo 'VM startup hooks PASS'
EOF
chmod 755 "$VM_STATE_DIR"/{init,run}
for boot in 1 2; do
    timeout 30 "$repo/vm/bin/vrun" start_mounted > "$work/console" 2>&1 || {
        cat "$work/console"
        exit 1
    }
    cat "$work/console"
    grep -Fq 'VM startup hooks PASS' "$work/console"
    [[ $(cat "$VM_STATE_DIR/order") == $'init\nrun' ]]
    [[ $(cat "$VM_STATE_DIR/boots") == "$boot" ]]
done

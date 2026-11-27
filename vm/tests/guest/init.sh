#!/opt/busybox/bin/sh
set -eu
mountpoint -q "$INITOS_VM_STATE"
mountpoint -q "$INITOS_VM_TREE"
[ -x /opt/initos/bin/initos ]
for fs in /proc /sys /dev /run /tmp; do
  mountpoint -q "$fs"
done
awk '$2 == "/" && $3 == "erofs" && $4 ~ /(^|,)ro(,|$)/ {ok=1} END {exit !ok}' /proc/mounts
if [ "$(cat "$INITOS_VM_STATE/expect_ro")" = 1 ]; then
  awk -v tree="$INITOS_VM_TREE" '$2 == tree && $4 ~ /(^|,)ro(,|$)/ {ok=1} END {exit !ok}' /proc/mounts
fi
echo init > "$INITOS_VM_STATE/order"

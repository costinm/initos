#!/opt/busybox/bin/sh
set -eu
[ "$(cat "$INITOS_VM_STATE/order")" = init ]
echo run >> "$INITOS_VM_STATE/order"
ip link show lo | grep -q UP
if [ -s "$INITOS_VM_STATE/expected.sha256" ]; then
  while IFS=' ' read -r want rel; do
    [ -n "$rel" ] || continue
    got=$(sha256sum < "$INITOS_VM_TREE/$rel")
    got=${got%% *}
    echo "INITOS-VM-TEST: sha256 $rel $got"
    if [ "$want" != "-" ] && [ "$got" != "$want" ]; then
      echo "INITOS-VM-TEST: sha256 mismatch for $rel (want $want got $got)" >&2
      exit 1
    fi
  done < "$INITOS_VM_STATE/expected.sha256"
else
  probe_file=$(find "$INITOS_VM_TREE" -maxdepth 5 -type f -size +4k -print -quit)
  [ -n "$probe_file" ] || { echo "INITOS-VM-TEST: no file >4k in $INITOS_VM_TREE" >&2; exit 1; }
  got=$(sha256sum < "$probe_file")
  got=${got%% *}
  echo "INITOS-VM-TEST: sha256 ${probe_file#"$INITOS_VM_TREE"/} $got"
fi
echo PASS > "$INITOS_VM_STATE/result"
echo "INITOS-VM-TEST: uptime $(cut -d' ' -f1 /proc/uptime)s PASS"

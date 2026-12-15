# Push an InitOS boot upgrade over SSH

This guide assumes an existing installation with STATE mounted at `/z`,
EFI partitions `101` and `102`, and `efibootmgr` on the host. For a new disk,
see [fresh installation](2-boot-install.md). Use a release signed by a key
enrolled on the target.

Run the copy from the control plane or signer. To pull from a registry on
the host instead, see [Upgrade from OCI](2-boot-upgrade-oci.md).

## Upgrade from a copied release

Use the latest compatible [packed signed release](1-sign.md) and its matching
tools. Set `HOST` to the target’s root SSH alias, `PACKED` and `SIGNER` to the
local outputs, and `TOOLS` to a fresh path on the target:

```sh
TOOLS=/z/initos/tmp-tools
ssh "$HOST" "mkdir -p /z/initos/boot-cfs/objects '$TOOLS/bin'"
rsync -aO --ignore-existing --partial-dir=.rsync-partial \
  "$PACKED/img/composefs/objects/" "$HOST:/z/initos/boot-cfs/objects/"
rsync -a "$PACKED/img/slot.links" "$HOST:$TOOLS/slot.links"
rsync -a "$SIGNER/bin/initos-installer" "$SIGNER/bin/initos" "$HOST:$TOOLS/bin/"
```

On the target as root, link the inactive slot from the manifest and enable
fs-verity on any newly transferred CAS objects:

```sh
bash "$TOOLS/bin/initos-installer" prepare-slot /z/initos --manifest "$TOOLS/slot.links" --yes
"$TOOLS/bin/initos" verity-enable /z/initos/boot-cfs/objects
```

On NixOS, use the native `mountpoint` (put `/run/current-system/sw/bin`
first in `PATH`) when STATE is mounted through a bind mount.

The boot image also includes
[`composefs-sync`](https://github.com/costinm/nix-composefs#sync-over-ssh-or-sockets-composefs-sync)
for signed ComposeFS refs and their missing objects. It transfers a ref; it
does not install an EFI slot. Warm-cache trials still need the normal slot
preparation and signature checks.

## Write the prepared slot

Set `VFAT` to the printed image path and `ESP` to the matching, unmounted
EFI partition. Check the destination, `64M` size, partition number, and empty
`MOUNTPOINTS` before writing (`PARTTYPE` is normally the EFI System Partition GUID
`c12a7328-f81f-11d2-ba4b-00a0c93ec93b`, or `0fc63daf-8483-4772-8e79-3d69d8477de4`
on some older partitions).

```sh
lsblk -o PATH,SIZE,PARTN,PARTTYPE,MOUNTPOINTS "$ESP"
dd if="$VFAT" of="$ESP" bs=4M conv=fsync
```

## Boot the new slot once

For a headless host, use `efibootmgr -v` to find the entry whose GPT path
matches the prepared EFI partition. Set `BOOT_ENTRY` to its four-digit
number (`0102` for the usual slot 102 entry).

```sh
efibootmgr -n "$BOOT_ENTRY"
systemctl reboot
```

After reconnecting, verify `BootCurrent`, host slots, and mesh supervisor health
on the target with `setup-initos-host host_status` and
`setup-initos-host mesh_status`.

## Promote canary to stable

On long-running hosts, keep **101 stable** and **102 canary**, with stable
first in `BootOrder`. Test each new canary with `BootNext`, not a permanent
order change. Once 102 is tested and running, clone it to the unmounted
slot 101 ESP (`ESP101`); this copies both the STATE slot and EFI image:

```sh
efibootmgr -v
bash "$TOOLS/bin/initos-installer" install-slot /z 101 "$ESP101" \
  --clone-slot /z/initos/102 --yes
efibootmgr -o 0101,0102
```

Use the actual firmware entry IDs if they differ. Before installing the
next canary, reboot into 101 and confirm `BootCurrent` points there. Then
102 is safe to overwrite. On development hosts, alternate slots instead.

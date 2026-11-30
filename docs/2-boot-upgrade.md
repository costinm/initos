# Upgrade InitOS boot

This guide assumes an existing installation with STATE mounted at `/z`,
EFI partitions `101` and `102`, and `efibootmgr` on the host. For a new disk,
see [fresh installation](2-boot-install.md). Use a release signed by a key
enrolled on the target.

Use [rsync to copy the packed release](#upgrade-from-a-copied-release) or
[use an available OCI release](#upgrade-a-running-host-from-oci). See
[OCI publication](oci-images.md#publish-the-exported-release) to publish one.
Both paths end with the same [EFI partition write](#write-the-prepared-slot).

## Get the installer tools

If `/mnt/initos/opt/initos/bin/setup-initos-host` already supports
`prepare_oci`, set `TOOLS=/mnt/initos/opt/initos` and skip the download.
Fetch a bundle when you need newer tools than the booted slot provides.

As root, set `SIGNER_IMAGE` to an independently trusted signer image
**by digest** that includes `initos-installer.tar.gz`. Use the host’s
existing `regctl` and registry configuration. Extract into a fresh
directory. Set `TOOLS` to the absolute path you want to use, for example
`/z/initos/installer/tools-<version>`.

```sh
mkdir -p "$(dirname "$TOOLS")"
mkdir "$TOOLS"
regctl image get-file "$SIGNER_IMAGE" /initos-installer.tar.gz "$TOOLS/installer.tar.gz"
tar -xzf "$TOOLS/installer.tar.gz" -C "$TOOLS"
```

You can also copy an already-extracted, trusted bundle from another
machine: `rsync -a "$SOURCE_TOOLS/" "root@$HOST:$TOOLS/"`. Use the
destination path as `TOOLS` on the target.

## Upgrade a running host from OCI

On the target as root, set `REF` to the signed release tag. The installer
verifies it using the enrolled UEFI `db` and follows `/z/initos/next`.
If the firmware objects are already present, it skips the firmware download.
Otherwise it fetches missing layers, reusing layers recorded by earlier
successful OCI upgrades.

```sh
"$TOOLS/bin/setup-initos-host" prepare_oci "$REF"
```

## Upgrade from a copied release

After [building and packing locally](1-sign.md#build-and-sign-locally-for-development),
sync only missing CAS objects directly into `/z/initos/boot-cfs/objects/` and
transfer the slot manifest and tools over trusted SSH. Set `HOST` to the target
and `TOOLS` to a fresh absolute staging path on that host (for example
`/z/initos/tmp-tools`).

```sh
ssh "root@$HOST" "mkdir -p /z/initos/boot-cfs/objects '$TOOLS/bin'"
rsync -aO --no-owner --no-group --ignore-existing \
  target/packed/img/composefs/objects/ "root@$HOST:/z/initos/boot-cfs/objects/"
rsync -aO --no-owner --no-group \
  target/packed/img/slot.links "root@$HOST:$TOOLS/slot.links"
rsync -aO --no-owner --no-group \
  target/nix/signer/bin/initos-installer target/nix/signer/bin/initos \
  "root@$HOST:$TOOLS/bin/"
```

On the target as root, link the inactive slot from the manifest and enable
fs-verity on any newly transferred CAS objects:

```sh
bash "$TOOLS/bin/initos-installer" prepare-slot /z/initos --manifest "$TOOLS/slot.links" --yes
"$TOOLS/bin/initos" verity-enable /z/initos/boot-cfs/objects
```

The same direct-CAS transfer (`rsync -aO --no-owner --no-group --ignore-existing`)
followed by `initos verity-enable <STORE>/objects` works for immutable OS and
profile composefs stores under `/z/composefs/objects`. `verity-enable` records a
`v2` stat snapshot of the `256` bucket directories (`ino`, `ctime`, `mtime`,
`size`) in `<STORE>/.verity-ready`, skipping unchanged buckets automatically while
verifying newly added or modified buckets even if `mtime` is older; pass `--full`
to re-audit all buckets.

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

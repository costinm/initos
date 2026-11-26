# Upgrade InitOS boot

This guide assumes an existing installation with STATE mounted at `/z`,
EFI partitions `101` and `102`, and `efibootmgr` on the host. For a new disk,
see [fresh installation](2-boot-install.md). Use a release signed by a key
enrolled on the target.

For development, [copy the packed release with rsync](#upgrade-from-a-copied-release).
For a release, test the [OCI path](#upgrade-a-running-host-from-oci) in QEMU
and on a canary before rolling out the same release to the fleet.
Both paths end with the same [EFI partition write](#write-the-prepared-slot).

## Get the installer tools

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

```sh
"$TOOLS/bin/setup-initos-host" prepare_oci "$REF"
```

## Upgrade from a copied release

After [building and packing locally](1-sign.md#build-and-sign-locally-for-development),
transfer the packed directory and the installer over trusted SSH. Set `HOST`
to the target, and `RELEASE` and `TOOLS` to fresh absolute destination paths
on that host, with their parent directories already present.

```sh
rsync -aH target/release/ "root@$HOST:$RELEASE/"
rsync -a target/initos/bin/initos-installer "root@$HOST:$TOOLS/"
```

On the target as root, use the copied paths and the host’s Bash and `rsync`.
`prepare-slot` is a copy-only operation: use a packed release you trust.

```sh
bash "$TOOLS/initos-installer" prepare-slot /z/initos --release "$RELEASE" --yes
```

## Write the prepared slot

Set `VFAT` to the printed image path and `ESP` to the matching, unmounted
EFI partition. Check the destination and size before writing.

```sh
lsblk -o PATH,SIZE,PARTN,PARTTYPE,MOUNTPOINTS "$ESP"
dd if="$VFAT" of="$ESP" bs=4M conv=fsync
```

Select the prepared slot in firmware on the next reboot. Verify
`BootCurrent` and host access after boot.

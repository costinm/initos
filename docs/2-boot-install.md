# Install InitOS boot on a new disk

> Installing on top of an existing running Linux system or upgrading an older InitOS slot? See [Install or upgrade on an existing system](2-install-existing.md).

[Copy a signed release from the signer](#install-from-a-copied-release),
or [use an available OCI release](#prepare-slot-101-from-oci). Enroll the
signer’s public `db` certificate in firmware. To publish a release, see
[OCI publication](oci-images.md#publish-the-exported-release).

## Create the USB installer

Use a trusted, UEFI-bootable Linux live image with `sgdisk`, `partprobe`,
`udevadm`, ext4 utilities, and `efibootmgr`. For OCI, it also needs Podman
or `regctl`; for a direct copy, it needs `rsync`. On the workstation,
set `ISO` to the live image and `USB` to the **whole USB device**. Unmount its
partitions first. This overwrites the USB.

```sh
lsblk -o PATH,SIZE,MODEL,TRAN,MOUNTPOINTS
sudo dd if="$ISO" of="$USB" bs=4M conv=fsync status=progress
```

## Boot from USB

Select the USB’s UEFI entry in the firmware boot menu and work as root.
Identify the **internal disk**, not the USB, and set `DISK`:

```sh
lsblk -o PATH,SIZE,MODEL,PARTN,PARTLABEL,MOUNTPOINTS
```

For a direct copy, rsync `$PACKED/img/composefs/objects/`, `$PACKED/img/slot.links`,
and `$SIGNER/bin/{initos-installer,initos}` into the live environment (`$TOOLS`)
and set `INSTALLER="$TOOLS/bin/initos-installer"`.

For OCI with Podman, set `REF` to the signed release tag and
`SIGNER_IMAGE` to an independently trusted tools image:

```sh
INSTALLER=/tmp/initos-installer
podman pull "$SIGNER_IMAGE"
podman run --rm --network=none --entrypoint /bin/cat "$SIGNER_IMAGE" \
  /opt/initos/bin/initos-installer > "$INSTALLER"
```

Without Podman, [get the installer tools](#get-the-installer-tools).

### Get the installer tools

Set `SIGNER_IMAGE` to a trusted tools image by digest, `REF` to the signed
release, and `TOOLS` to a fresh absolute path:

```sh
mkdir -p "$TOOLS"
regctl image get-file "$SIGNER_IMAGE" /initos-installer.tar.gz "$TOOLS/installer.tar.gz"
tar -xzf "$TOOLS/installer.tar.gz" -C "$TOOLS"
INSTALLER="$TOOLS/bin/initos-installer"
```

For an existing disk with an incompatible updater, skip partition creation.
Use the new tools to prepare the inactive slot:

```sh
"$TOOLS/bin/setup-initos-host" prepare_oci "$REF"
```

Write the printed image to the matching inactive ESP, then
[boot it](2-boot-upgrade.md#upgrade).

## Create the three partitions

| GPT number | Name | Purpose |
| --- | --- | --- |
| 101 | InitOS 101 | 64 MiB EFI System Partition for the first boot slot |
| 102 | InitOS 102 | 64 MiB EFI System Partition for the alternate boot slot |
| 1 | STATE | ext4 with `encrypt` and `verity`, mounted at `/z` |

Initialize GPT with `sgdisk --clear "$DISK"` **only on a confirmed blank disk**.
Run these in order. Set `STATE_PART` to the STATE device shown by `lsblk`
before mounting it.

```sh
bash "$INSTALLER" efi-partitions "$DISK" --yes
bash "$INSTALLER" state-partition "$DISK" --yes
lsblk -o PATH,PARTN,PARTLABEL,LABEL "$DISK"
bash "$INSTALLER" mount "$STATE_PART" /z --yes
```

## Install from a copied release

With STATE mounted and the boot CAS objects and installer tools copied into the
live environment, prepare slot `101` explicitly from `$TOOLS/slot.links` and
enable fs-verity (use `--release "$RELEASE"` instead if you copied a full
`target/packed` directory):

```sh
mkdir -p /z/initos/boot-cfs/objects
bash "$INSTALLER" prepare-slot /z/initos 101 --manifest "$TOOLS/slot.links" --yes
"$TOOLS/bin/initos" verity-enable /z/initos/boot-cfs/objects
```

## Prepare slot 101 from OCI

```sh
mkdir -p /z/initos
podman run --rm --entrypoint /opt/initos/bin/setup-initos-host \
  -v /z/initos:/z/initos \
  -v /sys/firmware/efi/efivars:/efi:ro -e INITOS_EFI_PATH=/efi \
  "$SIGNER_IMAGE" prepare_oci "$REF" --first-install
```

Without Podman, run `"$TOOLS/bin/setup-initos-host" prepare_oci "$REF" --first-install`.

## Write the EFI partition

After either path reports `Prepared slot 101`, set `ESP101` to partition
101 on the internal disk and confirm it is unmounted. The signed VFAT
image provides the EFI filesystem.

```sh
lsblk -o PATH,SIZE,PARTN,PARTTYPE,MOUNTPOINTS "$ESP101"
dd if=/z/initos/101/boot-initos-signed.vfat of="$ESP101" bs=4M conv=fsync
```

## Register and boot

Create the two EFI entries with the host’s `efibootmgr`. If entry numbers
`0101` or `0102` are already in use, check their device paths before proceeding.

```sh
efibootmgr -v
efibootmgr --create-only --disk "$DISK" --part 101 --bootnum 0101 --label 'InitOS 101' --loader '\EFI\BOOT\BOOTX64.EFI'
efibootmgr --create-only --disk "$DISK" --part 102 --bootnum 0102 --label 'InitOS 102' --loader '\EFI\BOOT\BOOTX64.EFI'
```

Remove the USB and select **InitOS 101** in firmware. If `STATE` has not yet been
provisioned and unlocked, locked-STATE fallback enters the verified local recovery
shell (`initos-login`); follow the encrypted `STATE` provisioning prompt to
create `/z/c` and retain the recovery password. InitOS creates
`/run/initos/next -> /z/initos/102` when it boots slot 101.

Once `STATE` is provisioned and unlocked, normal boot expects at least one
distro root under `/z/c/roots` with a standard `/sbin/init` or systemd
(an empty `/z/c/roots` fails closed with `no executable distro init`). Stage any
Linux rootfs there—or follow the optional [NixOS root example](3-root-nixos.md)
or `examples/bin/setup-deb`—or boot explicitly with
`INITOS_ROOT=Recovery` or `INITOS_ROOT=mesh-init`. Press `r` during early
boot for direct root recovery. For mesh SSH, provision
`/home/ssh-mesh/.ssh/authorized_keys`.

## Manual disk setup

On a confirmed blank GPT disk, the standard-tool equivalent of partitioning
is below. Let the kernel discover the partitions before continuing.

```sh
sgdisk -n 101:0:+64M -t 101:EF00 -c '101:InitOS 101' \
  -n 102:0:+64M -t 102:EF00 -c '102:InitOS 102' \
  -n 1:0:0 -t 1:8300 -c 1:STATE "$DISK"
partprobe "$DISK"
udevadm settle
lsblk -o PATH,PARTN,PARTTYPE,PARTLABEL "$DISK"
```

Set `STATE_PART` to the **new** partition 1 from `lsblk`. Formatting
destroys anything on that partition.

```sh
mkfs.ext4 -b 4096 -O encrypt,verity,^inline_data -L STATE "$STATE_PART"
mkdir -p /z
mount "$STATE_PART" /z
```

Then prepare slot 101 [from OCI](#prepare-slot-101-from-oci) or
[from a copied release](#install-from-a-copied-release), write the EFI
partition, and [register and boot](#register-and-boot).

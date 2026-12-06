# Migrate NixOS to InitOS

Keep legacy NixOS as the default until the InitOS boot works. Device names
below are examples. Run target commands as root.

On a typical install, partition 1 is the legacy EFI System Partition and
partition 2 is the main ext4 root. For example: `/dev/sda1` is mounted at
`/boot`, and `/dev/sda2` is mounted at `/` in NixOS and at `/z` in InitOS.
Use `lsblk` to confirm your layout.

## 1. Make room for EFI slots

```sh
lsblk -o PATH,SIZE,FSTYPE,UUID,PARTLABEL,PARTUUID,MOUNTPOINTS
sfdisk --dump "$DISK" > "$BACKUP/partitions.sfdisk"
tar -C /boot -cf "$BACKUP/boot.tar" .
efibootmgr -v
```

Keep the legacy ESP start and IDs. If space is tight, remove stale boot
generations and resize FAT offline before shortening its partition.
Leave root and swap in place. Use two aligned, free ranges of 64 MiB
each for GPT partitions **101/102**. Set `START101`/`END101` and
`START102`/`END102` to their inclusive sector bounds:

```sh
sfdisk --list-free "$DISK"
sgdisk --new="101:$START101:$END101" --typecode=101:ef00 --change-name='101:InitOS 101' \
       --new="102:$START102:$END102" --typecode=102:ef00 --change-name='102:InitOS 102' "$DISK"
```

Check that legacy NixOS still boots.

## 2. Prepare STATE and install slot 101

`STATE_PART` is the existing ext4 partition that InitOS will mount at
`/z` (for example, `/dev/sda2`). `STATE_NUM` is its GPT partition number
on `DISK` (`2` in this example). Name it `STATE` in GPT without changing
its filesystem label or UUID. Run the ext4 commands with it unmounted:

```sh
sgdisk --change-name="${STATE_NUM}:STATE" "$DISK"
e2fsck -f "$STATE_PART"
tune2fs -O encrypt,verity "$STATE_PART"
```

Boot legacy NixOS. If its root is STATE, bind it at `/z`:

```sh
mkdir -p /z /mnt/initos
mount --bind / /z
mkdir -p /z/initos/boot-cfs/objects
```

On the builder, use the packed release's `img` directory (`IMG`) and
matching signer tools (`SIGNER`). Retry rsync if interrupted:

```sh
rsync -aO --ignore-existing --partial-dir=.rsync-partial \
  "$IMG/composefs/objects/" "$HOST:/z/initos/boot-cfs/objects/"
rsync -a "$IMG/slot.links" "$SIGNER/bin/initos-installer" "$HOST:/z/initos/"
```

On the target, set `ESP101` to the new, unmounted slot 101:

```sh
bash /z/initos/initos-installer prepare-slot /z/initos 101 --manifest /z/initos/slot.links --yes
mount -t erofs -o loop,ro /z/initos/101/initos.erofs /mnt/initos
/mnt/initos/opt/initos/bin/initos verity-enable /z/initos/boot-cfs/objects
dd if=/z/initos/101/boot-initos-signed.vfat of="$ESP101" bs=4M conv=fsync
efibootmgr --create-only --disk "$DISK" --part 101 --label 'InitOS 101' --loader '\EFI\BOOT\BOOTX64.EFI'
```

Leave slot 102 empty. For Secure Boot key setup, see
[signing](../docs/1-sign.md#create-signing-keys-on-first-use) and
[enrollment](../docs/key-rotation.md#add-the-new-key). Skip enrollment
for an unverified test boot.

## 3. Provision `/c` and migrate homes

Enter the recovery password at the console:

```sh
/mnt/initos/opt/initos/bin/initos init-c /z
rsync -aHAXx --numeric-ids /home/system/ /z/c/home/system/
rsync -aHAXx --numeric-ids /root/ /z/c/home/root/
```

Stop home writers before copying. Adapt `system` to the legacy username.
Keep the originals. If `/z/nix` and `/nix` are the same directory, share
the existing store without moving or encrypting it:

```sh
ln -s ../nix /z/c/nix
```

## 4. Stage the NixOS roots

Import the legacy config in a separate NixOS variant. Disable its
bootloader, EFI writes and initrd; replace its filesystem declarations
with a dummy tmpfs `/`. Build without activating:

```sh
mkdir -p target
OUT=target/nixos-roota
nix build --impure --expr '(import <nixpkgs/nixos> {}).system' \
  -I "nixos-config=$VARIANT" -o "$OUT"
SYSTEM=$(readlink -e "$OUT")
```

Use [writable-root staging](../docs/3-root-nixos.md#create-a-writable-root-once)
with `ROOTA` as the root. While legacy NixOS owns the `system` profile, use
a [separate profile](multiple-roots.md) for `ROOTA`.

```sh
ROOT=/z/c/roots/ROOTA
mkdir -p "$ROOT"/lib/modules "$ROOT"/lib/firmware "$ROOT"/etc/ssh "$ROOT"/var/lib
cp -a /etc/passwd /etc/group /etc/shadow "$ROOT/etc/"
cp -a /etc/ssh/ssh_host_* "$ROOT/etc/ssh/"
cp -a /var/lib/nixos "$ROOT/var/lib/"
mkdir -p "$ROOT/etc/NetworkManager"
cp -a /etc/NetworkManager/system-connections "$ROOT/etc/NetworkManager/"
```

For password login, copy `/etc/shadow` with the matching `/etc/passwd`
and `/etc/group`, or initialize the user’s password. Check authorized
keys separately. Leave the legacy system profile unchanged.

If you missed the password setup, press `r` for recovery and authenticate
with the STATE password. After the target root has activated at least
once, set a separate login password inside that root:

```sh
ROOT=/z/c/roots/ROOTA
PROFILE=/nix/var/nix/profiles/system
mount --bind /z/c/nix "$ROOT/nix"
mount --bind /dev "$ROOT/dev"
chroot "$ROOT" "$PROFILE/sw/bin/passwd" system
umount "$ROOT/dev"
umount "$ROOT/nix"
```

Use that root’s named profile if it has one, and bind `/z/nix` instead
if it uses a [separate OS store](nixos-split-stores.md).

### Before the first boot

Carry over login and SSH access. On a cross-distro migration, preserve
the needed shadow entries and declare matching users and IDs in NixOS;
don’t import the old distro’s service accounts. For example, on a fresh
target root, merge matching entries into its existing shadow instead of
replacing the file (its system accounts must stay):

```sh
(umask 077
 grep -E '^(root|system|build):' /etc/shadow | while IFS= read -r e; do
   u=${e%%:*}
   if grep -q "^$u:" "$ROOT/etc/shadow"; then
     sed -i "s|^$u:.*|$e|" "$ROOT/etc/shadow"
   else
     echo "$e" >> "$ROOT/etc/shadow"
   fi
 done)
```

To set a password without carrying one over, mint a SHA-512-crypt hash
(`openssl passwd -6`) and place it in the account’s shadow entry.

Keep SSH host keys and confirm authorized keys are installed or in the
shared home. Locked accounts still need a separate login password if
they’ll use the console.

```sh
ip -br addr
ip route
ip -6 route
bridge link
```

Translate interfaces, bridges, addresses, gateways and DNS into the new
NixOS config. Copy saved Wi-Fi profiles if used. Add `bridge-utils` and
`ifupdown-ng` if you need `brctl`, `ifup`, or `ifdown`; don’t run ifupdown
and NixOS networking on the same interfaces.

## 5. Test boots

Boot legacy normally. For each InitOS test, select **InitOS 101** once
in firmware or use `efibootmgr -n "$ENTRY101"`. Press a key before the
STATE password prompt to open the boot menu. Enter the password
and test `ROOTA` and `mesh-init` (standalone). Press `r` early
to test the direct authenticated root console.
Check login, `/nix`, homes, Wi-Fi and SSH on the migrated root.
The root login still uses STATE; use separate boot media for offline repair.

## Wi-Fi

A saved profile pinned to `wlp…` needs InitOS’s `wlan0`:

```sh
nmcli connection modify "$PROFILE" connection.interface-name wlan0 \
  802-11-wireless.powersave 2
nmcli connection up "$PROFILE"
```

Set `networking.networkmanager.wifi.powersave = false;` in NixOS.

## After migration

Use the [Xfce before/after example](../examples/xfce/after/configuration.nix):
import `initos-kernel.nix` into the migrated config. It leaves the desktop
and NetworkManager alone; InitOS supplies the kernel, modules, and firmware.

Keep the separate `ROOTA` profile while legacy NixOS still needs the
standard system profile. Once retiring legacy NixOS, boot a release
that supports the standard profile. From the primary InitOS NixOS root,
archive the old root's configuration and service data into encrypted STATE:

```sh
BACKUP=/z/c/backup/nixos-orig
mkdir -p "$BACKUP"
rsync -aHAXx --numeric-ids /z/etc /z/var "$BACKUP/"
```

Then replace the standard NixOS generation and drop the per-root override:

```sh
nixos-rebuild switch
```

Remove any override for the primary root (including an old
`/etc/initos/nixos-profile`).
`ROOTA` then boots `/nix/var/nix/profiles/system` by default. For optional
boot settings, see [Multiple roots](multiple-roots.md).

Check login, Wi-Fi, and SSH after activation. Retire the legacy boot entry
only after InitOS is confirmed as the default. Once you no longer need the
legacy root, run this **from the migrated InitOS root**, not from legacy
NixOS. Verify the archive and the encrypted home copies, save any
`/z/srv` data, and unmount anything at or under these paths first:

```sh
/mnt/initos/opt/busybox/bin/chattr -i /z/var/empty
rm -rf --one-file-system -- /z/bin /z/sbin /z/lib /z/lib64 /z/usr /z/etc /z/var \
  /z/boot /z/dev /z/proc /z/sys /z/srv /z/run /z/root /z/home/*
fstrim -v /z
```

This leaves `/z/nix`, `/z/initos`, and `/z/c` alone.
Remove an old disk only
if neither STATE nor `/nix` is on it. On an in-place migration, keep the disk
and reclaim **only the old, unmounted EFI partition** (not 101 or 102):

```sh
efibootmgr -b "$LEGACY_ENTRY" -B
sgdisk --typecode="${LEGACY_ESP_NUM}:8200" "$DISK"
mkswap "$LEGACY_ESP"
blkid "$LEGACY_ESP"
```

Add the new swap UUID to `swapDevices` in NixOS. Use
`randomEncryption.enable = true` for swap that can hold decrypted data.

On channel-based NixOS, use `nix-channel --update nixos` before rebuilding
to update packages. Set `nix.package = pkgs.nixVersions.latest;` to use the
newest Nix in that package set. Stage updates in the migrated profile as above.

Remove obsolete build output links and unused named profiles. Keep the booted
generation. Review remaining roots before collecting old kernel, firmware,
and package closures:

```sh
nix-env --profile /nix/var/nix/profiles/system --delete-generations old
nix-store --gc --print-roots
nix store gc
```

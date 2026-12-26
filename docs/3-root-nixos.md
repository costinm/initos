# Install and upgrade native NixOS

The **writable root** lives in `/z/c/roots/NAME` on the target. The
**read-only system** is a Nix closure in the shared `/nix/store`.
Update the kernel, initrd, and firmware via [InitOS boot upgrades](2-boot-upgrade.md),
using a copied release or an available OCI image. Those images do not contain
the NixOS closure.

Build once on a separate machine. Push the closure with `nix copy` or
pull the same closure from a signed OCI ComposeFS release.

## Build from your NixOS flake

For the generic InitOS root from this checkout:

```sh
nix build path:./examples#nixos-root -o target/nix/nixos-root
SYSTEM=$(readlink -f target/nix/nixos-root)
```

Use the same closure across hosts. Keep hostname, login credentials, SSH
host keys, and per-machine network settings in the target root or STATE.

Desktop profiles and mesh-init desktop units are installed separately; see
[remote-unlock’s desktop runbook](https://github.com/costinm/remote-unlock/blob/main/docs/desktop-operations.md).

### Bring your own flake

Use a flake that exposes `nixosConfigurations.NAME`. Configure it for
InitOS: disable the NixOS bootloader and initrd, and put host networking,
login authorization and any service enablement in the NixOS configuration.
InitOS supplies the kernel and mounts STATE and the shared Nix store.

The standard setup binds `/z/c/nix` at `/nix` before running the launcher.
If `/nix` lives on another filesystem, arrange that mount before NixOS
activation, or [seed a separate OS store](nixos-split-stores.md).

Set `SOURCE` to your flake and `NAME` to its configuration name. On the
x86-64 Linux builder:

```sh
mkdir -p target/nix
nix build "$SOURCE#nixosConfigurations.$NAME.config.system.build.toplevel" -o target/nix/nixos
SYSTEM=$(readlink -f target/nix/nixos)
```

Use `SOURCE=path:.` to build local changes from your flake directory, or
`SOURCE=github:OWNER/REPO/COMMIT_SHA` to build a GitHub revision without a
checkout.

## Deliver the generic closure

### Push with Nix

Set `HOST` to the target’s root SSH alias.

```sh
nix copy --to "ssh://$HOST" "$SYSTEM"
```

If the target's Nix daemon is unavailable and your SSH alias logs in as root,
use `nix copy --to "ssh://$HOST?remote-store=local" "$SYSTEM"`.

If the builder is also the target, skip `nix copy`.

### Push with `cfs` or pull from OCI

`/nix/var/cfs` auto-initializes on first use so it shares the filesystem and `fscrypt` policy with `/nix/store`.

From a builder/signer with `rsa.key`/`rsa.crt` (under `~/.config/cfs/keys` or `--keys`):

```sh
nix-cfs build target/nix/nixos-root --no-copy --no-sign --image nixos-cfs
cfs sign nixos-cfs --keys "$SECRETS"
cfs push "$HOST/nixos-cfs" \
  --remote-cmd 'CFS_CAS=/nix/var/cfs /mnt/initos/opt/initos/bin/cfs serve --allow-push --require-verity'
```

Or on the target from OCI (`setup-initos-host pull_root`): set `METADATA_REF` and `OBJECTS_REF`. In both cases, check out and register the NixOS closure (already-valid store paths are skipped automatically unless `--force` is passed):

```sh
TOOLS=/mnt/initos/opt/initos/bin
CFS_CAS=/nix/var/cfs "$TOOLS/cfs" verify nixos-cfs
"$TOOLS/nix-cfs" checkout --require-verity nixos-cfs
nix path-info --store local "$SYSTEM"
```

Checkout uses hardlinks: `/nix/var/cfs` and `/nix/store` must be on the same filesystem with matching `fscrypt` policy. Otherwise use `nix copy`. Import verifies the image and objects and registers the closure; it does not create a writable root or select it at boot. Continue below with either delivery method.

## Create a writable root once

Use `ROOTA` for the default writable root. Root names are independent
of EFI slots. See [Multiple roots](multiple-roots.md) for other layouts.

On the target as root, with unlocked STATE and the verified sidecar mounted
at `/mnt/initos`, set `SYSTEM` to the store path you built or copied.
Use an unused root name and matching unused Nix profile. The launcher
activates the closure on the first boot.

Use a named profile when testing a fresh root alongside an existing one.
The example below stages `nixos2` without changing the current root or the
default NixOS `system` profile.

```bash
(
  set -e
  NAME=nixos2
  ROOT=/z/c/roots/$NAME
  PROFILE=/nix/var/nix/profiles/system-profiles/$NAME
  test ! -e "$PROFILE" && test ! -L "$PROFILE" || exit 1
  mkdir -p "$(dirname "$ROOT")"
  mkdir "$ROOT"
  mkdir -p "$ROOT"/{bin,dev,etc/initos,home,lib/{firmware,modules},mnt,nix,opt,proc,root,run,sbin,sys,tmp,usr/lib/{firmware,modules},var,z} \
    "$(dirname "$PROFILE")"
  chmod 0700 "$ROOT/root"
  chmod 1777 "$ROOT/tmp"
  ln -s /run "$ROOT/var/run"
  ln -s "$SYSTEM/sw/bin/sh" "$ROOT/bin/sh"
  touch "$ROOT/etc/NIXOS"
  printf '%s\n' "$PROFILE" > "$ROOT/etc/initos/nixos-profile"
  install -m 755 /mnt/initos/opt/initos/bin/initos-init-nixos "$ROOT/sbin/init"
  nix-env --store local --profile "$PROFILE" --set "$SYSTEM"
)
```

## Copy host-local settings

Before booting the new root, [migrate networking and SSH access](nixos-migration.md#before-the-first-boot).
For example, for a fresh root with matching `root` and `system` account IDs:

```sh
ROOT=/z/c/roots/nixos2
install -m 0644 /etc/hostname "$ROOT/etc/hostname"
for file in passwd group; do
  grep -E '^(root|system|ui):' "/etc/$file" > "$ROOT/etc/$file"
done
(umask 077; grep -E '^(root|system|ui):' /etc/shadow > "$ROOT/etc/shadow")
mkdir -p "$ROOT/etc/ssh"
cp -a /etc/ssh/ssh_host_* "$ROOT/etc/ssh/"
ln -s /z/c/opt/ui "$ROOT/opt/ui"
ln -s /z/c/opt/remote-unlock "$ROOT/opt/remote-unlock"
```

Use these account commands only before first activation. To set a new
password instead, see [recovery](nixos-migration.md#4-stage-the-nixos-roots).
For a host whose existing mesh-init manifest owns static Wi-Fi, copy the
resolver and supplicant files the service uses, and disable DHCP in this root.
Adjust the supplicant filename to match the service:

```sh
install -m 0644 /etc/resolv.conf "$ROOT/etc/resolv.conf"
mkdir -p "$ROOT/etc/wpa_supplicant"
install -m 0600 /etc/wpa_supplicant/wpa_supplicant-wlan0.conf \
  "$ROOT/etc/wpa_supplicant/"
LOCAL_UNITS="$ROOT/etc/systemd/system.control"
mkdir -p "$LOCAL_UNITS"
ln -s /dev/null "$LOCAL_UNITS/dhcpcd.service"
```

`system` (1000) owns the desktop. `shell` (2000) can launch application
compartments. InitOS reserves UID/GID 2900 for `admin` from Android's OEM
range. Keep these identities distinct from app allocations.

The example root reads operator manifests from `/home/admin/etc/mesh-init`
and the signed slot defaults. Those operator manifests are shared across roots
through STATE. Put the Wi-Fi unit there, alongside the other host-local
mesh-init units. If `resolvconf` manages DNS, have the Wi-Fi setup register
its nameservers with `resolvconf -a wlan0`; a copied `resolv.conf` can be
overwritten on boot.

Select the new root at boot and verify console and SSH access. If you use
`mesh-init.service`, enable it in your flake or during offline root setup;
InitOS does not install systemd units at boot.

To keep the generic build source in the new root, copy its flake, lock
and module from the builder:

```sh
ssh "$HOST" "mkdir -p '$ROOT/etc/nixos'"
rsync -aR examples/./flake.nix examples/./flake.lock \
  examples/./etc/nixos/configuration.nix "$HOST:$ROOT/etc/nixos/"
```

For your own flake, copy the flake, lock file and imported modules together,
preserving relative paths.

Press a key during early boot to open the menu; without a key, InitOS
boots the default immediately. `r` authenticates a root shell as PID 1:
`exec` can continue boot and `exit` reboots. `t` boots normally
and leaves a terminal request for userspace. The first captured byte is
saved in `/run/initos/boot_key`. Password input is not captured.

## Update the read-only system on an existing root

On the primary NixOS root, use `nixos-rebuild switch`. To stage a closure
built elsewhere without activating it, set `SYSTEM` to its store path:

```sh
nix-env --profile /nix/var/nix/profiles/system --set "$SYSTEM"
```

This stages the next generation without activating it or changing the
running root. Select the intended writable root at the next boot; InitOS
activates the generation then. The boot menu can also start a previous
generation for one boot.

Use this path for base configuration changes you want to activate at the
next reboot. For day-to-day changes to command-line tools and desktop apps,
[update user profiles in place](4-user-profiles.md).

## Push optional tool profiles

See [Build and push tool profiles](4-user-profiles.md) to deploy bundles
under `/opt` without changing the NixOS generation.

# Install and upgrade native NixOS

The **writable root** lives in `/z/c/roots/NAME` on the target. The
**read-only system** is a Nix closure in the shared `/nix/store`.
Update the kernel, initrd, and firmware via [InitOS boot upgrades](2-boot-upgrade.md),
using a copied release or an available OCI image. Those images do not contain
the NixOS closure.

Build on a separate machine and copy the closure to the target; no
checkout is needed on the target.

## Build from your NixOS flake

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
checkout. The [InitOS example flake](../examples/flake.nix) is optional.

## Copy the closure if you built elsewhere

Set `HOST` to the target’s root SSH alias.

```sh
nix copy --to "ssh://$HOST" "$SYSTEM"
```


If the builder is also the target, skip `nix copy`.

## Create a writable root once

Use `ROOTA` for the default writable root. Root names are independent
of EFI slots. See [Multiple roots](multiple-roots.md) for other layouts.

On the target as root, with unlocked STATE and the verified sidecar mounted
at `/mnt/initos`, set `SYSTEM` to the store path you built or copied.
Use an unused root name and matching unused Nix profile. The launcher
activates the closure on the first boot.

The example below assumes the standard `system` profile is free. If legacy
NixOS still owns it, use a [separate profile](multiple-roots.md).

```sh
(
  set -e
  ROOT=/z/c/roots/ROOTA
  PROFILE=/nix/var/nix/profiles/system
  test ! -e "$PROFILE" && test ! -L "$PROFILE" || exit 1
  mkdir -p "$(dirname "$ROOT")"
  mkdir "$ROOT"
  mkdir -p "$ROOT"/{bin,dev,etc,home,lib/{firmware,modules},nix,opt,proc,root,run,sbin,sys,tmp,usr/lib/{firmware,modules},var} \
    "$(dirname "$PROFILE")"
  ln -s /run "$ROOT/var/run"
  ln -s "$SYSTEM/sw/bin/sh" "$ROOT/bin/sh"
  touch "$ROOT/etc/NIXOS"
  install -m 755 /mnt/initos/opt/initos/bin/initos-init-nixos "$ROOT/sbin/init"
  nix-env --profile "$PROFILE" --set "$SYSTEM"
)
```

For console password login, preserve `/etc/shadow` when migrating or
[set a password from recovery](nixos-migration.md#4-stage-the-nixos-roots)
after the first activation. [Migrate networking and SSH access](nixos-migration.md#before-the-first-boot)
before switching roots. Boot `ROOTA` and verify access. If you use
`mesh-init.service`, enable it in your flake or during offline root setup;
InitOS does not install systemd units at boot.

Copy the exact configuration used for the build into the new root. Keep
the lock file and imported modules together, with relative imports:

```sh
ssh "$HOST" "mkdir -p '$ROOT/etc/nixos'"
rsync -a "$CONFIG_SOURCE/" "$HOST:$ROOT/etc/nixos/"
```

Here `CONFIG_SOURCE` is the directory you built from. For a flake, it
contains `flake.nix`, `flake.lock`, and the local modules.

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

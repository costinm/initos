# Install and upgrade native NixOS

The **writable root** lives in `/z/c/roots/NAME` on the target. The
**read-only system** is a Nix closure in the shared `/nix/store`.
Update the kernel, initrd, and firmware via [InitOS boot upgrades](2-boot-upgrade.md).

Normally, build on a separate machine and copy the closure to the target.
The target needs Nix and a writable store, but no Git or InitOS checkout.

## Build from your NixOS flake

Use a flake that exposes `nixosConfigurations.NAME`. Configure it for
InitOS: disable the NixOS bootloader and initrd, and put host networking,
login authorization and any service enablement in the NixOS configuration.
InitOS supplies the kernel and mounts STATE and the shared Nix store.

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

Set `HOST` to the target and run this in Bash on the builder. The target
needs admin SSH and a working Nix daemon with a writable store.

```sh
(
  set -e -o pipefail
  closure=$(nix-store --query --requisites "$SYSTEM")
  missing=$(printf '%s\n' "$closure" | ssh "root@$HOST" \
    'xargs -r -n 200 nix-store --store daemon --check-validity --print-invalid')
  if [[ -n "$missing" ]]; then
    mapfile -t paths <<< "$missing"
    nix-store --export "${paths[@]}" | ssh "root@$HOST" 'nix-store --store daemon --import'
  fi
  printf '%s\n' "$SYSTEM"
)
```

The target’s daemon reports which paths are missing. Only those paths
are sent over ordinary SSH. Neither machine needs the InitOS checkout.

If you prefer to build on the target, run either build recipe there and
skip the copy.

## Create a writable root once

Use one writable root, or keep a stable root and a canary. Root names are
independent of EFI slots. Use `ROOTA` if you want a single default root,
or `nixos-next` for a canary you select from the boot menu.

On the target as root, with unlocked STATE and the verified sidecar mounted
at `/mnt/initos`, set `SYSTEM` to the store path you built or copied.
Use an unused root name and matching unused Nix profile. The launcher
activates the closure on the first boot.

```sh
(
  set -e
  ROOT=/z/c/roots/nixos-next
  PROFILE=/nix/var/nix/profiles/initos/nixos-next
  test ! -e "$PROFILE" && test ! -L "$PROFILE" || exit 1
  mkdir "$ROOT"
  mkdir -p "$ROOT"/{bin,dev,etc/initos,home,nix,proc,root,run,sbin,sys,tmp,usr/lib/{firmware,modules},var} \
    "$(dirname "$PROFILE")"
  ln -s /run "$ROOT/var/run"
  ln -s "$SYSTEM/sw/bin/sh" "$ROOT/bin/sh"
  touch "$ROOT/etc/NIXOS"
  install -m 755 /mnt/initos/opt/initos/bin/initos-init-nixos "$ROOT/sbin/init"
  nix-env --store daemon --profile "$PROFILE" --set "$SYSTEM"
  printf '%s\n' "$PROFILE" > "$ROOT/etc/initos/nixos-profile"
)
```

Select `nixos-next` from the boot menu and verify access. If you use
`mesh-init.service`, enable it in your flake or during offline root setup;
InitOS does not install systemd units at boot.

## Update the read-only system on an existing root

Build and copy the new closure, or build it on the target. You can stage
the generation while running a different root (including Debian), as long
as STATE is unlocked and both roots use the shared Nix store.

As root, set `ROOT` to the writable root you want to update and `SYSTEM`
to the new store path. Check the printed profile before running `nix-env`;
for `nixos-next` it should be `/nix/var/nix/profiles/initos/nixos-next`.

```sh
ROOT=/z/c/roots/nixos-next
PROFILE=$(cat "$ROOT/etc/initos/nixos-profile")
printf '%s\n' "$PROFILE"
nix-env --store daemon --profile "$PROFILE" --set "$SYSTEM"
```

This stages the next generation without activating it or changing the
running root. Select the intended writable root at the next boot; InitOS
activates the generation then. The boot menu can also start a previous
generation for one boot.

Use this path for base configuration changes you want to activate at the
next reboot. For day-to-day changes to command-line tools and desktop apps,
[update user profiles in place](4-user-profiles.md).

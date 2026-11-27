# Install and upgrade native NixOS

The **writable root** lives in `/z/c/roots/NAME` on the target. The
**read-only system** is a Nix closure in the shared `/nix/store`.
Update the kernel, initrd, and firmware via [InitOS boot upgrades](2-boot-upgrade.md).

Normally, build on a separate machine and copy the closure to the target.
The target needs Nix and a writable store, but no Git or InitOS checkout.

## Build from GitHub without a checkout

On the x86-64 Linux builder:

```sh
SOURCE=github:costinm/initos
mkdir -p target/nix
nix build "$SOURCE#nixos-root" -o target/nix/nixos
SYSTEM=$(readlink -f target/nix/nixos)
```

Use `github:costinm/initos/COMMIT_SHA` to pin the source.

## Build from local sources

To build changes from a checkout, edit `examples/etc/nixos/configuration.nix`
and run the commands above from the repository root with `SOURCE=path:.`.

## Copy the closure if you built elsewhere

Set `HOST` to the target and run this on the builder. The target needs admin
SSH and a working Nix daemon with a writable store.

```sh
nix copy --to "ssh-ng://root@$HOST?remote-store=daemon" "$SYSTEM"
printf '%s\n' "$SYSTEM"
```

If you prefer to build on the target, run either build recipe there and
skip the copy. The GitHub flake recipe needs no checkout; building local
changes needs the sources.

## Create a writable root once

Use one writable root, or keep a stable root and a canary. Root names are
independent of EFI slots. Use `ROOTA` if you want a single default root,
or `nixos-next` for a canary you select from the boot menu.

On the target as root, with unlocked STATE, set `SYSTEM` to the store path
you built or copied. Use a name that does not already exist:

```sh
/mnt/initos/opt/initos/bin/setup-nixos install-root /z/c/roots/nixos-next "$SYSTEM"
```

After `STAGED`, arrange the target’s network and login authorization. Select
`nixos-next` from the boot menu and verify access.

## Update the read-only system on an existing root

Build and copy the new closure, or build it on the target. While booted
into the intended NixOS root, set `SYSTEM` to the new store path. Confirm the profile printed
below belongs to that root (`/nix/var/nix/profiles/initos/nixos-next` for the
example). Set the next generation as root:

```sh
PROFILE=$(cat /etc/initos/nixos-profile)
printf '%s\n' "$PROFILE"
nix-env --profile "$PROFILE" --set "$SYSTEM"
```

On the next boot, select the same writable root. InitOS activates the new
generation on it. The boot menu can also start a previous generation of that
root for one boot.

Use this path for base configuration changes you want to activate at the
next reboot. For day-to-day changes to command-line tools and desktop apps,
[update user profiles in place](4-user-profiles.md).

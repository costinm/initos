# Multiple roots

Most hosts only need `/z/c/roots/ROOTA` and NixOS’s standard
`/nix/var/nix/profiles/system`. No settings file is needed.

Use descriptive names for extra roots, such as `nixos-canary`, `debian`,
or `alpine`. InitOS-wide settings live under `/z/c/initos/etc`:

```sh
SETTINGS=/z/c/initos/etc
mkdir -p "$SETTINGS/nixos-profiles"
echo ROOTA > "$SETTINGS/default-root"
echo /nix/var/nix/profiles/system-profiles/nixos-canary > "$SETTINGS/nixos-profiles/nixos-canary"
```

`default-root` is optional. Set a NixOS profile override only when the root
needs its own generations. Update that root with
`nixos-rebuild switch --profile-name nixos-canary`. Debian and Alpine do not
need a NixOS profile.

During migration, if legacy NixOS still owns `system`, stage `ROOTA` with
`PROFILE=/nix/var/nix/profiles/system-profiles/ROOTA` and save that path
in `nixos-profiles/ROOTA`. Remove the override after cutover.

To select a root once, write its name to `next-boot`. For NixOS, you can
append a generation number shown in the boot menu:

```sh
echo 'nixos-canary 2' > /z/c/initos/etc/next-boot
```

## Shared tools

Create `/z/c/opt` to share tools across distro roots with an empty `/opt`
mountpoint. InitOS leaves populated `/opt` directories alone. Sidecar tools
stay available under `/mnt/initos/opt`. Each distro keeps its own `/var`.

## Console login

Standalone mesh-init prompts for the STATE password. On systemd roots,
the managed InitOS console exits by default; leave the distro's getty
enabled. To use `initos-login` instead, put `initos-login` in
`/z/c/initos/console.cfg` and mask the getty for that VT.

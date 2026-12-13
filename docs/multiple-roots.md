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

## Select the root to boot

As root on the target, write `next-boot` to select a root for the next boot
without using the interactive selector. InitOS consumes the file when it
accepts the selection. For NixOS, you can optionally append a generation
number shown in the boot menu:

```sh
echo nixos-canary > /z/c/initos/etc/next-boot
# Or select generation 2 of that root:
echo 'nixos-canary 2' > /z/c/initos/etc/next-boot
```

Once tested, set the persistent default:

```sh
echo nixos-canary > /z/c/initos/etc/default-root
```

The EFI slot is separate from the root selection. See
[Boot the new slot once](2-boot-upgrade.md#boot-the-new-slot-once) to select a
slot for one boot.

## Shared tools

Create `/z/c/opt` to share tools across distro roots with an empty `/opt`
mountpoint. InitOS leaves populated `/opt` directories alone. Sidecar tools
stay available under `/mnt/initos/opt`. Each distro keeps its own `/var`.

## Console login

NixOS uses `agetty`. It starts on `tty1` by default without a display
manager; logind can start more on demand, typically `tty1`–`tty6`.
Serial consoles are separate. See the actual assignments with:

```sh
systemctl list-units --all 'getty@*' 'autovt@*' 'serial-getty@*'
```

Choose a separate VT for an optional passwordless lock-screen service
(for example, `tty8`). If using a VT within logind’s allocated range,
reserve it by masking only that VT’s `getty@` and `autovt@` instances.
Configure the service’s VT explicitly. Standalone mesh-init ships no
local user login; `r` still opens authenticated root recovery.

# Install user profiles

Save [boot updates](2-boot-upgrade.md) and [base NixOS generation changes](3-root-nixos.md)
that need a reboot for a weekly or monthly maintenance window. Between
reboots, update command-line tools and desktop apps in the accounts that
use them. `initos-system-user` is the CLI bundle for `system`; `hostui` is
the desktop bundle for `ui` or another desktop user.

## Build and copy on the builder

Set `SOURCE` to `github:costinm/initos` or `path:.` from the checkout, and
`HOST` to the SSH target. Set `UI_SOURCE` to `github:costinm/initos?dir=examples/profiles/ui`
or `path:./examples/profiles/ui` for a local checkout. Build only the bundles
you need:

```sh
SYSTEM_TOOLS=$(nix build "$SOURCE#initos-system-user" --no-link --print-out-paths)
UI_TOOLS=$(nix build "$UI_SOURCE#hostui" --no-link --print-out-paths)
nix copy --to "ssh-ng://root@$HOST?remote-store=daemon" "$SYSTEM_TOOLS" "$UI_TOOLS"
printf 'SYSTEM_TOOLS=%s\nUI_TOOLS=%s\n' "$SYSTEM_TOOLS" "$UI_TOOLS"
```

## Install on the target

Set `SYSTEM_TOOLS` and `UI_TOOLS` to the printed store paths. Install each
bundle as the account that will use it:

```sh
sudo -iu system nix profile install "$SYSTEM_TOOLS"
sudo -iu ui nix profile install "$UI_TOOLS"
```

Use `system` instead of `ui` if that is your desktop account. For other roles,
copy the package closure and run `nix profile install` as the intended user.

## Update a profile in place

Build and copy the new bundle as above. As the user who owns the profile,
use `nix profile list` to find the old entry and set `ENTRY` to its name.
Set `NEW_BUNDLE` to the new store path.

```sh
nix profile list
nix profile remove "$ENTRY"
nix profile install "$NEW_BUNDLE"
```

Restart the affected apps or session to use the new binaries. The host
keeps running on the same boot slot and NixOS generation.

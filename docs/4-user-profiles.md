# Install user profiles

Save [boot updates](2-boot-upgrade.md) and [base NixOS generation changes](3-root-nixos.md)
that need a reboot for a weekly or monthly maintenance window. Between
reboots, update command-line tools and desktop apps in the accounts that
use them. InitOS does not require any specific user profile layout; as optional
examples, `initos-system-user` (`examples/profiles/system`) is a CLI bundle
for `system`, and `hostui` (`examples/profiles/ui`) is a desktop bundle for
`ui` or another desktop user.

## Build and copy on the builder

Set `SYSTEM_SOURCE` to `github:costinm/initos?dir=examples/profiles/system` (or
`path:./examples/profiles/system` with `--override-input initos path:.` for a
local checkout), `UI_SOURCE` to `github:costinm/initos?dir=examples/profiles/ui`
(or `path:./examples/profiles/ui`), and `HOST` to the SSH target. Build only the
bundles you need (or your own Nix profile packages):

```sh
SYSTEM_TOOLS=$(nix build "$SYSTEM_SOURCE#initos-system-user" --no-link --print-out-paths)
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

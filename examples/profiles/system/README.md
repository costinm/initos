# Optional `system` user tools

`examples/profiles/system/flake.nix`'s `initos-system-user` x86_64-linux package bundles the InitOS flake's pinned `ssh-mesh` package
(`mesh`, `mesh-init`, `ssh-mesh`), its adapted `dmeshPkg` (`lmesh`, `mesh-tun`,
schemas), and the `initos` userspace CLI. It does not install services, activate
anything, grant capabilities, or replace the verified sidecar. `initos-login`
and `initos-initrd` are not exposed. Privileged CLI operations still require
privileges; installing the bundle does not confer them.

## Build centrally, transfer the closure, select as the user

From a local build checkout (override `initos` with `path:.` to include local changes, or build remotely with `github:costinm/initos?dir=examples/profiles/system#initos-system-user`):

```sh
nix build 'path:./examples/profiles/system#initos-system-user' \
  --no-write-lock-file --override-input initos path:. \
  -o target/nix/system-user
bundle=$(readlink -f target/nix/system-user)
nix copy --to ssh://system@HOST "$bundle"
```

The destination must already support Nix closure import and authorize this
transport. Do not relax store signature/trust policy to make a copy succeed.
Transfer the **closure**, not just the symlink or `bin` directory. Alternatively
use `nix copy --to file:///TRANSFER/cache "$bundle"` and import that cache on
the destination under the existing trust policy.

Then, as `system`, select the received store path without building on the host:

```sh
nix build --offline /nix/store/RECEIVED-initos-system-user \
  -o /home/system/.local/state/initos-system
```

Create the parent directory as that user if needed. This out-link is a GC root
and a stable operator-selected path. Alternatively use
`nix profile install /nix/store/RECEIVED-initos-system-user` as `system`, with
executables at `/home/system/.nix-profile/bin`. Keep either selection stable
across updates; do not put a generation-specific store hash into unit files.
This profile has no kernel, image, signing or boot-update dependency.

`flake.nix` imports `default.nix` and consumes `initos` as a flake input (with
`nixpkgs.follows = "initos/nixpkgs"`), reusing its pinned packages without
duplicating the root flake outputs. Build from `examples/profiles/system`;
deployment of the resulting closure needs neither source nor a published flake.
Update dependency pins in the upstream InitOS flake input. This is intentionally
not the independently pinned UI profile.

## Select a service binary

The root mesh-init supervisor can run units as root. Anyone who can edit
`/home/system/etc/mesh-init` can therefore configure root execution, even
without sudo. A same-name TOML file there replaces the entire signed default
unit. Set `Service.ExecStart` to the desired binary under
`/home/system/.local/state/initos-system/bin` (or the profile's `bin`) and
carry over the unit's user, arguments and environment as appropriate.

Installing the bundle changes no units. Services without an override keep
the signed defaults; boot and Recovery remain independent of the bundle.

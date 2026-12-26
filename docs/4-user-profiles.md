# Install user profiles

InitOS target is 'multiple devices owned by a user or an org' - instead of 'one
device shared by multiple people'.

It is using separate Unix users ('UID', home dirs) for different applications
and roles, for isolation. In particular - root tools are in a 'root profile',
desktop tools ship in the optional `ui` profile.

The user flakes can be installed anywhere - but for the recommended 'centralized,
isolated build, sign and deploy' model, it is better to install them under /opt/[name].

The profiles can be sets of nix packages created with a flake - or composefs
images mounted to that dir. They should be treated as read-only, immutable and
verified.

## Build once

Build each user-defined flake once on the builder. `system`, `ui`, and
`root` are examples, not required names or Unix accounts. Pick any flake
output and deployment name. For example, build the `hostui` bundle from GitHub:

```sh
NAME=ui
mkdir -p target/profile
nix build 'github:costinm/remote-unlock#hostui' \
  -o "target/profile/$NAME"
```

Use `path:../remote-unlock#hostui` to build from a local checkout,
or pin the GitHub URL to a commit for repeatable builds.
The profile includes the lockers and their desktop units and is not part of
the InitOS boot image or NixOS root closure. See
[remote-unlock’s desktop runbook](https://github.com/costinm/remote-unlock/blob/main/docs/desktop-operations.md).

Other example bundles (from a local checkout):

| Example name | Build command |
|---|---|
| `system` | `nix build 'path:./examples/profiles/system#initos-system-user' --override-input initos "path:$PWD" --no-write-lock-file -o target/profile/system` |
| `root` | `nix build 'path:./examples#root-tools' -o target/profile/root` |
| `opengl-driver` (Intel/Mesa) | `nix build 'path:../remote-unlock#opengl-driver' -o target/profile/opengl-driver` |
| `opengl-driver` (Intel Gen8/9/11) | `nix build 'path:./linux#opengl-driver-intel-legacy' -o target/profile/opengl-driver` |
| `opengl-driver` (NVIDIA) | `nix build 'path:./linux#opengl-driver-nvidia' -o target/profile/opengl-driver` |

## Push to one or more hosts

Use a root SSH alias for the target:

```sh
# On roots without a host-provided /run/opengl-driver:
nix-initos push host22 opengl-driver
nix-initos push host22 ui
```

The helper looks for `target/profile/NAME`, `$HOME/opt/NAME`, then
`/opt/NAME` on the builder and installs onto `/opt/NAME` (or `/z/c/opt/NAME`).
By default (`NIX_INITOS_TRANSPORT=composefs`, `NIX_INITOS_INSTALL=nix`), it
indexes the closure in a shared builder CAS (`NIX_INITOS_CAS`, defaulting to
`/ws/CACHE/cfs` when `/ws/CACHE` exists or `/ws` is writable) with `--no-copy`,
syncs missing objects into `NIX_INITOS_REMOTE_CAS` (default `/nix/var/cfs`)
with `cfs push` (`serve --allow-push`), hardlinks missing store paths into
`/nix/store` and registers them via single-arg `nix-cfs checkout <IMAGE>`
so dynamically linked closures resolve libraries under `/nix/store`, and updates
the profile:

- Roll back transport to Nix store copy if needed with
  `NIX_INITOS_TRANSPORT=ssh-ng` or `NIX_INITOS_TRANSPORT=ssh`.
- Sign and verify with UEFI `db` keys by setting `NIX_INITOS_SIGN_DIR` (which
  uses `cfs sign` and defaults `NIX_INITOS_VERIFY=1` for `cfs`
  `--require-verity` and `initos verify`), or pass
  `NIX_INITOS_INSECURE=1` in dev (`--unverified`) to skip kernel fs-verity.
- Set `NIX_INITOS_INSTALL=mount` to mount versioned images under
  `/mnt/profiles/NAME-<digest>` via `cfs mount` and swap symlinks (or
  bind-mount directories) directly — intended for static/self-contained profiles
  whose runtime libraries do not need to reside under `/nix/store`.
- On older boot slots, install `sidecar/bin/nix-initos` in `$HOME/bin` on the
  builder and in the target root user's `$HOME/bin` first.

Run tools from `/opt/NAME/bin`. Repeat the build and push to update. If
`/opt/NAME` links to `/z/c/opt/NAME`, the shared profile is updated in place.
`opengl-driver` is a separate host profile. Install it before the desktop on
roots that do not already provide `/run/opengl-driver`. The installer validates
and saves it at `/z/c/initos/opengl-driver`, and exposes it at
`/run/opengl-driver` when free. The boot hook recreates that runtime link.
Older updater versions only save the persistent link; on those versions the
boot hook creates the runtime link on the next boot.
Put `/opt/ui/bin` before system package paths to pick up its wrappers; `hostui`
from `remote-unlock` bundles `remote-unlock` tools directly. If you deploy
`remote-unlock` separately under `/opt/remote-unlock`, put
`/opt/remote-unlock/bin` before `/opt/ui/bin` in the desktop and SSH `PATH` so
`lock-wayland` and `unlock` come from the same release.

For an account-only installation, run `nix profile add "$BUNDLE"` as that
account on the target after pushing. A composefs image can also be mounted
under `/opt/NAME`; that uses the image deployment path.

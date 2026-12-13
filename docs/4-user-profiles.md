# Install user profiles

InitOS target is 'multiple devices owned by a user or an org' - instead of 'one
device shared by multiple people'.

It is using separate Unix users ('UID', home dirs) for different applications
and roles, for isolation. In particular - root tools are in a 'root profile',
all UI is under the 'ui', optimized for daemon-less startup.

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

Other example bundles (from a local checkout):

| Example name | Build command |
|---|---|
| `system` | `nix build 'path:./examples/profiles/system#initos-system-user' --override-input initos "path:$PWD" --no-write-lock-file -o target/profile/system` |
| `root` | `nix build 'path:./examples#root-tools' -o target/profile/root` |
| `opengl-driver` (Intel default) | `nix build 'path:.#opengl-driver' -o target/profile/opengl-driver` |
| `opengl-driver` (Intel Gen8/9/11) | `nix build 'path:.#opengl-driver-intel-legacy' -o target/profile/opengl-driver` |
| `opengl-driver` (NVIDIA) | `nix build 'path:.#opengl-driver-nvidia' -o target/profile/opengl-driver` |

## Push to one or more hosts

Use a root SSH alias for the target:

```sh
nix-initos push host22 ui
nix-initos push host22 opengl-driver
```

The helper looks for `target/profile/NAME`, `$HOME/opt/NAME`, then
`/opt/NAME` on the builder. It copies missing store paths using `ssh-ng`
with an `ssh` fallback and updates the profile on the target. On older boot
slots, install `sidecar/bin/nix-initos` in `$HOME/bin` on the builder and
in the target root user's `$HOME/bin` first.

Run tools from `/opt/NAME/bin`. Repeat the build and push to update. If
`/opt/NAME` links to `/z/c/opt/NAME`, the shared profile is updated in place.
`opengl-driver` is validated and installed at `/z/c/initos/opengl-driver`;
the host boot hook exposes it as `/run/opengl-driver`.
Put `/opt/ui/bin` before system package paths to pick up its wrappers; `hostui`
from `remote-unlock` bundles `remote-unlock` tools directly. If you deploy
`remote-unlock` separately under `/opt/remote-unlock`, put
`/opt/remote-unlock/bin` before `/opt/ui/bin` in the desktop and SSH `PATH` so
`lock-wayland` and `unlock` come from the same release.

For an account-only installation, run `nix profile add "$BUNDLE"` as that
account on the target after pushing. A composefs image can also be mounted
under `/opt/NAME`; that uses the image deployment path.

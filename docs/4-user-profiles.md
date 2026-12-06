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
mkdir -p target/profiles
nix build 'github:costinm/initos?dir=examples/profiles/ui#hostui' \
  -o "target/profiles/$NAME"
```

Use `path:./examples/profiles/ui#hostui` to build from a local checkout,
or pin the GitHub URL to a commit for repeatable builds.

Other example bundles (from a local checkout):

| Example name | Build command |
|---|---|
| `system` | `nix build 'path:./examples/profiles/system#initos-system-user' --override-input initos "path:$PWD" --no-write-lock-file -o target/profiles/system` |
| `root` | `nix build 'path:./examples#root-tools' -o target/profiles/root` |
| `opengl-driver` (Intel default) | `nix build 'path:.#opengl-driver' -o target/opengl-driver` |
| `opengl-driver-intel-legacy` (Gen8/9/11) | `nix build 'path:.#opengl-driver-intel-legacy' -o target/opengl-driver-intel-legacy` |
| `opengl-driver-nvidia` (GPU) | `nix build 'path:.#opengl-driver-nvidia' -o target/opengl-driver-nvidia` |

To provision `/z/c/initos/opengl-driver` on a host (exposed at `/run/opengl-driver` by `initos-boot-hook`), copy the built store path to the host and run:

```sh
DRIVER=$(readlink -e target/opengl-driver-nvidia) # or target/opengl-driver
nix copy --to "ssh://$HOST" "$DRIVER"
ssh "$HOST" "setup-initos-host install_opengl_driver '$DRIVER'"
```

## Push to one or more hosts

Push to a canary first, then repeat with the other root SSH aliases.
`nix copy` sends only missing store paths.

```sh
NAME=ui
HOST=host22
BUNDLE=$(readlink -e "target/profiles/$NAME")
nix copy --to "ssh://$HOST" "$BUNDLE" &&
  ssh "$HOST" "nix build --offline -o '/opt/$NAME' '$BUNDLE'"
```

Run tools from `/opt/NAME/bin`. To update, repeat the build, push, and
link steps, then restart the affected application. No reboot, service
activation, or user-profile change is needed. If the host shares `/opt`
between roots, put the link in `/z/c/opt/NAME` instead.

For an account-only installation, run `nix profile add "$BUNDLE"` as that
account on the target after pushing. A composefs image can also be mounted
under `/opt/NAME`; that uses the image deployment path.

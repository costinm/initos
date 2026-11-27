# InitOS Sidecar

Build unsigned inputs with Nix, sign with `sign.sh sign-boot`, then package
with `initos-oci pack` and publish with `initos-oci publish`
(explicit existing `SECRETS` required for signing and packing).
See [fresh boot installation](../docs/2-boot-install.md) or [boot upgrades](../docs/2-boot-upgrade.md).

InitOS focus is secure EFI boot, with signed and verified kernel/modules/firmware and early init. At the end of the init, it gives control to the 'real' operating system - Debian,
Nix, etc, leaving behind a rootfs and few mount points.

`/lib/modules/<VER>` is backed by signed `modules-<VER>.erofs` and `/lib/firmware` is backed by signed `firmware-light.composefs` (with CAS objects in `/z/initos/boot-cfs/objects`).

In `/mnt` - it mounts any other signed image that it can verify in `/z/composefs/images/refs/*.composefs`.

Among the images is the 'initos' sidecar - which is also the rescue image, used for Recovery or mesh-only boot. Post-boot, the verified sidecar is mounted at `/mnt/initos`, supplying tools for upgrades and optional mesh networking.

`lib/systemd/system/mesh-init.service` starts the bundled
`/mnt/initos/opt/ssh-mesh/bin/mesh-init` supervisor during sysinit, after local filesystems,
tmpfiles, module loading and the udev coldplug trigger, before sysinit and
network-pre, without waiting for network-online or udev settle. Trigger
completion does not mean asynchronous devices are ready: mesh networking must
handle devices appearing later. These are ordering edges only, not dependencies
that pull in removed distro services. It is the only systemd unit.
## Mesh boot and recovery

Optional native manifests `init-host-hook.toml` (one-shot) and
`init-console.toml` (`initos-login --user 1000`) replace the former systemd
oneshot/console units. Install these explicitly with `install-config` from
a reviewed normal-defaults directory containing the packaged `ssh-mesh.toml`
and selected files from `/mnt/initos/opt/initos/share/mesh-init/defaults` (or
`/opt/initos/share/mesh-init/defaults` on standalone sidecar roots).
There is no recovery service manifest: recovery runs before mesh.
Mask distro gettys only when the normal console manifest is installed.
Remove obsolete enablement links during the authorized distro rollout, not
by copying unsigned units onto a running host.
The packaged `share/mesh-init/defaults/ssh-mesh.toml` is the **ssh-mesh service
unit**: mesh-init owns its listeners, activation FDs and child restart policy.
InitOS adds `Type = "exec"` and `Restart = "always"` to the pinned upstream
activation-only manifest, so its existing server starts eagerly. It sets
`ExecStart = "ssh-mesh"` resolved via `PATH = "/mnt/initos/opt/ssh-mesh/bin:/opt/ssh-mesh/bin:/mnt/initos/opt/busybox/bin:/opt/busybox/bin"`, uid/gid 150.
`SSH_BASEDIR=/home/ssh-mesh/.ssh`: the P-256 host key is loaded/generated
as `id_ecdsa` (0600), and public-key authorization reads `authorized_keys`
there, not `/home/ssh-mesh/etc/authorized_keys`. No authorized keys are
packaged. Preserve the existing key and authorization file.
The upstream listeners are SSH 15022, HTTP 8080/80, HTTPS 443 and
`/run/mesh/ssh-mesh/mesh.sock`. Leave distro OpenSSH on 22 intact; if an
operator already uses any of those ports, explicitly review that manifest
before installation. Do not add a second mesh server or change authentication.
There is deliberately no second systemd ssh-mesh daemon competing for those
ports. Existing operator TOML files are not overwritten or upgraded at boot.
Canonical configuration is upstream's `/home/system/etc/mesh-init`, persisted
under the unlocked STATE home bind. The installer populates it explicitly.
The signed fallback directory disables mesh-init startup seeding.

The separate **Recovery** menu entry and locked-STATE fallback use the
independently verified sidecar and exec `initos-login` as PID 1, with volatile
home and no mesh, mutable manifests or hooks. PID 1 reaps children and restarts
authentication after EOF or shell exit. Recovery needs neither persistent
`/home` nor a working selected OS. Decrypting `/z/initos/c.age` only supplies a
candidate key: its kernel-derived fscrypt v2 identifier must match the existing
`/z/c` policy and the matching key must be usable. A replaced decryptable
envelope or a prior TPM unlock alone cannot grant shell access. Missing or
unsupported policy fails closed; recovery never provisions a policy.
Normal `init-console.toml` also opens `/dev/console`, authenticates, then drops
to UID/GID 1000 (`system`); it is installed only by `install-config`.
`initos-login --user NAME|UID` does **not** read `/etc/passwd` or `/etc/group` so
minimal sidecar/initrd consoles do not depend on distro account files:
- Built-in names and fixed UID/GID/home/supplementary-GID mappings (matching
  the reference examples `examples/etc/nixos/configuration.nix` and
  `examples/bin/setup-deb`, NixOS `ids.nix` GIDs `wheel=1`, `audio=17`,
  `video=26`, `networkmanager=57`, `users=100`, `input=174`, `render=303`):
  `root` (`0:0`, `/root`), `ssh-mesh` (`150:150`, `/home/ssh-mesh`),
  `system` (`1000:1000`, `/home/system`, gids `[1, 17, 26, 57, 100, 174, 303]`),
  `ui` (`1001:1001`, `/home/ui`, gids `[17, 26, 174, 303]`),
  `build` (`1005:1005`, `/home/build`), `net` (`1006:1006`, `/home/net`),
  `llama` (`1007:1007`, `/home/llama`), `restic` (`2000:2000`, `/home/backup`).
- Any other all-digit `--user UID` drops directly to `uid=UID`, `gid=UID`,
  groups `[UID]`, and `HOME=/home/<UID>` (never falling back to root).
- Unknown non-numeric names are rejected.
The separate explicit `mesh-init` choice is normal signed mesh boot. It uses
the existing persistent manifests, without adding
a rescue console or changing their privilege policy. With no installed console
manifest it has no console login service (SSH remains available if configured).

Already-installed `initos-console.toml` is **not migrated or overwritten**.
The installer refuses to add `init-console.toml` alongside that old identity;
explicit Rust mesh boot refuses to start mesh if both names exist, including
dangling links; and systemd's `mesh-init.service` carries
`AssertPathExists=!/home/system/etc/mesh-init/initos-console.toml`, so systemd
refuses to start `mesh-init.service` while legacy `initos-console.toml` is
present until an operator reviews and removes one manifest. Arbitrarily named
custom tty services/gettys also remain operator policy; disable competing tty
owners explicitly, never automatically.
Select `mesh-init` in the InitOS boot menu to run it directly as PID 1.
The VM launcher starts its own `mesh-init` directly for the VM-specific
vsock configuration.

Sidecar contains static binaries and scripts. Scripts declare their interpreter:
`initos-init-nixos` is an explicit PID 1 launcher for an already mounted,
unlocked NixOS root, not an installer or stock NixOS stage 1/2. For per-root
profiles (`/etc/initos/nixos-profile`, see the [NixOS runbook](../docs/3-root-nixos.md)),
it hands off to `/mnt/initos/opt/initos/bin/initos nixos-boot` to activate the
selected generation at boot. For legacy shared-profile roots
(`/nix/var/nix/profiles/system`, such as roots prepared via the optional
`examples/bin/setup-nixos post-install`),
activation runs offline at installation and `initos-init-nixos` fills missing
`/run/current-system` and `/run/booted-system` links before execing
`/usr/lib/systemd/systemd`.
It does not copy host-specific setup, force sulogin, or replace `/proc/cmdline`.
`INITOS_NIXOS_DEBUG=1` opts into the packaged authenticated `initos-login`
before systemd, using `/mnt/initos/opt/initos/bin/initos-login`; exiting the
shell continues boot. There are no traps or automatic shell fallbacks.

This ships in the sidecar through the existing script staging glob. As an example,
it is installed as `/sbin/init` by `examples/bin/setup-nixos install-root ROOT SYSTEM`
(or legacy `examples/bin/setup-nixos post-install ROOT SYSTEM` while `/nix` is mounted).
Rust no longer detects `/etc/NIXOS` or runs activation. NixOS-specific
preparation must be owned by this explicitly selected launcher or another
operator-reviewed init; otherwise Rust uses the root's generic init paths.

There is no `boot.rc` in this tree. Before the normal distro handoff, Rust exposes the shared
`/nix/var/nix/profiles/system` as missing `/run/current-system` and
`/run/booted-system` links on Debian as well as NixOS. When the optional
`initos-boot-hook` runs post-boot, it links `/run/opengl-driver` to an
existing persistent `/z/c/initos/opengl-driver` target (unless an operator path
or verified NVIDIA `nvidia-compute.erofs` mount takes precedence). Existing paths
(including native booted-generation links) are preserved.
No NixOS activation or NixOS service manager is run on Debian. The handoff moves
the root with its `/run` tmpfs; systemd retains existing API mounts, so this
does not need the optional post-mesh host hook.
`INITOS_MESH=1` explicitly selects signed-sidecar mesh-init on this same root
instead of systemd. Operator manifests must already be suitable; no defaults
are seeded by the launcher. See the [NixOS runbook](../docs/3-root-nixos.md).

Legacy standalone boot helpers use `/opt/busybox/bin/sh`, POSIX helpers (including
`setup-initos-host`) use `#!/bin/sh`, and builder/transfer tools such as
`sign.sh` (and the optional `examples/bin/setup-nixos`) require Bash.
The interpreters are packaged with the signed `initos.erofs` sidecar image.
Post-boot, the verified sidecar is mounted at `/mnt/initos` and BusyBox
applet symlinks under `/mnt/initos/opt/busybox/bin/` are relative (`busybox`),
so `/mnt/initos/opt/busybox/bin/<applet>` and `/mnt/initos/opt/initos/bin/...`
work directly on NixOS and distro roots without `/opt/busybox` binds. Non-NixOS
roots may still bind `/mnt/initos/opt/*` into missing `/opt/*` directories, and
`initos-login`, `initos-boot-hook`, and `setup-initos-host` prefer
`/mnt/initos/opt/...` when `/mnt/initos` is present while falling back to `/opt/...`
on standalone sidecar roots.

`mesh-init.service` is **opt-in during distro setup or image build**, never
patched into `/etc/systemd/system` by initrd at boot (so read-only composefs
and operator-managed distro images work untouched without `initos.erofs` or
`mesh-init`):
The optional unit source is `/mnt/initos/opt/initos/lib/systemd/system/mesh-init.service`;
its supervisor and optional host-hook adapter execute from `/mnt/initos`.
- As reference examples, `examples/bin/setup-deb post_install` and
  `examples/bin/setup-nixos post-install` (or `install-mesh-unit`)
  add `/etc/systemd/system/mesh-init.service` and
  `sysinit.target.wants/mesh-init.service -> ../mesh-init.service` when
  `INITOS_ENABLE_MESH=1` (default; set `INITOS_ENABLE_MESH=0` to skip), while
  preserving existing operator units, masks (including dangling links), and
  symlinked `/etc/systemd/system` directories.
- Standalone sidecar builds use a local drop-in for `/opt` paths; it is not
  exported into distro roots.
Ship static mesh binaries and defaults at
`/opt/ssh-mesh/share/mesh-init/defaults` (not only the old `/defaults` path).
As one example, `examples/etc/nixos/configuration.nix` uses the upstream mesh module
for identities/keys plus early ordering glue, and its generated unit overrides
the portable vendor unit.

The pinned mesh-init starts native `init-*` services first but does not wait
for their completion in normal daemon startup. Optional hook failure does not
block the supervisor/SSH. It is not a pre-udev mount barrier: required verified
payload mounts belong to the Rust boot path. No upstream scheduler or ordering
change is included here.

After an authorized signed rollout, inspect `systemctl status mesh-init`,
`journalctl -b -u mesh-init`, `ss -ltnp` and `ss -lxnp` on the target.
Check ownership of ports 22 and 15022 separately; a listening activation socket
alone is not proof of a running server. Use
`/mnt/initos/opt/ssh-mesh/bin/mesh /run/mesh/mesh-init/mesh.sock mesh-init status name=ssh-mesh`
(or `/opt/ssh-mesh/bin/mesh` on standalone sidecar roots) to confirm its child
PID, then test `ssh -p 15022` with an existing authorized key and independently
verified host fingerprint.

After a reviewed signed-package rollout, the installed helper supports
`setup-initos-host mesh_status` (read-only); `host_status` also includes it.
This reports systemd's actual supervisor state and the mesh control API,
not just an enable symlink. Older installed helpers may lack the operation.
Do not upload unsigned replacement scripts/units to activate a host; rebuild
and sign the package and arrange a separately authorized rollout.

## InitOS Upgrade

See the [boot upgrade runbook](../docs/2-boot-upgrade.md).



## Included tools


`setup-initos-host` owns runtime boot, OCI staging/activation and common CAS
verification, plus standalone `init_c` provisioning and general storage helpers.
Disk/STATE installation belongs only to `initos-installer`.

`setup-deb` and `setup-nixos` are optional reference helpers in `examples/bin/`,
not part of `initos.erofs` or `initos-host-tools`. `setup-deb` provides container
build helpers, not a native root installer. `setup-nixos build-push`/`push` deliver
closures; `install-root` stages per-root NixOS installations; `post-install`
activates an already installed offline root with shared `/nix` mounted. Legacy
`configure` changes the shared system profile, not a parallel root or per-root
profile. See the [NixOS runbook](../docs/3-root-nixos.md) for an example of
staging a NixOS root. Distro policy belongs in distro-specific example tools or
operator images (`examples/bin/`), not `setup-initos-host` or `initos.erofs`.

`initos-installer` provides independent local `efi-partitions`, `state-partition`,
`label-state`, `mount`, `copy-composefs` and
`install-slot` stages for USB or NVMe; tools must already be on PATH. See
[boot installation](../docs/2-boot-install.md); the old implicit disk-clone
invocation is intentionally unsupported.



### Other scripts

`sign.sh sign-boot` can run in an unprivileged container or as a regular user.
It requires an explicit existing `SECRETS` directory with enrolled `db.key`
and `db.crt`; release signing never generates replacement keys. It produces the
signed boot image and signs modules, firmware and other images. `initos-oci pack`
separately creates and signs slot metadata. The generated release should
be deployed on other machines - except the secure signing machine all other machines should never have the keys or use this script.

`initos-init` has a number of functions that duplicate the rust binary - was used before moving the boot to rust and may
be used for recovery and dev. It expects to be run as PID 1 after the switch_root, with /z and /z/c mounted/unlocked.

`initos-boot-hook` mounts optional signed NVIDIA userspace and runs the
machine-local `rc.local`. Rust handles kernel modules and firmware.
`init-host-hook.toml` calls the hook; existing manifests using
`initos-host-setup` still work through a compatibility alias.

`initos-init-qemu` is used in tests and when running InitOS in qemu.

Rust owns generic distro startup: executable `/sbin/init`, then conventional
systemd paths. It does not run NixOS activation or select a shared system profile.
The root menu offers signed `mesh-init` explicitly, ignoring distro and STATE
init overrides. Normal boot retains executable per-slot `init-101`/`init-102`
and shared `/z/c/home/system/etc/init` overrides; legacy `/z/c/initos/init`
is ignored. Handoff failures use the normal boot-error policy and saved logs.

# Distro Boot Contract

This document defines the exact environment a rootfs receives immediately after `initos-initrd` runs `switch_root`, what initrd intentionally omits, and the post-processing and runtime choices for OCI-sourced distributions. Pre-handoff initrd behavior (image verification, STATE unlock, slot handling) is detailed in [initrd.md](initrd.md) and is subject to change.

## Kernel Requirements

- **Linux >= 6.15** is required: `initos-initrd` and `initos` mount EROFS images and composefs overlays directly via the new mount API (`fsopen`/`fsconfig`/`fsmount`/`move_mount`) without loop devices.
- Required built-in kernel config options: `CONFIG_EROFS_FS=y`, `CONFIG_EROFS_FS_XATTR=y`, `CONFIG_EROFS_FS_BACKED_BY_FILE=y`, `CONFIG_OVERLAY_FS=y`, `CONFIG_OVERLAY_FS_METACOPY=y`, `CONFIG_OVERLAY_FS_REDIRECT_ALWAYS_FOLLOW=y`, `CONFIG_EXT4_FS=y` ([`linux/filesystems.fragment`](../linux/filesystems.fragment)), plus `CONFIG_FS_VERITY=y` and `CONFIG_FS_ENCRYPTION=y` ([`linux/crypto.fragment`](../linux/crypto.fragment)).

## 1. Rootfs Selection and Storage Forms

Normal boot selects a root registered under `/z/c/roots/<NAME>` in one of two forms. Selection order: the one-shot `/z/c/initos/etc/next-boot` (deleted after use), then `/z/c/initos/etc/default-root`, then a root matching the boot slot (`ROOT101`/`ROOT102`), then `ROOTA`, then the first sorted candidate. `INITOS_ROOT` overrides all of these; the console menu (20 s timeout) offers the same list.

- **Expanded writable rootfs**: `/z/c/roots/<NAME>` is bind-mounted at `/` (`STATE` encrypted under `/z/c`).
- **Signed composefs overlay**: `/z/initos/<slot>/<NAME>.composefs` (slotless `/z/initos/<NAME>.composefs` when the firmware boot slot is unknown) plus `/z/initos/boot-cfs/objects` (`verity=require` when Secure Boot is enforced), overlaid with persistent `/z/c/roots/<NAME>/rw/{upper,work}` (or a volatile `tmpfs` upper if `/z/c` is locked). Empty `/z/c/roots/<NAME>` or `rw`-only directories resolve to `<NAME>.composefs`.

Verified sidecar menu modes (`Recovery` and `mesh-init`) bypass distro roots and boot `initos.erofs` directly.

## 2. Mounts Provided at Pivot

| Path | Backing / Source | Behavior |
| --- | --- | --- |
| `/proc`, `/sys`, `/sys/fs/cgroup` | `proc`, `sysfs`, `cgroup2` | Mounted with `nosuid,nodev,noexec`; `/sys/firmware/efi/efivars` mounted best-effort |
| `/dev`, `/dev/pts`, `/dev/shm` | `devtmpfs`, `devpts` (`gid=5,mode=620,ptmxmode=0666`), `tmpfs` (`1777`) | Kernel device nodes only |
| `/run`, `/tmp`, `/var/tmp`, `/mnt` | `tmpfs` (`0755`, `1777`, `1777`, `0755`) | `/tmp` and `/var/tmp` are volatile writable scratch (`1777`); `/mnt` holds host payloads |
| `/z` | `STATE` ext4 partition | Host storage root |
| `/home`, `/root`, `/nix` | `/z/c/home`, `/z/c/home/root`, `/z/c/nix` | Bound when source dirs exist; per-app `mesh-init` roots bind `$APP_HOME` at `/home/<service>` and preserve image `/nix/store` when present |
| `/var/lib/bluetooth` | `/z/c/home/bluetooth` | Bound when source dirs exist; missing target mountpoints are created |
| `/opt` | `/z/c/opt` | Shared when the source exists and the distro provides an empty mountpoint |
| `/lib/modules`, `/lib/firmware` | `/mnt/modules/<uname -r>`, `/mnt/firmware` | Bound **only if** `/lib/modules` and `/lib/firmware` already exist in the rootfs |
| `/mnt/initos` (and `/opt/*`) | Verified `initos.erofs` (non-fatal if absent) | On non-NixOS roots, missing/empty `/opt/<pkg>` dirs bind `/mnt/initos/opt/<pkg>`; NixOS roots skip `/opt` binds |
| `/mnt/<stem>` | Signed `INITOS_IMG` or post-boot `cfs mount` | Boot stages `INITOS_IMG`; post-boot units (`cfs-mount@.service`) mount `/nix/var/cfs/images/refs/*.cfs` |

If `/nix/var/nix/profiles/system` resolves to a directory inside the rootfs, initrd links `/run/current-system` and `/run/booted-system` to it without running NixOS activation.

## 3. Init Selection and Process Environment

Init resolution stops at the first executable in order and fails closed if none match. The resolved program is `execve`d after `switch_root`, replacing `initos-initrd` as PID 1:

1. `INITOS_INIT` (override) -> `/z/c/initos/init-<slot>` (only when the firmware boot partition is `101`/`102`; the legacy `/z/c/initos/init` is ignored) -> `/z/c/home/root/etc/init`
2. `/sbin/init` -> `/usr/lib/systemd/systemd` -> `/lib/systemd/systemd`

When the resolved init is `systemd`:

- Initrd invokes it with `--system` and creates `/run/systemd/system.conf.d/10-initos-defaults.conf` (`DefaultTimeoutStartSec=5s`, `DefaultDeviceTimeoutSec=5s`, `ShowStatus=error`).
- Environment sets `HOME=/root`, `PATH=/mnt/initos/opt/busybox/bin:/mnt/initos/opt/initos/bin:/opt/busybox/bin:/opt/initos/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`, `SYSTEMD_MASK="local-fs.target remote-fs.target"`, and `SYSTEMD_FSTAB=/dev/null`.
- Initrd **never** modifies `/etc/systemd/system`, leaving read-only composefs images untouched.

Boot secrets and initrd-internal variables are stripped before `execve`: `KEY`, `FSCRYPT_KEY`, `INITOS_SECRET`, `ID`, `KEY_FILE`, `INITOS_PUB_KEY`, `ENV`, `LD_PRELOAD`, `LD_LIBRARY_PATH`, `INITOS_TEST_PROVISION`, `INITOS_TEST_PROVISION_VERITY`, `INITOS_TEST_PASSWORD_BUDGET_SECS`, `INITOS_EFI_PATH`, `INITOS_STATELESS`, and `INITOS_INIT`. `INITOS_BOOT_DISK` and `INITOS_BOOT_PARTITION` remain set when detected, and `/run/initos/` exposes `{current,next,current-esp,next-esp,current-bootnum,next-bootnum}` (plus `verified` when Secure Boot is enforced).

### Boot without `initos.erofs`

An installed distro root can boot without the sidecar. Supply a working
`/sbin/init` or systemd in the distro, along with its interpreter and
runtime dependencies. A launcher whose shebang or commands point to
`/mnt/initos` (including `initos-init-nixos`) needs the sidecar or a
self-contained replacement. Disable distro services that call sidecar
tools, or point them at distro-provided tools.

Keep `initos.erofs` for `mesh-init`, `r` recovery, locked-STATE recovery, or
booting with no distro root. The standard release packer and OCI updater
also require the image; sidecar-free distro boot does not imply a
sidecar-free OCI release.

### After mesh-init takes over

Use mesh-init’s `config_dir` RPC to enable or remove workload directories
after boot. Its `pivot` RPC can replace mesh-init as PID 1 or hand off to
another prepared root. Keep STATE unlock, verified mounts, and the normal
distro handoff in InitOS; neither RPC provides those checks. Keep access
to the pivot control socket limited to trusted administrators.

## 4. Intentionally Omitted by Initrd

- **No module loading**: GPU (`i915`/`amdgpu`), Wi-Fi, audio, Bluetooth, and USB drivers remain unloaded unless loaded post-pivot.
- **No userspace `/dev` setup or `udev` metadata**: No `/dev/{fd,stdin,stdout,stderr}`, `/dev/mqueue`, `/sys/kernel/security`, or `/run/udev/data/*`.
- **No host network or identity state**: `lo` starts DOWN; no hostname (`(none)`), `/etc/hosts`, `/etc/resolv.conf`, NTP/RTC sync, `/etc/machine-id`, sysctls, swap/`zram`, or console login daemon.
- **No ACPI / shutdown supervisor** outside the distro init or `mesh-init`.

## 5. OCI Image Post-Processing & Config Choices

Stock container images (e.g., `debian:trixie-slim` or a NixOS `toplevel` closure) require light post-download preparation:

- **Deployment layout**: either keep the expanded tree under `/z/c/roots/<NAME>` with edits in place, or import into composefs CAS, build and sign `<NAME>.cfs` (`.db.sig`), and stage `/z/c/roots/<NAME>/rw` for overlay persistence. Nix flake images built by `nix-cfs build` emit a `dockerTools`-aligned container layout (`/nix/store`, `/nix/var/nix/profiles/default`, `/opt/<stem>`, `/bin`, `/etc/{passwd,group,nsswitch.conf,hosts,resolv.conf,machine-id}`, `/home/<stem>`, `/tmp`, `/var/tmp`, `/run`, `/dev`, `/proc`, `/sys`, `/mnt`).
- **Required mountpoints** (especially on read-only composefs roots): `/z`, `/mnt`, `/home` (or `/home/<stem>` for `mesh-init` app containers), `/root`, `/nix`, `/tmp`, `/var/tmp`, `/run`, `/lib/modules`, `/lib/firmware`.
- **Optional image preparation**: `/etc/machine-id`, UID/GID entries, UTF-8 locale, init entrypoint (`/sbin/init`), or opt-in `mesh-init.service` enablement.

Operators choose per image whether distro systemd or InitOS/`mesh-init` + BusyBox owns hardware and login policy:

- **Modules & devices**: keep distro `systemd-udevd` + `systemd-modules-load`, **or** mask host/module units (`systemd-modules-load`, `kmod-static-nodes`, `systemd-remount-fs`, `systemd-fsck*`, `systemd-boot-update`, `systemd-cryptsetup*`) and handle coldplug/hotplug via BusyBox (`modalias`, `mdev`, `/dev/fd` links).
- **Console login**: use the distro’s `agetty` or configure a separate console service. Standalone mesh-init has no default user login; `r` opens InitOS root recovery.
- **Networking**: use `mesh-init` + `lmesh` (including IPv6 / Wi-Fi mesh discovery) **or** distro-native networking (`NetworkManager`, `systemd-networkd`, `ifupdown`). Detailed networking remains a separate design topic.
- **Wayland & Desktop UI**: primary UI targets are lightweight Wayland compositors (`labwc`, `sway`) requiring DRM/input modules, seat access (`seatd` or `systemd-logind`), and Mesa/PipeWire. Full GNOME works when the image retains `systemd`, `systemd-logind`, `systemd-udevd` (for `libudev` seat/input/`uaccess` tags), and `dbus`.

## 6. Shared `/nix`, Per-App `/nix`, & Cross-Distro Flakes

- **Rootfs images**: receive `/z/c/nix` bound at `/nix` when the rootfs lacks `/nix/store`. Nix flakes for compositors (`labwc`, `sway`), user tools, and UI stacks can be built and installed via Nix profiles uniformly across Debian, NixOS, and minimal OCI roots without bundling desktop software into the base image.
- **Per-app `.cfs` containers (`mesh-init`)**: services launched with `RootDirectory = "/mnt/<app>"` against a `nix-cfs build` image preserve the image's verified `/nix/store` instead of binding host `/z/c/nix`, use `/home/<service>` (`$APP_HOME`) for persistent data and `/tmp` + `/var/tmp` + `/run` (`tmpfs`) for volatile state, and receive host sockets/devices explicitly via `BindPaths` / `BindReadOnlyPaths`. Note that `docker.io/nixos/nix` only ships the Nix CLI/store (pairable with `mesh-init`); a full NixOS root comes from a NixOS `toplevel` closure (see the optional [NixOS root example](3-root-nixos.md) and [user profiles](4-user-profiles.md)).

## 7. Host Config (`/z/c/initos/host.conf` — Planned)

A small machine-local `/z/c/initos/host.conf` for `mesh-init` is **planned** (not yet implemented) to hold optional static IP/netmask/gateway, hostname, DNS, and trusted CA/key — or a single host index (`0..65535`, deriving `hostNNNN` and `192.168.<hi>.<lo>` for up to 64k hosts) alongside `lmesh` IPv6 / Wi-Fi mesh discovery, while keeping distro-native network/host configuration as an equal alternative.

# Initrd Boot Behavior

Everything `initos-initrd` does between the kernel handing control to `/init`
and `switch_root`. This behavior is subject to change; the stable post-handoff
contract is [distro-contract.md](distro-contract.md).

## What Is in the Initrd

Two initrd images are built (`scripts/build.sh` `build_initrd`); the EFI
loader (`src/bin/efi.rs`) picks `INITRD-DEV.IMG` when the `SecureBoot`
variable is off (falling back to `INITRD.IMG` when the ESP lacks one) and
`INITRD.IMG` — with its `<keyid>.initrd.sig` db check — when Secure Boot is
on. The dev image is only ever selected with Secure Boot off, so it ships
unsigned.

Production `initrd.img` (cpio, `_stage_initrd`) contains only:

- `/init` — the `initos-initrd` static Rust binary, PID 1 (`src/bin/initrd.rs`
  -> `boot::cmd_boot`).
- `/opt/initos/bin/initos`.
- Skeleton directories (`/proc /sys /dev /sysroot /mnt /run /tmp /z /etc /nix` ...).
- Test initrds only: `/etc/initos-test-password` (appended by the QEMU harness).

`initrd-dev.img` (`_stage_initrd_dev`) is the same plus BusyBox with applet
symlinks, for the development emergency shell. The direct-boot kernel's
built-in initramfs (`CONFIG_INITRAMFS_SOURCE`) is the production image.

**BusyBox and scripts are not used by the boot logic.** Every mount, fs-verity,
fscrypt, TPM2, and signature check is a Rust syscall or ioctl. BusyBox is exec'd
only for the development emergency shell (Secure Boot disabled, dev initrd only);
no sidecar scripts run inside the initrd.
`/opt/initos/bin/initos` is never exec'd on the boot path — it is present for
manual use from the dev shell only.

## Boot Arguments

| Argument | Default | Purpose |
| --- | --- | --- |
| `INITOS_IMG` | `/initos/initos.erofs` | Root image, resolved against the boot slot |
| `INITOS_DATA` | `STATE` | STATE partition label or `/dev/...` path |
| `INITOS_ROOT` | — | Explicit root, or reserved `Recovery` / `mesh-init` |
| `INITOS_INIT` | — | Init override (first selection candidate) |
| `INITOS_PUB_KEY` | — | Ed25519 image key; takes priority over UEFI `db` |
| `INITOS_EFI_PATH` | `/sys/firmware/efi/efivars` | efivarfs base |
| `INITOS_STATELESS` | — | Skip STATE provisioning when `/z/c` is absent |
| `INITOS_TEST_MODE`, `INITOS_TEST_PROVISION*`, `INITOS_TEST_PASSWORD_BUDGET_SECS` | — | QEMU test fixtures only |

## Sequence

### 1. Firmware and kernel interfaces

| Path | Use |
| --- | --- |
| `…/efivars/SecureBoot-8be4df61-…` | verified-vs-dev decision; unreadable = hard fail |
| `…/efivars/BootCurrent-…`, `Boot%04X-…` | boot slot id (101/102) selects slot paths |
| `…/efivars/db-d719b2cb-…` | UEFI `db` certs for image signature checks |
| `/proc/sys/kernel/osrelease` | kernel release for `modules-<ver>.erofs` |
| `/dev/kmsg` | milestone/error mirror |
| `/sys/class/block`, `/sys/block/*`, `/dev/disk/by-label/STATE` | STATE discovery (boot disk, then global; unlabeled partition-1 fallback is dev-only) |
| `/dev/tpmrm0` | fscrypt key unseal/seal (PCR 7) |
| `/dev/urandom` | fresh host key (provisioning only) |
| `/dev/console`, `/sys/class/tty/console/active`, `/dev/ttyN` | early key capture, root menu, password prompts |
| STATE ext4 superblock | read-only `encrypt`/`verity` feature check |

### 2. STATE (`/z`)

- Mount STATE at `/z`; warn (do not repair) if `encrypt`/`verity` are missing.
- Ensure `/z/initos/<next>` exists from the firmware slot id (`101` or `102`),
  without writing ephemeral state files or symlinks under `/z/initos`.
- Prepare the boot CAS: enable fs-verity on new objects under
  `/z/initos/boot-cfs/objects`, tracked by `/z/initos/boot-cfs/.verity-ready`.
- Unlock `/z/c` (fscrypt): TPM2 unseal first, then console password
  (30 s budget, 3 attempts) decrypting `/z/initos/c.age`; fresh provisioning
  writes `c.age` and seals the TPM. Unlock creates
  `/z/c/home/root/etc`, `/z/c/home/admin/etc/mesh-init`, `/z/c/home/system/etc`, `/z/c/mnt`.
- Unlock failure with `/z/initos/c.age` present enters verified locked-state
  rescue (sidecar recovery); without it, boot fails — the verified initrd
  retries provisioning on reboot.
- Boot failure diagnostics: `/z/initos/boot-failure/initrd.log` and
  `dmesg.log`.

### 3. Root selection

Reads `/z/c/roots/` (directories only), the one-shot
`/z/c/initos/etc/next-boot`, `/z/c/initos/etc/default-root`, and per-root
NixOS selectors `/z/c/initos/etc/nixos-profiles/<NAME>`; validates NixOS
generations against `/z/c/nix` profiles and store. Console: `r` selects
`Recovery`, `t` skips the prompt, and any other keypress shows the 20 s menu
(default order per [distro-contract.md](distro-contract.md)). `Recovery` and
`mesh-init` boot the signed sidecar directly (below).

### 4. Root mount

- Conventional root: recursive bind of `/z/c/roots/<NAME>` at `/sysroot`.
- Composefs root (empty/`rw`-only registration): verified
  `/z/initos/<slot>/<NAME>.composefs` + `/z/initos/boot-cfs/objects` overlay via
  Linux >= 6.15 direct file-backed EROFS (`mnt-rt`, no loop devices), upper at
  `/z/c/roots/<stem>/rw/{upper,work}` when `/z/c` is unlocked, else a volatile
  tmpfs staged at `/.initos-root-rw` (initrd root, beside `/sysroot`).
- Image root (`INITOS_IMG`): direct file-backed EROFS mount of the verified image.

Every image is verified before mount: fs-verity digest plus signature —
`<img>.sig` (Ed25519, `INITOS_PUB_KEY`) or `<img>.<keyid>.db.sig` (UEFI `db`).
This covers `initos.erofs`, `firmware-light.composefs`,
`modules-<ver>.erofs`, and composefs roots; a numbered slot image without a
signature fails closed under Secure Boot.

### 5. Auxiliary payloads (non-fatal)

| Source (under `/z/initos/<slot>/`, slotless fallback when no slot id) | Mount |
| --- | --- |
| `firmware-light.composefs` + boot CAS | `/mnt/firmware` (composefs; dev fallback binds `firmware-objects/current/`) |
| `modules-<ver>.erofs` | `/mnt/modules/<ver>`, bound to rootfs `/lib/modules` if present |
| `initos.erofs` (sidecar) | `/mnt/initos`; each `/mnt/initos/opt/<pkg>` bound to `/opt/<pkg>` when the distro lacks it (NixOS roots skip) |
| `INITOS_IMG` when a distro root won | staged read-only at `/mnt/<stem>` |

`/z/c/opt` binds at `/opt` only when the root's `/opt` is a real empty directory.
Additional CAS images under `/nix/var/cfs/images/refs/` are mounted post-boot in
userspace (`cfs mount` / `cfs-mount@.service`). Firmware/modules binds to rootfs
`/lib/firmware`, `/lib/modules` only when those exist.

### 6. Binds, system filesystems, handoff prep

- `/z` bound at `/sysroot/z`; `/z/c/home`->`/home`,
  `/z/c/home/root`->`/root`, `/z/c/home/bluetooth`->`/var/lib/bluetooth`,
  `/z/c/nix`->`/nix` (missing target mountpoints created).
- Mounted in the new root: `proc`, `sys`, `efivars` (best-effort), `dev`,
  `dev/pts`, `dev/shm`, `run`, `sys/fs/cgroup`, `tmp`.
- `/sysroot/run/initos/boot_key` written (recovery key for `initos-login`), plus
  `/sysroot/run/initos/{current,next,current-esp,next-esp,current-bootnum,next-bootnum}`
  and `/sysroot/run/initos/verified` (when Secure Boot is enforced).
- `/sysroot/run/current-system` and `booted-system` symlinked to
  `/nix/var/nix/profiles/system` when it resolves inside the root (no NixOS
  activation runs).
- systemd handoff only: `/sysroot/run/systemd/system.conf.d/10-initos-defaults.conf`
  written; `/tmp` chmod 1777.

### 7. Init selection and exec

First executable wins (see [distro-contract.md](distro-contract.md)); the
program is `execve`d after `switch_root` and **runs as PID 1**, replacing
`initos-initrd` (systemd gets `--system`). `switch_root` MS_MOVEs `/sysroot`
to `/`, frees the old initramfs, then execs with the stripped environment.

### 8. Alternative boot paths

- **Recovery** (`r` key or `INITOS_ROOT=Recovery`): the signed `initos.erofs`
  becomes `/`; execs `/opt/initos/bin/initos-login` (from the sidecar, which
  reads `/z/initos/c.age`), `--recovery-shell` when booted with `r`.
- **mesh-init**: execs `/opt/ssh-mesh/bin/mesh-init` from the sidecar; refuses
  a legacy `/home/admin/etc/mesh-init/initos-console.toml`, requires signed
  defaults `/opt/initos/share/mesh-init/defaults/{ssh-mesh,lmesh,init-host-hook}.toml`.
- **Development emergency shell** (Secure Boot disabled only, on boot
  failure): `/opt/busybox/bin/sh` (dev-initrd BusyBox) ->
  `/mnt/initos/opt/busybox/bin/sh` -> `/bin/sh`, with `INITOS_BOOT_ERROR` set.
  Only `initrd-dev.img` ships BusyBox, so this is reachable when the EFI
  loader selected the dev initrd. The production initrd has no shell, and
  under Secure Boot the initrd exits after saving diagnostics regardless.
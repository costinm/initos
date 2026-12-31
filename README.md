# initos — Simpler Verified OS Boot and Initialization

`initos` is focused on the owner-signed host initialization and early boot.

0. [Build unsigned inputs from source](docs/0-build.md)
1. [Sign a boot release](docs/1-sign.md)
2. [Install InitOS boot](docs/2-boot-install.md), [install on an existing system](docs/2-install-existing.md), [upgrade via CFS or OCI](docs/2-boot-upgrade.md), or [use legacy OCI publish](docs/2-boot-upgrade-oci.md)
3. [Install or upgrade native NixOS](docs/3-root-nixos.md) *(optional example)*
4. [Install user profiles](docs/4-user-profiles.md) *(optional example)*

Reference: [Distro boot contract](docs/distro-contract.md) · [Initrd boot behavior](docs/initrd.md) · [OCI images and publication](docs/oci-images.md) · [Key rotation](docs/key-rotation.md) · [CFS services & upgrades](docs/cfs-services.md) · [Example `/home` templates](examples/home/README.md)

"Owner Verified" boot means the kernel, modules and initial rootfs are signed by keys owned or trusted
by the machine or mesh owner - and the EFI is locked to only allow those keys, instead of keys
from other vendors. Currently the EFI 'db' key is used to check all components in the early boot
sequence - including kernel modules and the read only rootfs, and should be setup with only the
owner keys.

By integrating **UEFI Secure Boot**, **fs-verity**, and **TPM2 policies**, it decouples the bootloader
and kernel verification and TPM unlock from the host OS, providing a container-like read-only environment
to run any Linux distribution - with the job of handling Grub/kernel/modules separate from the
main rootfs (as it would be in a container).

The goal is to simplify verified boot for common physical machines, replacing the usual Initrd (dracut, etc)
with a _minimal_ and easier to understand and review boot process. Minimal is the key, keeping only features
that can't be removed - to make it easier to understand what is actually happening and how the trust model
is enforced.

On most Linux distros the EFI uses Microsoft keys and a stub that signs a broad set of kernels, with
modules signed by the distribution owner along with the kernel. When 'MOK' (machine owner key) is
supported for user-built kernels, the user keys are used in addition to all the existing vendor and
platform keys, with a very complicated dance.

The current init is using TPM2 to unlock a 'system' dir using fs-crypt - instead of the more common
and less flexible LUKS. This allows the owner to have additional dirs with different fs-crypt
keys, unlocked later - as well as un-encrypted but fs-verity checked images in different dirs.

---

## Architecture Overview

The boot chain establishes a secure path from the UEFI firmware up to the execution of the target operating system:

```
┌──────────────────────────────────────────────────────────┐
│  EFI Loader (src/bin/efi.rs) or direct-EFI kernel        │
│  · Verifies kernel & embedded initrd via UEFI db         │
│  · Hands over to Linux kernel                            │
└────────────────────────────┬─────────────────────────────┘
                             │
┌────────────────────────────▼─────────────────────────────┐
│  initos-initrd (src/bin/initrd.rs, /init in initrd.img)  │
│  ┌─────────────────────────────────────────────────────┐ │
│  │ mount.rs  — /proc, /sys, /dev, find STATE, EROFS    │ │
│  │ verity.rs — fs-verity enable / measure (ioctl)      │ │
│  │ verify.rs — UEFI db RSA/X.509 & optional dev Ed25519│ │
│  │ state.rs  — TPM2 unseal + age recovery + fscrypt v2 │ │
│  └─────────────────────────────────────────────────────┘ │
└────────────────────────────┬─────────────────────────────┘
                             │
┌────────────────────────────▼─────────────────────────────┐
│  Signed sidecar (/mnt/initos) & distro handoff           │
│  · initos CLI (src/main.rs), initos-login (src/bin/login)│
│  · Generic handoff to /sbin/init or systemd, or          │
│    explicit sidecar Recovery / mesh-init boot            │
└──────────────────────────────────────────────────────────┘
```

InitOS uses partition labels and `fs-verity` signatures verified against UEFI `db` to validate all host images.

---

## Core Benefits

- **Zero-Trust Boot Chain**: Validates everything from the UEFI Secure Boot DB keys all the way up to the filesystem blocks using fs-verity Merkle trees.
- **Host Portability**: Replaces machine-specific ramdisks. The same static `initos` initrd binary works across all physical servers.
- **Boot updates**: Pull a signed CFS or HTTP/OCI release (`cfs` execs `cfs-oci` automatically) with `initos-upgrade`, verify every image against UEFI `db`, write the inactive EFI slot, then arm and promote with `initos-boot-next` and `initos-promote`.
- **Encryption**: Out-of-the-box support for TPM2 sealing (locked to PCR 7 policies with automatic anti-replay extension lockout) or passphrase recovery, using fscrypt v2 directory encryption.
- **Auditable & Small**: Written in Rust with minimal dependencies, replacing thousands of lines of shell scripting in standard initramfs generators.

---

## Boot Sequence Details

1. **Firmware Stage**: The UEFI firmware executes `\EFI\BOOT\BOOTX64.EFI` from an active `64 MiB` VFAT slot (`InitOS 101` or `InitOS 102`, either the `src/bin/efi.rs` loader or a direct-EFI kernel), verifying the kernel and initrd against the Secure Boot `db` certificates.
2. **Mounting Pseudo Filesystems**: Upon initrd start, `initos-initrd` (`/init`) runs as PID 1 and mounts `/proc`, `/sys`, and `/dev`.
3. **Partition & State Discovery**: `initos-initrd` locates the ext4 `STATE` partition (`encrypt,verity`), mounts it at `/z`, and unlocks `/z/c` via TPM2 or recovery passphrase.
4. **fs-verity Verification**: Using `/z/initos/boot-cfs/objects`, it verifies active-slot images under `/z/initos/<slot>/` (`initos.erofs`, `firmware-light.composefs`, `modules-<VER>.erofs`) against their `.db.sig` signatures using UEFI Secure Boot `db`, mounts them via Linux >= 6.15 direct file-backed EROFS (`mnt-rt`, no loop devices), and exports vetted `db` certificates to `/run/trust/cfs/` for post-boot `cfs` verification.
5. **Sidecar Mount & Switch Root**: The selected OS root is mounted at `/sysroot` with `STATE` bound at `/z` and the verified sidecar mounted at `/mnt/initos`; `initos-initrd` then hands off generically to an executable override, `/sbin/init`, or systemd (`INITOS_INIT` can override for testing).

---

## Partition Layout

A standard installation uses GPT partitions `101`, `102`, and `1`:

| Partition | GPT # | Typical Size | Filesystem | Purpose |
|-----------|-------|--------------|------------|---------|
| `InitOS 101` | 101 | 64 MiB | VFAT | Active UEFI Boot (Kernel, Loader, Initrd) |
| `InitOS 102` | 102 | 64 MiB | VFAT | Alternate UEFI Boot (A/B updates) |
| `STATE` | 1 | 16+ GB | EXT4 (`encrypt,verity`) | Slot images, CAS objects, and encrypted user/OS data |

### Layout on `STATE` Partition (`/z`)

- `/initos/<slot>/` & `/initos/boot-cfs/objects/` — Signed slot payloads (`boot-initos-signed.vfat`, `initos.erofs`, `firmware-light.composefs`, `modules-<VER>.erofs`) backed by `fs-verity`-sealed CAS objects.
- `/c/` — `fscrypt` v2-encrypted directory for persistent state (`/c/home/`, `/c/nix/`, `/c/initos/`), machine config, and writable distro roots (`/c/roots/<NAME>`).
- `/composefs/` — Signed distro/workload composefs metadata refs (`/composefs/images/refs/*.composefs`) and shared CAS objects (alongside post-boot CFS mounts under `/nix/var/cfs`).

---

## Developer Tooling & Verification

The `initos` binary provides subcommands for images, verification, encryption, and TPMs (alongside `initos-initrd` for PID 1 and `initos-login` for console authentication).

### Subcommands

Run `initos help` to list all subcommands:
- `initos verify <IMAGE>` / `mount_slot <IMG> <DIR>`: Verify `fs-verity` digest + `.sig` signature (using UEFI `db`, or `INITOS_PUB_KEY` in dev mode) and mount a slot image via Linux >= 6.15 direct file-backed EROFS (no loop devices).
- `initos verity-enable [--full] <OBJECTS_DIR>` / `verity-provision <OBJECTS_DIR>`: Enable and audit `fs-verity` on digest-named CAS trees.
- `initos init-c [STATE]`: Provision or resume `fscrypt`, age recovery, and TPM2 sealing on `STATE` (default `/z`).
- `initos primary` / `seal` / `unseal` / `lock_tpm` / `tpm_clear`: TPM2 primary key creation, PCR SHA256:7 sealing/unsealing, PCR 7 locking, and reset.
- `initos fscrypt <PATH>` / `fscrypt-setup <DIR>`: Unlock or provision `fscrypt` v2 policies.
- `initos encrypt` / `decrypt` / `recovery-encrypt`: Multi-recipient age/X25519 encryption and decryption.
- `initos console-login` / `boot` / `nixos-boot` / `efi`: Console login compat wrapper (`initos-login`), initrd boot entrypoint, per-root NixOS activation helper, and EFI variable inspection.

---

## Build and Development Cycle

The build uses the top-level flake (`initos-signer`), `linux/` (`kernel-host`), `vm/` (initrd-free VM kernel and hypervisors), and the standalone `devenv/` flake (`initos-dev`) paired with the shared `rust-dev` environment from `ssh-mesh/devenv`.

One-time setup with `nix build`:

```sh
nix build github:costinm/ssh-mesh?dir=devenv#rust-dev -o ~/opt/rust-dev
nix build path:devenv#initos-dev -o ~/opt/initos-dev
```

`scripts/build.sh` and `./tests/run.sh` automatically source `~/opt/rust-dev/bin/activate` and `~/opt/initos-dev/bin/activate` when tools are not already on `PATH` (or activate them directly with `. ~/opt/rust-dev/bin/activate` and `. ~/opt/initos-dev/bin/activate`, and `deactivate` to restore):

```sh
./scripts/build.sh                    # build static musl binaries
./scripts/build.sh efi                # build x86_64-unknown-uefi loader
./tests/run.sh                        # run unit, offline, and package tests (use `all` for QEMU)
vm/tests/vmrun_distro.sh /opt/vm      # smoke-test the single-export distro boot
```

## Background

The main reason for writing this is that I got too frustrated with having to deal with Grub and Dracut and the general model of Linux booting - where each machine has to create its own init image that only work on that machine. Security is so complicated and likely to fail that few bother - and the fundamental design of having each host deal with signing and building the boot image is IMO fundamentally flawed.


## Notes/rationale

- The EFI DB is critical to verify the EFI - zero trust in distributions, so my own key signing EFI. I can also use the same key to sign kernel, cmdline and the images. Custom EFI loader is used instead of Limine for better secure boot integration and minimal features - the EFI doesn't need to be recompiled or patched with keys. UKI EFI has no clear benefits - looked pretty closely and complexity is not worth it.

- minimum and optional initrd - only verifies rootfs image with fsverity, using the public key from the signed config file.
This also works as a separate dm-verity partition - but a bit more complicated. Scripts create this as well.

- We need a writable disk anyway - ext4 has fsverity/fscrypt and good enough for a STATE partition holding signed images, signed configs and encrypted home and configs. Additional btrfs/LVM/etc disks can be used as needed.

- Small A/B partitions for EFI. The EXT4 partition holds versioned images, modules and everything else.

- using fsverity/fscrypt is useful post boot for a lot of other use cases, more dynamic. Upgrades involve just copying files.

- the model works well with central build system - where all signing happens. All other machines just get signed images and signed configs.

Spent a lot of time to get TPM/2 work - but I think it is only useful for unattended server reboot. For laptops - entering a password after boot is not a huge effort.

## EFI loader

1. Limine is a relatively minimal boot loader that works well. The config, initrd can
be signed along with the bootloader, it works pretty well.

2. Using a linux kernel with initrd and command line built in (compiling the kernel after
the initrd is generated) is also possible and avoids an extra step. It assumes kernel
doesn't accept additional command line options.

3. I wrote (with LLM help) a very minimal loader, using the DB key (same key used to sign
the EFI) to also sign kernel/config - to simplify the steps and allow them to be updated
independently of the EFI (not the case with limine). Works well - except on one old
laptop.

Either one seems to work fine and make different tradeoffs.

The boot partitions only hold the kernel, bootloader and configs (in option 2 - only
the kernel as EFI/BOOT/BOOTX64.EFI).

Assuming 2 ESP boot partitions (`InitOS 101` and `InitOS 102`) this can be updated safely by replacing
the entire partition with a new image.

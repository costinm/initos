# Upgrade InitOS boot

Each booted InitOS slot exposes `/run/initos/{current,next,current-esp,next-esp,current-bootnum,next-bootnum,verified}` and `/mnt/initos/opt/initos/bin`.

## One-time config

Set the default remote on encrypted STATE in `/z/c/initos/cfs.conf` (never under unencrypted `/z/initos`):

```ini
# CFS over SSH:
remote = signer
# Or OCI (`cfs pull` automatically execs `cfs-oci`):
# remote = http://signer:15031/cfs
# remote = oci://ghcr.io/<owner>
```

Never store trust keys in unencrypted `/z/initos/boot-cfs/trust`. Put persistent non-UEFI CFS signer keys on encrypted STATE under `/z/c/initos/trust/<16-hex-key-id>` (alongside `/z/c/initos/cfs.conf`). At boot, InitOS exports UEFI `db` certs and `/z/c/initos/trust/*` into tmpfs `/run/trust/cfs/` for root/system `cfs` (regular non-root users keep using `~/.config/cfs/` and ignore `/run/trust/cfs`).

On hosts booted from an older initrd (or after changing `/z/c/initos/trust` without rebooting), run:

```sh
initos export-trust
```

Pass `TARGET` explicitly to override `remote` or select `initos-boot-gpu` manually (NVIDIA hosts auto-select `initos-boot-gpu`).

## Upgrade (3 simple scripts)

Normal CFS images (such as `initos-signer`) use plain `cfs` against `/nix/var/cfs`. Boot upgrades use three small scripts from `/mnt/initos/opt/initos/bin`:

```sh
# 1. Pull slot + firmware into /z/initos/boot-cfs (only missing objects transfer),
#    verify against UEFI db, and dd boot-initos-signed.vfat to /run/initos/next-esp:
/mnt/initos/opt/initos/bin/initos-upgrade

# 2. Set EFI BootNext to /run/initos/next-bootnum and reboot (or pass --no-reboot):
/mnt/initos/opt/initos/bin/initos-boot-next

# 3. After confirming the new slot booted cleanly, make it first in BootOrder:
/mnt/initos/opt/initos/bin/initos-promote
```

- `initos-upgrade [TARGET]` pulls into `/z/initos/boot-cfs` because early boot mounts firmware from `/z/initos/boot-cfs/objects` before `/nix` is mounted, and `/z/initos` may live on a different disk from `/nix` (allowing hardlink `cfs checkout` directly into `/run/initos/next`). `cfs pull` handles both CFS and HTTP/OCI remotes (execing `cfs-oci` automatically for OCI remotes).
- `initos-boot-next [--no-reboot]` sets one-shot `BootNext` via `efibootmgr -n` and reboots.
- `initos-promote` moves `/run/initos/current-bootnum` to the front of `BootOrder` via `efibootmgr -o` while preserving other entries.

## Unattended cron

```cron
0 4 * * * /mnt/initos/opt/initos/bin/initos-promote && /mnt/initos/opt/initos/bin/initos-upgrade && /mnt/initos/opt/initos/bin/initos-boot-next --no-reboot
```

## Signer quick reference

On the signer, import signed boot images into CFS (see [Sign a boot release](1-sign.md)):

```sh
"$SIGNER/bin/sign.sh" import-cfs target/signed
```

Serve over SSH (`cfs serve`, automatic for `cfs pull`) or HTTP (`cfs-oci serve --listen 0.0.0.0:15031`).

---

For legacy `initos-oci publish` registries (`regctl`), see [Upgrade from OCI](2-boot-upgrade-oci.md). For fresh disks or offline copies, see [Install InitOS boot](2-boot-install.md).

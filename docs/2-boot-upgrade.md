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

Never store trust keys in unencrypted `/z/initos/boot-cfs/trust`. System `cfs` defaults to `/z/c/initos/trust/<16-hex-key-id>` on encrypted STATE (falling back to `/run/trust/cfs`, then `<cas>/trust`; regular non-root users use `~/.config/cfs/trust/`). (`initos export-trust` and `initos verify` remain available for debugging and inspecting UEFI `db` keys, but upgrades do not require them.)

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

## Runtime packages

After upgrading or booting a slot, pull runtime packages into `/opt`:

```sh
for pkg in remote-unlock ssh-mesh dmesh; do
  cfs pull "$pkg"
  d="/nix/var/cfs/checkouts/$pkg-$(basename "$(readlink "/nix/var/cfs/images/refs/$pkg.cfs")" | cut -c1-8)"
  cfs checkout "$pkg" "$d"
  ln -sfn "$d" "/opt/$pkg"
done
cfs pull ui && nix-cfs checkout ui
```

See [examples/home](../examples/home/README.md) for host-neutral `admin`, `system`, `net`, and `root` configs.

## Upgrading from an older InitOS slot

If the booted slot predates `/run/initos/*` or `cfs` boot upgrades, follow [Install or upgrade InitOS on an existing running system](2-install-existing.md).

## Unattended auto-upgrade

With `examples/home/admin/etc/mesh-init/initos-upgrade.toml` installed, register a daily `mesh-init` job:

```sh
mesh unix:///run/mesh/mesh-init/mesh.sock.fval mesh-init schedule_job \
  'config={"name":"initos-upgrade","service":"initos-upgrade","schedule":{"periodic_secs":86400},"constraints":{"network_type":"any"},"persisted":true}'
```

Classic cron equivalent:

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

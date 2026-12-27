# Upgrade InitOS boot

Each booted InitOS slot exposes `/run/initos/{current,next,current-esp,next-esp,current-bootnum,next-bootnum,verified}` and `/mnt/initos/opt/initos/bin`.

## One-time config

Set the default remote on encrypted STATE in `/z/c/initos/cfs.conf` (never under unencrypted `/z/initos`):

```ini
# CFS over SSH:
remote = signer
# Or OCI (`cfs-oci`):
# remote = http://signer:15031/composefs
# remote = oci://ghcr.io/<owner>
```

Install the signer public key (e.g. `db.crt`) under `/z/initos/boot-cfs/trust/<key-id>` (or `/run/trust/cfs/<key-id>`). Pass `TARGET` explicitly to override `remote` or select `initos-boot-gpu` manually (NVIDIA hosts auto-select `initos-boot-gpu`).

## Upgrade

Upgrade the inactive slot in one command using the tools inside the booted `initos.erofs` sidecar (`/mnt/initos/opt/initos/bin`), verify every image against UEFI `db`, write `/run/initos/next-esp`, and arm `BootNext`:

```sh
/mnt/initos/opt/initos/bin/initos-upgrade
```

Useful options:
- `--reboot` — reboot immediately after arming `BootNext`
- `--no-arm` — stage the slot and write `/run/initos/next-esp` without changing `BootNext`
- `[TARGET]` — pull a specific ref or OCI URL instead of `/z/c/initos/cfs.conf`

`initos-upgrade` pulls `initos-boot` into `/z/initos/boot-cfs`, checks out the flat slot tree directly into `/run/initos/next`, pulls `initos-boot-firmware` only when `firmware-light.composefs` has missing objects, verifies every payload with `initos verify`, writes `/run/initos/next-esp`, and arms `BootNext` from `/run/initos/next-bootnum`. It exits cleanly without rewriting the ESP when already running or staged. Upgrade binaries and scripts ship inside `initos.erofs` and update with each boot slot.

## Unattended cron

```cron
0 4 * * * /mnt/initos/opt/initos/bin/initos-upgrade --promote
```

`--promote` moves `/run/initos/current-bootnum` to the front of `BootOrder` before overwriting the other slot; without `--promote`, `initos-upgrade` refuses to overwrite a slot that is still first in `BootOrder`.

## Promote after testing

After booting the new slot and confirming it works, make it primary:

```sh
efibootmgr -o "$(cat /run/initos/current-bootnum),$(cat /run/initos/next-bootnum)"
```

## Signer quick reference

On the signer, import signed boot images into CFS (see [Sign a boot release](1-sign.md)):

```sh
"$SIGNER/bin/sign.sh" import-cfs target/signed
```

Serve over SSH (`cfs serve`, automatic for `cfs pull`) or HTTP (`cfs-oci serve --listen 0.0.0.0:15031`).

---

For legacy `initos-oci publish` registries (`regctl`), see [Upgrade from OCI](2-boot-upgrade-oci.md). For fresh disks or offline copies, see [Install InitOS boot](2-boot-install.md).

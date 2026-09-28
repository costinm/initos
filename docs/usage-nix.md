# Managing InitOS with Nix

These instructions are for a trusted build/sign machine that has Nix. 

We fetch the InitOS flake from GitHub, build the signer and generic kernel
artifacts locally, and retain the generic host-tool closure for transfer to
another Nix machine.

The signed boot artifacts are built and signed - ready to distribute. They can
also be produced by the protected GitHub Actions signing path described below.

## Build the required outputs

```sh
initos=github:costinm/initos
linux="$initos?dir=linux"

# The kernel build also pulls its modules and firmware; GPU hosts use the
# separate kernel-host-nvidia payload (not built by the regular flows).
kernel=$(nix build --refresh --no-link --print-out-paths "$linux#kernel-host")

# Retained Nix output links: these are registered as GC roots. The host root
# includes SSH-mesh but no NVIDIA userspace or CUDA workloads.
mkdir -p "$HOME/opt"
signer=$(nix build --refresh --out-link "$HOME/opt/initos-signer" "$initos#initos-signer" --print-out-paths)

host=$(nix build --refresh --out-link "$HOME/opt/initos-host" "$initos#initos-host" --print-out-paths)
```

The signer and host links are Nix GC roots, so their complete closures are
retained. The kernel is intentionally built with `--no-link`; once signing has
produced ordinary files in `$output_dir`, its kernel, modules, and firmware can
be garbage-collected and rebuilt when needed.

## Create signed artifacts

Keep the keys only on this trusted machine. `db.key` and `db.crt` must be in
`~/.ssh/initos`; `image_key.pem` is created there if it is absent.

```sh
output_dir="$PWD/initos-signed"
mkdir -p "$output_dir"

SECRETS="$HOME/.ssh/initos" \
  "$signer/bin/sign.sh" artifacts "$output_dir" "$kernel/opt/kernel-image" "$signer"
```

The result is in `$output_dir/img`, including the signed kernel/initrd, module
and firmware EROFS images, their signatures, and
`boot-initos-signed.vfat`.

## GitHub signed rolling release

The `Nix Build` workflow signs at the end of its ordinary build job, reusing
the signer and kernel outputs already built by that job. Trusted signing runs
only for a `main` push when `INITOS_SIGNING_KEYS_B64` is available. Pull
requests and builds without that secret sign with the obviously insecure keys
under `prebuilt/testdata/uefi-keys`, so the complete signing and packaging path
is still tested; those outputs are workflow artifacts but are never published
as `signed-rolling`. Keep the real key as a repository or organization secret
available to this workflow; a protected GitHub Environment cannot be attached
to only the final steps of a job.

The secret is a base64-encoded gzip tar containing the existing contents of the
trusted signing directory:

```sh
tar -C "$HOME/.ssh/initos" -czf - \
  PK.crt PK.cer PK.esl PK.auth \
  KEK.crt KEK.cer KEK.esl KEK.auth \
  db.key db.crt db.cer db.esl db.auth \
  root.pem \
  | base64 -w0 \
  | gh secret set INITOS_SIGNING_KEYS_B64
```

GitHub secrets are limited to 48 KB. Check the encoded byte count before
uploading if extra material is added. The workflow refuses to generate missing
keys and publishes no private key files. Only `db.key`, which signs the EFI
loader, kernel, initrd, modules, firmware, and root image, is uploaded; keep the
PK, KEK, and mesh-root private keys offline. Protect `main` and require review
for workflow changes, because any trusted workflow with access to this secret
is part of the signing trust boundary.

The rolling release contains these stable signed assets when signing was
authorized:

```text
initos-signed-slot.tar.gz
SHA256SUMS
firmware-oci-baseline.objects
firmware-oci-current.objects
```

`initos-signed-slot.tar.gz` contains exactly the signed files installed into
`/z/img/101` or `/z/img/102`: `boot-initos-signed.vfat`, the InitOS image and
signatures, signed module EROFS images, and the signed
`firmware-light.composefs` metadata image. Firmware regular-file content lives
in the shared `/z/img/composefs/objects` CAS and is transported through
`ghcr.io/<owner>/initos-firmware` for GitHub builds.
There is intentionally no full firmware EROFS or signed-artifact NAR:
the release does not transfer a Nix closure full of mostly unchanged inputs.

The composefs metadata uses a fixed epoch and worker count and is reproducible
for identical input trees. Build it and its digest-indexed source CAS with:

```sh
nix build ./linux#firmwareImagesLight --out-link target/initos-firmware-light
```

`firmware-light.basedir` contains the slot-relative `../../composefs/objects`
marker; it never embeds a build-host path.

The independent composefs-rs firmware-CAS experiment runs manually or weekly
in `composefs-firmware.yml`. It publishes only its object-store OCI artifact
and rolling inventory; it is not part of a signed boot release. When that
experiment gains a receiver, its InitOS-owned repository root is
`/z/initos/cfs`. Keep general Nix closure repositories at `/z/cfs`; these
short names deliberately distinguish the new repositories from the existing
boot-slot `/z/img/composefs` layout until that runtime is migrated.
The kernel configuration enables built-in EROFS, file-backed EROFS,
OverlayFS/metacopy, and fs-verity. Boot requires the slot-local signed composefs
metadata and the shared fs-verity object store; it does not fall back to a
self-contained firmware image.

The composefs-rs firmware-CAS OCI experiment is published separately as
`ghcr.io/<owner>/initos-firmware-composefs`. It follows the same periodic
baseline and bounded-20-percent-delta policy as the established firmware OCI
artifact. It transports only repository objects today; it does not replace the
signed boot firmware image or its established `/z/img/composefs/objects` CAS.

Local and GitHub release builds use the same entry point. All mutable local
build/sign/package state stays below the checkout's ignored `target/`
directory; Nix derivation results remain in `/nix/store`:

```sh
SECRETS=/path/to/uefi-keys REVISION=$(git rev-parse HEAD) \
  scripts/build-release.sh target/release
```

GitHub Actions invokes this command after choosing protected or checked-in
test keys, uploads the slot archive and checksum, and publishes the firmware
CAS as `ghcr.io/<owner>/initos-firmware:<revision>`. The `baseline` tag is
replaced when the compressed cumulative delta exceeds 20 percent of its layer;
`latest` and revision tags select the current baseline-plus-delta manifest.

Import OCI firmware before installing its corresponding slot archive:

```sh
sudo initos-firmware-oci import \
  docker://ghcr.io/OWNER/initos-firmware:REVISION \
  /path/to/firmware-light.composefs
```

The importer validates every digest-named object, enables fs-verity on its
inode, and verifies that the metadata image has no missing objects.

## Configure NixOS hosts

`SIGN_HOST` is the build and firmware source machine; `SERVER_HOST` is a
separate server.
Both the server and UI NixOS configurations enable `git-hashing` and
`ca-derivations` and install Git, composefs, and fsverity-utils, but neither
configuration implicitly turns that machine into the firmware publisher.

The checked-in UI and server configurations are hostname-neutral templates.
Run the orchestration script on the trusted build machine. It renders the
hostname, evaluates and builds the system using that machine's configured Nix
caches, exports the complete closure over ordinary SSH, and only then asks the
target to install the pushed configuration and activate that exact system:

```sh
sidecar/bin/setup-nixos \
  examples/ui/etc/nixos/configuration.nix "${UI_HOST}" "root@${UI_HOST}"

sidecar/bin/setup-nixos \
  examples/server/etc/nixos/configuration.nix "${SERVER_HOST}" "root@${SERVER_HOST}"
```

The target-side `initos-upgrade configure CONFIGURATION_NIX SYSTEM_PATH`
command does not evaluate or build. It verifies that the imported store path is
present, creates a durable record under `/z/c/initos/upgrades`, updates the
NixOS system profile, and runs that system's `switch-to-configuration switch`.
Each record contains the new and previous configurations, system store path,
activation log, status, boot-manager snapshots, and current/next slot details.
The newest record is linked as `/z/c/initos/latest-upgrade`; the observed slot
is also written to `/z/c/initos/current-slot`. Records from the last 21 days and
at least the newest 10 records are retained. `/etc/nixos/configuration.nix` is
not replaced because target-side evaluation is no longer part of this path.

After successful activation, the build-side command sets UEFI `BootNext` to the
single boot entry for the alternate InitOS partition (101 or 102). This is a
one-shot setting and does not change `BootOrder`. Pass `--reboot` only when the
machine should reboot immediately:

```sh
sidecar/bin/setup-nixos \
  examples/server/etc/nixos/configuration.nix "${SERVER_HOST}" \
  "root@${SERVER_HOST}" --reboot
```

Permanently changing the active/default slot is deliberately a separate future
operation, performed only after the new slot has soaked successfully. Thus the
target does not need to contact a binary cache during reconfiguration.

Both configurations enable `initos-rc-local.service`. After local filesystems
are available, systemd checks for `/z/c/initos/rc.local` and, when present,
executes it with Bash. The file remains host-local and must provide any PATH or
other environment needed by its commands. Inspect failures with:

```sh
systemctl status initos-rc-local.service
journalctl -u initos-rc-local.service -b
```

## Import on the master and promote through canary

On the canary (or a trusted staging machine with access to its state
partition):

```sh
mkdir -p "$HOME/releases/initos"
initos-upgrade fetch costinm/initos signed-rolling "$HOME/releases/initos"
sudo initos-upgrade install "$HOME/releases/initos" /dev/nvme0n1 102 --write
```

The command verifies `SHA256SUMS`, stages both archives, preserves the prior
slot as `/z/img/102.previous` until the boot image write succeeds, and then
writes `boot-initos-signed.vfat` to partition 102. Boot the canary and validate
it before installing the inactive slot on the remaining machines. A leftover
`.previous` directory means an earlier upgrade did not complete and must be
reviewed before retrying.

## Transfer host tools and NVIDIA compute to a Nix host

The remote machine must already run Nix and accept `ssh://` Nix-store access.

Copy the one root so Nix transfers its complete closure:

```sh
remote=host.example

nix copy --to "ssh://$remote" "$host_with_nvidia"
ssh "$remote" \
  "nix-store --add-root /nix/var/nix/gcroots/initos-host --indirect -r '$host_with_nvidia'"
```

# Post sign instructions

## Copy signed images to a boot slot

Initos consists of an EFI partition image (boot-initos-signed.vfat), with partition number 101, 102, ... and a set of files that need to be placed on a ext4 partition labeled STATE containing img/101, etc - the boot partition number is the 'slot' - allowing safe A/B upgrade. The boot process mounts the STATE partition to /z, mounts the verified erofs images
and unlocks a /z/c fscrypt directory containing homes, the real root, nix, etc.

Ensure the remote login account can write the selected slot directory (or
prepare it with `sudo install -d /z/img/$slot`). Then copy the signed images to each slot that should receive the update:

```sh
slot=101 # alternate with 102
ssh "$remote" "sudo install -d /z/img/$slot"
scp "$output_dir/img/"* "$remote:/z/img/$slot/"

disk=/dev/sda
ssh $remote dd if=/z/img/$slot/boot-initos-signed.vfat of=${disk}${slot}
```

## Fresh install

```sh
DISK=/dev/nvme0n1
suffix=p

sfdisk --label gpt "$DISK" <<EOF
label-id: gpt

partition-101 : size=64M, name="BOOT1", type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B
partition-102 : size=64M, name="BOOT2", type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B
partition-1   : size=+, name="STATE"
EOF


mkfs.ext4 -L STATE -O encrypt,verity ${DISK}${suffix}1

mkdir -p /mnt/STATE 
mount ${DISK}${suffix}1 /mnt/STATE

setup-initos-host init_c


```

To setup TPM:

```sh

pass=$(initos decrypt /mnt/STATE/initos/c.age )

echo -n $pass | initos seal --dev


```

# Additional packages

These are intentionally excluded from the normal host and signing closures.

```sh
# The server example intentionally includes CUDA llama.cpp and NVIDIA
# userspace in its NixOS closure. Its standalone profile is useful when only
# the runtime payload is being deployed; it is not part of generic InitOS.
# About 5 GB.
llama=$(nix build --refresh --out-link "$HOME/opt/llama" --print-out-paths "$initos?dir=examples/server/gpu")

# Build and sign the paired GPU server slot; generic builds keep kernel-host.
KERNEL_HOST_ATTR=kernel-host-nvidia scripts/build-release.sh

# `ssh://` can fail while copying a content-addressed output when the remote
# store does not implement `registerDrvOutput`.  Export/import transfers the
# same complete closure without that remote-store operation.
nix-store --export $(nix-store -qR "$llama") | ssh "$remote" 'nix-store --import'
ssh "$remote" \
  "sudo nix build --out-link /opt/llama '$llama'"


# VM kernel, launch scripts, and hypervisor tools for VM hosts.
# About 1.57 GB
nix build --refresh --out-link "$HOME/opt/initos-vm" "$initos#vm"
```

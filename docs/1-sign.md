# Sign a boot release

Sign with a key whose public certificate is enrolled on your targets.
Keep the private key on the signer. See [key rotation](key-rotation.md)
to change the enrolled key.

## Create signing keys on first use

Set `SECRETS` to an absolute key directory outside the checkout. For a new
key only:

```sh
mkdir -m 700 -p "$SECRETS"
export SECRETS
target/nix/signer/bin/sign.sh sign_init
```

With the signer container instead, run `sign_init` with that directory
mounted at `/keys`:

```sh
podman run --rm --network=none -e SECRETS=/keys \
  -v "$SECRETS:/keys" "$SIGNER_IMAGE" sign_init
```

## Build and sign locally for development

Use the [unsigned Nix outputs](0-build.md), either built here or copied
to the signer. Set `SIGNER` to the signer output and `KERNEL` to the
kernel output’s `opt/kernel-image` directory.
Use fresh output directories; `target/release` belongs to Cargo.

```sh
export SECRETS
SIGNER=$(readlink -f target/nix/signer)
KERNEL=$(readlink -f target/nix/kernel)/opt/kernel-image
"$SIGNER/bin/sign.sh" sign-boot target/signed "$KERNEL" "$SIGNER"
```

### Import into CFS

Import the flat signed boot slot (`initos-boot`) and firmware object closure
(`initos-boot-firmware`) into the local CFS (`/nix/var/cfs` or `CFS_CAS`; `sign.sh` also accepts `--cas DIR`) for
[InitOS boot upgrades](2-boot-upgrade.md):

```sh
"$SIGNER/bin/sign.sh" import-cfs target/signed "$KERNEL"
"$SIGNER/bin/sign.sh" import-signer "$SIGNER"
```

`import-cfs` uses `initos-boot-gpu` / `initos-boot-gpu-firmware` automatically
when `nvidia-compute.erofs` is present.

### Pack for offline copy or legacy OCI

```sh
"$SIGNER/bin/initos-oci" pack target/signed "$KERNEL/composefs-objects" target/packed
```

Copy the packed release for [installation](2-boot-install.md#install-from-a-copied-release)
or [upgrade](2-boot-upgrade.md). To distribute it through an OCI registry, see
[OCI publication](oci-images.md#publish-the-exported-release).

## Pull the unsigned images

Set `SIGNER_IMAGE` and `KERNEL_IMAGE` to your
[builder’s published references](oci-images.md#publish-the-unsigned-images)
or use the [GitHub images](oci-images.md#image-names):

```sh
SIGNER_IMAGE=ghcr.io/costinm/initos-signer:latest
KERNEL_IMAGE=ghcr.io/costinm/initos-kernel-artifacts:latest
podman pull "$SIGNER_IMAGE"
podman pull "$KERNEL_IMAGE"
```

Use `latest-gpu` for the NVIDIA kernel. Sign and pack in a fresh directory
on the signer:

```sh
podman run --rm --network=none -e SECRETS=/keys \
  -v "$SECRETS:/keys:ro" -v "$PWD:/work" \
  --mount "type=image,source=$KERNEL_IMAGE,target=/kernel,rw=false" \
  "$SIGNER_IMAGE" sign-boot /work/signed /kernel/opt/kernel-image /

podman run --rm --network=none --entrypoint /opt/initos/bin/initos-oci \
  -e SECRETS=/keys -v "$SECRETS:/keys:ro" -v "$PWD:/work" \
  --mount "type=image,source=$KERNEL_IMAGE,target=/kernel,rw=false" \
  "$SIGNER_IMAGE" pack /work/signed /kernel/opt/kernel-image/composefs-objects /work/release
```

The result is `release/`. Copy it directly or
[export it for OCI](oci-images.md#export-the-release-for-oci).

## Sign in GitHub Actions

If you trust GitHub Actions with the signing key, set
`INITOS_SIGNING_KEYS_B64` in your fork’s `signing` environment to the key
archive containing `db.key` and `db.crt`. Run **Sign InitOS Release** on
`main` with the desired unsigned input tags. It uses
[incremental firmware publication](oci-images.md#publish-with-incremental-firmware).
Use the versioned tag from the job summary to roll out the exact release.

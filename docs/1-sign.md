# Sign and publish a boot release

Use OCI for registry distribution, or [build and sign locally](#build-and-sign-locally-for-development)
and copy the packed release directly over SSH.

## Choose where to build and sign

| Build | Sign | What you trust |
| --- | --- | --- |
| [Your infrastructure](0-build.md#build-from-local-sources) | Your signer | Your build inputs, builder, and signer. Your signing key stays on your infrastructure. |
| [GitHub Actions](#pull-the-unsigned-images) | Your signer | GitHub supplies the unsigned binaries you sign. Your signing key stays on your infrastructure. |
| [GitHub Actions on your fork](#sign-in-github-actions) | GitHub Actions on your fork | GitHub and your fork’s workflow handle both the build and your signing key. |

In every case, use a key whose certificate is enrolled on your targets.
The upstream project’s signed releases are for machines that trust the
upstream key.

To change the enrolled signing key, see [key rotation](key-rotation.md).

## Sign in GitHub Actions

If you trust GitHub Actions with your signing key, configure
`INITOS_SIGNING_KEYS_B64` in your fork’s `signing` environment with the key
archive containing `db.key` and `db.crt`. Run **Sign InitOS Release** on
`main`, choosing CPU or NVIDIA and the unsigned input tags. It pulls the
published images and uses the [incremental firmware publisher](#publish-with-incremental-firmware).
Use `ghcr.io/OWNER/initos:latest` for CPU or
`ghcr.io/OWNER/initos:latest-gpu` for NVIDIA with the
[OCI updater](2-boot-upgrade.md). To deploy the exact release tested on a
canary, use the versioned tag printed in the signing job summary.

## Pull the unsigned images

On your signer, use Podman and a fresh working directory for each release.
Set `SIGNER_IMAGE` and `KERNEL_IMAGE` to the references
[published by your builder](0-build.md#publish-the-unsigned-images), or use
GitHub’s `ghcr.io/costinm/initos-signer:latest` and
`ghcr.io/costinm/initos-kernel-artifacts:latest` (`:latest-gpu` for NVIDIA).

```sh
podman pull "$SIGNER_IMAGE"
podman pull "$KERNEL_IMAGE"
```

## Create signing keys on first use

Set `SECRETS` to the absolute path of your key directory, outside the work
directory. Run this once for a new key directory to generate `db.key`,
`db.crt`, and the other key files.

```sh
mkdir -m 700 -p "$SECRETS"
podman run --rm --network=none -e SECRETS=/keys \
  -v "$SECRETS:/keys" "$SIGNER_IMAGE" sign_init
```

## Sign and pack the release

Mount the pulled kernel image read-only in the signer container. Podman
exposes its files under `/kernel`, including `/kernel/opt/kernel-image`.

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

`release/` contains the signed metadata and the ComposeFS objects it
references. Use it as input to the OCI export.

## Export the release for OCI

Use a signer image that provides `initos-oci export`. Export runs offline
and produces `release-oci/`, including a full firmware baseline.

```sh
podman run --rm --network=none --entrypoint /opt/initos/bin/initos-oci \
  -v "$PWD:/work" "$SIGNER_IMAGE" export /work/release /work/release-oci
```

## Publish the exported release

Install `regctl` on the signer, or use an OCI client that can copy an entire
index without changing its digests. Use your existing registry setup with
push access to both `REGISTRY` and `REGISTRY-firmware`. Set `REGISTRY` to the
release repository (for example, `registry.example/team/initos`) and `TAG`
to `latest` for CPU or `latest-gpu` for NVIDIA. Use the same tag names on
your registry and GHCR. For a canary or a pinned rollout, use a separate
version tag.

```sh
OCI_LAYOUT="${OCI_LAYOUT:-$PWD/release-oci}"
regctl image copy "ocidir://$OCI_LAYOUT:firmware" "$REGISTRY-firmware:$TAG"
regctl image copy "ocidir://$OCI_LAYOUT:release" "$REGISTRY:$TAG"
```

Push firmware first. Publication completes the signer’s job. The target
operator uses `REGISTRY:TAG` for an
[OCI upgrade](2-boot-upgrade.md#upgrade-a-running-host-from-oci).

### Publish with incremental firmware

Use this on a trusted publisher where the reviewed `initos-oci` and its
registry tools are already installed and authenticated. It reuses the
firmware baseline for the selected channel, adding a delta when needed.
The offline export above always produces a full baseline.

```sh
initos-oci publish release "$REGISTRY" "$TAG"
```

Use a `gpu-` prefix on NVIDIA version tags. The publisher reads and moves
`latest-gpu` for those tags and `latest` for CPU tags. Set
`INITOS_PUBLISH_LATEST=0` to leave the stable tag unchanged.
For a local packed release, use `target/packed` instead of `release`.

## Build and sign locally for development

From the checkout, load the Nix/Cargo dev environment if `nix` with flakes is
not already on `PATH` (`source ./env.sh`), and set `SECRETS` to your development
key directory. Use fresh `target/signed`, `target/packed`, and
`target/packed-oci` directories (never `target/release`, which is Cargo’s build
directory).

```sh
source ./env.sh
mkdir -p target/nix
nix build path:.#initos-signer -o target/nix/signer
nix build ./linux#kernel-host -o target/nix/kernel
```

For a new key directory, run `SECRETS="$SECRETS" target/nix/signer/bin/sign.sh sign_init`
once before signing.

```sh
SECRETS="$SECRETS" target/nix/signer/bin/sign.sh sign-boot \
  target/signed "$PWD/target/nix/kernel/opt/kernel-image" "$PWD/target/nix/signer"
SECRETS="$SECRETS" target/nix/signer/bin/initos-oci pack \
  target/signed "$PWD/target/nix/kernel/opt/kernel-image/composefs-objects" target/packed
```

For a direct transfer, stop here. Follow [Upgrade from a copied release](2-boot-upgrade.md#upgrade-from-a-copied-release)
or [Install from a copied release](2-boot-install.md#install-from-a-copied-release).
To publish instead, export the packed release:

```sh
target/nix/signer/bin/initos-oci export target/packed target/packed-oci
```

Set `OCI_LAYOUT="$PWD/target/packed-oci"` and follow
[Publish the exported release](#publish-the-exported-release).

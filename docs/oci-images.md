# OCI images

## Image names

Use the same names and tags on GHCR and your own registry. Only the prefix
changes: for example, `ghcr.io/OWNER` or `git.h.webinf.info/costin`.

| Artifact | CPU | NVIDIA |
| --- | --- | --- |
| Unsigned signer and installer tools | `initos-signer:latest` | Same image |
| Unsigned kernel and firmware | `initos-kernel-artifacts:latest` | `initos-kernel-artifacts:latest-gpu` |
| Signed boot release | `initos:latest` | `initos:latest-gpu` |
| Firmware objects for the signed release | `initos-firmware:latest` | `initos-firmware:latest-gpu` |

Give the updater the **signed boot release** tag. Its OCI index points to
the matching firmware by digest; no separate firmware pull is needed.
Use a versioned release tag to pin a rollout.

## Publish the unsigned images

Build the container archives on the builder. Use the same source revision
for both:

```sh
SOURCE=path:.
mkdir -p target/nix
nix build "$SOURCE#docker-signer-tools-image" -o target/nix/signer-image
nix build "$SOURCE/linux#docker-kernel-artifacts-image" -o target/nix/kernel-image
gzip -dc target/nix/signer-image | podman load
gzip -dc target/nix/kernel-image | podman load
```

Set `SIGNER_IMAGE` and `KERNEL_IMAGE` to the destination references, then
tag and push:

```sh
podman tag initos-signer-tools:latest "$SIGNER_IMAGE"
podman tag initos-kernel-artifacts:latest "$KERNEL_IMAGE"
podman push "$SIGNER_IMAGE"
podman push "$KERNEL_IMAGE"
```

For NVIDIA, build `docker-kernel-artifacts-gpu-image` and tag its loaded
`initos-kernel-artifacts:latest-gpu` image. Give the signer both references
to [pull and sign](1-sign.md#pull-the-unsigned-images).

GitHub’s **InitOS Signer Build**, **Host Kernel Build**, and **GPU Kernel
Build** publish the unsigned images. Use the rolling or commit tags.
**InitOS Boot E2E** tests the published CPU and signer images without
rebuilding them.

## Export the release for OCI

Export a [packed signed release](1-sign.md) to an offline OCI layout with
a full firmware baseline:

```sh
target/nix/signer/bin/initos-oci export target/packed target/packed-oci
```

For the container workflow, run from the directory containing `release/`:

```sh
podman run --rm --network=none --entrypoint /opt/initos/bin/initos-oci \
  -v "$PWD:/work" "$SIGNER_IMAGE" export /work/release /work/release-oci
```

## Publish the exported release

Set `OCI_LAYOUT` to the absolute layout path, `REGISTRY` to the release
repository (e.g. `registry.example/team/initos`), and `TAG` to a release
tag. Publish firmware first:

```sh
regctl image copy "ocidir://$OCI_LAYOUT:firmware" "$REGISTRY-firmware:$TAG"
regctl image copy "ocidir://$OCI_LAYOUT:release" "$REGISTRY:$TAG"
```

Give the operator `REGISTRY:TAG` for [first install](2-boot-install.md#prepare-slot-101-from-oci)
or [upgrade](2-boot-upgrade-oci.md).

### Publish with incremental firmware

On the trusted publisher, use `initos-oci publish` instead of exporting
first. It reuses the firmware baseline and adds a delta when needed:

```sh
initos-oci publish target/packed "$REGISTRY" "$TAG"
```

Use `release` instead of `target/packed` for the container-built output.
Prefix NVIDIA version tags with `gpu-`. The publisher updates `latest`
or `latest-gpu`; set `INITOS_PUBLISH_LATEST=0` to leave it unchanged.
See [Upgrade from OCI](2-boot-upgrade-oci.md) for the host command using
`latest` or a versioned tag.
After publishing, remove unused signing and OCI staging copies.

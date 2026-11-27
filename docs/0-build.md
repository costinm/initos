# Build and publish unsigned InitOS images

Skip this step and go directly to [signing](1-sign.md#pull-the-unsigned-images)
if you’re using the prebuilt GitHub images.

## Build from GitHub without a checkout

On an x86-64 Linux builder with Nix:

```sh
SOURCE=github:costinm/initos
mkdir -p target/nix
nix build "$SOURCE#docker-signer-tools-image" -o target/nix/signer-image
nix build "$SOURCE#docker-kernel-artifacts-image" -o target/nix/kernel-image
```

To pin both builds to the same commit, set `SOURCE` to
`github:costinm/initos/COMMIT_SHA`. For NVIDIA, build
`#docker-kernel-artifacts-gpu-image` for the kernel image.


## Publish the unsigned images

On the builder, use Podman with your registry access already configured. Set `SIGNER_IMAGE`
and `KERNEL_IMAGE` to your destination references, for example
`registry.example/team/initos-signer:BUILD_TAG` and
`registry.example/team/initos-kernel-artifacts:BUILD_TAG`. Load the archives:

```sh
gzip -dc target/nix/signer-image | podman load
gzip -dc target/nix/kernel-image | podman load
```

Tag and push the images. For NVIDIA, the loaded kernel tag is `latest-gpu`.

```sh
podman tag initos-signer-tools:latest "$SIGNER_IMAGE"
podman tag initos-kernel-artifacts:latest "$KERNEL_IMAGE"
podman push "$SIGNER_IMAGE"
podman push "$KERNEL_IMAGE"
```

Give the signer those two image references.

## Build from local sources

If you checked out the sources or want to include local changes, run the
same commands from the repository root with `SOURCE=path:.` in the first
line. If building and signing on the same machine, see
[Build and sign locally](1-sign.md#build-and-sign-locally-for-development).
`target/nix/signer-image` is a container archive; `target/nix/signer` is
the unpacked Nix signer output used for local signing.

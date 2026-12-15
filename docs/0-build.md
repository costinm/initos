# Build unsigned InitOS inputs

## Choose where to build and sign

| Build | Sign |
| --- | --- |
| [Your builder](#build-the-unsigned-inputs) | [In place or on a separate signer](1-sign.md#build-and-sign-locally-for-development) |
| GitHub Actions | [Pull the unsigned images and sign on your own signer](1-sign.md#pull-the-unsigned-images) |
| GitHub Actions | [Sign in your fork’s workflow](1-sign.md#sign-in-github-actions) |

With your own signer, the private key stays on your infrastructure. With
workflow signing, you trust GitHub Actions with the key too. If you already
have a signed release your host trusts, go straight to [install](2-boot-install.md)
or [upgrade](2-boot-upgrade.md).

## Build the unsigned inputs

To refresh the mesh and ComposeFS tools, update the inputs and keep the new
`flake.lock` with the build:

```sh
nix flake update ssh-mesh nix-composefs dmesh
```

Build the signer tools and host kernel on an x86-64 Linux builder:

```sh
mkdir -p target/nix
nix build path:.#initos-signer -o target/nix/signer
nix build path:./linux#kernel-host -o target/nix/kernel
```

Without a checkout, use `github:costinm/initos#initos-signer` and
`github:costinm/initos?dir=linux#kernel-host`. Pin both to the same commit
for a repeatable build. For NVIDIA, use `kernel-host-nvidia`.

You can [sign in place](1-sign.md#build-and-sign-locally-for-development),
push or pull the Nix outputs to your signer with `nix copy`, or
[publish the unsigned images to an OCI registry](oci-images.md#publish-the-unsigned-images).

If unsigned images are already available, skip the build and
[pull them on the signer](1-sign.md#pull-the-unsigned-images).

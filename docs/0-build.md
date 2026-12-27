# Build unsigned InitOS inputs

InitOS uses **Nix to build** and **CFS to distribute**. A builder can keep a
single CFS store for its unsigned Nix closures (`signer.cfs`, `kernel.cfs`)
and signed outputs: builder outputs use the builder key, while targets only
trust UEFI `db` and pull `initos-boot` / `initos-boot-firmware` into their own
`/z/initos/boot-cfs`.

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

Build the signer tools and host kernel on an x86-64 Linux builder:

```sh
mkdir -p target/nix
nix build path:.#initos-signer -o target/nix/signer
nix build path:./linux#kernel-host -o target/nix/kernel
```

Without a checkout, use `github:costinm/initos#initos-signer` and
`github:costinm/initos?dir=linux#kernel-host`. Pin both to the same commit
for a repeatable build. For NVIDIA, use `kernel-host-nvidia`.

### Import into the builder CFS

To sign on a separate host or container, pack the full self-contained Nix
closures into the builder’s single CFS:

```sh
nix-cfs build target/nix/signer
nix-cfs build target/nix/kernel
```

This creates `signer.cfs` and `kernel.cfs` (pass `--image <name>` to override
the ref name). By default, `nix-cfs build` uses `Auto` mode: on `btrfs`/`xfs`
`/nix` volumes (or as root), it uses CoW reflinks or hardlinks with zero
duplicate blocks while keeping local `cfs mount` and `cfs checkout` working.
Pass `--no-copy` only on non-root `ext4` serve-only builders.

When signing on the same machine, you can skip importing the unsigned inputs
into CFS and [sign in place](1-sign.md#build-and-sign-locally-for-development)
directly from `target/nix/signer` and `target/nix/kernel`. Pushing or pulling
the Nix outputs with `nix copy`, or
[publishing the unsigned images to an OCI registry](oci-images.md#publish-the-unsigned-images),
are optional alternatives.

If unsigned images are already available, skip the build and
[pull them on the signer](1-sign.md#pull-the-unsigned-images).

## Updating dependencies (maintainers / newer kernel)

Regular users can build directly against the checked-in `flake.lock` files.
When picking up dependency fixes or a newer kernel, update both lockfiles:

```sh
nix flake update
(cd linux && nix flake update)
```

Test and commit the updated `flake.lock` files together with the build.

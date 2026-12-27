# syntax=docker/dockerfile:1.10

# InitOS sidecar containers - Debian toolchain, no Nix anywhere.
#
#   podman build --target sidecar -t sidecar .          # kernel-build tools + sidecar/bin
#   podman build --target efi -t initos-efi .           # efi.efi in a scratch image
#   podman build --target rust-builder .                # cargo outputs under /ws/initos/target
#   podman build --target disks-initos \
#        --build-arg KERNEL_BZIMAGE=/ws/initos/kernel/bzImage .
#        # DEV ONLY: build_boot needs a kernel bzImage; the kernel lives in
#        # the nix linux flake (or the initos-kernel-artifacts OCI image).
#        # Drop a built bzImage at the path above (COPY it in or extend this
#        # stage) before using this target.
#        # The boot VFAT below is signed with the CHECKED-IN TEST KEYS -
#        # never trust the result; production signing is the OCI signer's
#        # job (docs/1-sign.md) with mounted keys.
#
# For the supported no-Nix artifacts flow use the published image:
# ghcr.io/costinm/initos-signer:latest (docs/0-build.md). GPU/NVIDIA hosts are
# a Nix-only flow (gpu-kernel.yml / KERNEL_HOST_ATTR) - no :gpu image.

ARG BASE=debian:trixie-slim
ARG NAME=deb-host
# By default use the function installing packages for kernel build
ARG SCRIPT=kernel_build_tools

#################
FROM ${BASE} AS sidecar

ARG SCRIPT
COPY ./examples/bin/setup-deb /opt/initos/bin/setup-deb

RUN --mount=type=cache,target=/var/lib/apt/lists,id=aptlist \
  --mount=target=/var/cache/apt/archives,id=varcache,type=cache \
  \
  rm -f /etc/apt/apt.conf.d/docker-clean; \
  echo 'Binary::apt::APT::Keep-Downloaded-Packages "true";' > /etc/apt/apt.conf.d/keep-cache; \
  /opt/initos/bin/setup-deb ${SCRIPT}

COPY ./sidecar/bin /opt/initos/bin
RUN mkdir -p /x /c /z

#################
### Building the rust apps with rust-builder - test for deps.
FROM rust:latest AS rust-builder

RUN apt-get update && apt-get install -y musl-tools
RUN rustup target add x86_64-unknown-linux-musl
RUN rustup target add x86_64-unknown-uefi
WORKDIR /ws/initos
COPY . .
RUN set -eu; \
    CARGO_PROFILE_RELEASE_DEBUG=0 \
    CARGO_PROFILE_RELEASE_STRIP=symbols \
    cargo build --release --target x86_64-unknown-linux-musl --bin initos --bin initos-initrd --bin initos-login; \
    for bin in /ws/initos/target/x86_64-unknown-linux-musl/release/initos /ws/initos/target/x86_64-unknown-linux-musl/release/initos-initrd /ws/initos/target/x86_64-unknown-linux-musl/release/initos-login; do \
        [ -x "$bin" ] || { echo "ERROR: missing executable $bin" >&2; exit 1; }; \
        readelf -h "$bin" >/dev/null; \
        if readelf -lW "$bin" | grep -F INTERP >/dev/null; then \
            echo "ERROR: $bin has PT_INTERP (dynamic loader)" >&2; exit 1; \
        fi; \
        if readelf -dW "$bin" | grep -F '(NEEDED)' >/dev/null; then \
            echo "ERROR: $bin has DT_NEEDED dependencies" >&2; exit 1; \
        fi; \
        if readelf -SW "$bin" | grep -E '[[:space:]]\.(symtab|debug_)' >/dev/null; then \
            echo "ERROR: $bin is not stripped" >&2; exit 1; \
        fi; \
    done
RUN cargo build --release --target x86_64-unknown-uefi --bin efi

### Package a docker image containing efi
FROM scratch AS efi
COPY --from=rust-builder /ws/initos/target/x86_64-unknown-uefi/release/efi.efi /

### Disks Builder - prepares the artifacts for initos and boot images
FROM sidecar AS disks-builder
ARG KERNEL_BZIMAGE=""
# scripts/build.sh resolves the kernel image from the environment: mount or
# COPY a bzImage (plus modules-*/config for sign.sh later) at this path.
ENV KERNEL_BZIMAGE=${KERNEL_BZIMAGE}
WORKDIR /ws/initos
COPY . .
COPY --from=rust-builder /ws/initos/target/x86_64-unknown-linux-musl/release/initos /ws/initos/target/x86_64-unknown-linux-musl/release/initos
COPY --from=rust-builder /ws/initos/target/x86_64-unknown-linux-musl/release/initos-initrd /ws/initos/target/x86_64-unknown-linux-musl/release/initos-initrd
COPY --from=rust-builder /ws/initos/target/x86_64-unknown-linux-musl/release/initos-login /ws/initos/target/x86_64-unknown-linux-musl/release/initos-login
COPY --from=rust-builder /ws/initos/target/x86_64-unknown-uefi/release/efi.efi /ws/initos/target/x86_64-unknown-uefi/release/efi.efi
RUN ./scripts/build.sh build_initos
RUN ./scripts/build.sh build_boot
# Signed boot VFAT with the checked-in TEST keys so the output stage has
# content. Test keys only - production signing uses the OCI signer image.
RUN SECRETS=/ws/initos/prebuilt/testdata/uefi-keys \
    /ws/initos/sidecar/bin/sign.sh build_boot_initos_signed \
      /ws/initos/target/artifacts/boot /ws/initos/target/disks \
      /ws/initos/prebuilt/testdata/uefi-keys

### Package a docker image containing the signed boot VFAT (test keys)
FROM scratch AS disks-initos
COPY --from=disks-builder /ws/initos/target/disks/img/boot-initos-signed.vfat /

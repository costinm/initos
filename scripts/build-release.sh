#!/usr/bin/env bash
# Builds, signs and archives releases for trusted operators and release CI.
# Produces a signed slot tarball and optionally the offline OCI release layout.

set -euo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
output_dir="${1:-${repo_root}/target/packed}"
revision="${REVISION:-$(git -C "${repo_root}" rev-parse HEAD)}"
secrets_dir="${SECRETS:-}"

if [ -z "${secrets_dir}" ] || [ ! -d "${secrets_dir}" ]; then
    echo "ERROR: SECRETS must name the signing-key directory" >&2
    exit 1
fi
if [ -e "${output_dir}" ] && [ -n "$(find "${output_dir}" -mindepth 1 -maxdepth 1 -print -quit)" ]; then
    echo "ERROR: release output is not empty: ${output_dir}" >&2
    exit 1
fi

install -d -m 0700 "${output_dir}"
output_dir=$(cd "${output_dir}" && pwd)
work_dir=$(mktemp -d "${repo_root}/target/.release-build.XXXXXX")
trap 'find "${work_dir}" -type d ! -perm -u+w -exec chmod u+w {} +; rm -rf -- "${work_dir}"' EXIT
install -d -m 0700 "${work_dir}/tmp"
export TMPDIR="${work_dir}/tmp"

signer=$(nix build "${repo_root}#initos-signer" --no-link --print-out-paths)
# Kernel payload attribute. The regular signed releases use the standard
# kernel-host (no NVIDIA); GPU hosts use kernel-host-nvidia, built and
# signed by the separate weekly GPU Kernel Build workflow (gpu-kernel.yml)
# or locally with KERNEL_HOST_ATTR - never in the normal GitHub flows.
kernel_host_attr="${KERNEL_HOST_ATTR:-kernel-host}"
kernel=$(nix build "${repo_root}/linux#${kernel_host_attr}" --no-link --print-out-paths)

SECRETS="${secrets_dir}" SIGNING_KEYS_REQUIRED=1 \
    "${signer}/bin/sign.sh" sign-boot "${work_dir}/signed" \
    "${kernel}/opt/kernel-image" "${signer}"
printf '%s\n' "${revision}" > "${work_dir}/signed/img/revision"
SECRETS="${secrets_dir}" "${signer}/bin/initos-oci" pack "${work_dir}/signed" \
    "${kernel}/opt/kernel-image/composefs-objects" "${work_dir}/packed"
tar -C "${work_dir}/packed/img" \
    --exclude='firmware*.erofs*' \
    -czf "${output_dir}/initos-signed-slot.tar.gz" .
(cd "${output_dir}" && sha256sum initos-signed-slot.tar.gz > SHA256SUMS)

if [ "${EXPORT_OCI:-0}" = 1 ]; then
    "${signer}/bin/initos-oci" export "${work_dir}/packed" "${output_dir}/release-oci"
fi

printf 'signer=%s\nkernel=%s\nrelease=%s\n' \
    "${signer}" "${kernel}" "${output_dir}"

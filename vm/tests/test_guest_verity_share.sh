#!/usr/bin/env bash
# Requires a work directory on a filesystem supporting fs-verity, and the
# C composefs tools and fsverity on PATH. No privileged host mounts needed.
set -euo pipefail
if (( $# == 0 )); then set -- cloud-hypervisor crosvm qemu9p; fi
repo=$(cd "$(dirname "$0")/../.." && pwd)
mkdir -p "${VERITY_TEST_DIR:-$repo/target/vm}"
work=$(mktemp -d "${VERITY_TEST_DIR:-$repo/target/vm}/guest-verity.XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/source" "$work/cas/images/refs" "$work/cas/objects"
head -c 65536 /dev/urandom > "$work/source/payload"
mkcomposefs --digest-store="$work/cas/objects" "$work/source" "$work/cas/images/refs/test.composefs"
mapfile -d '' objects < <(find "$work/cas/objects" -type f -print0)
[[ ${#objects[@]} -eq 1 ]]
object=${objects[0]}
fsverity measure "$object" >/dev/null 2>&1 || fsverity enable "$object"
read -r digest _ < <(fsverity measure "$object")
name=${object#"$work/cas/objects/"}
[[ ${digest#sha256:} == "${name//\//}" ]]
export CFS_DIR="$work/cas" CFS_REF=test.composefs CFS_PROBE=payload CFS_MEASURE="$name"
export W="$work/boot"
sha=$(sha256sum < "$work/source/payload")
for hv in "$@"; do
    EXPECT_SHA256="${sha%% *}" "$repo/vm/tests/vmrun_composefs.sh" "$hv"
    grep -Ei 'CAS measure failed:.*(not supported|Inappropriate ioctl|Function not implemented|Not a tty)' "$W/boot.log"
    CFS_REQUIRE_VERITY=1 "$repo/vm/tests/vmrun_composefs.sh" "$hv"
done
# Replace only the disposable fixture's directory entry. An unchanged digest
# path with different bytes must not be mistaken for verification.
mv "$object" "$work/sealed-original"
head -c 65536 /dev/urandom > "$object"
changed=$(sha256sum < "$object")
[[ $changed != "$sha" ]]
for hv in "$@"; do
    EXPECT_SHA256="${changed%% *}" "$repo/vm/tests/vmrun_composefs.sh" "$hv"
done

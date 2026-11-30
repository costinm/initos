#!/usr/bin/env bash
# Real OCI/composefs/fsverity/regctl/crane/umoci flow (no /z writes or host keys).
set -euo pipefail
if [[ "${1:-}" == --list ]]; then
    echo "oci_flow: default"
    exit 0
fi
root=$(cd "$(dirname "$0")/../.." && pwd)
if [[ -n "${INITOS_OCI_PACKAGE:-}" ]]; then
    # Relocate only the shipped runtime, with neither source nor /nix mounted.
    package=$(realpath "$INITOS_OCI_PACKAGE")
    [[ -f "$package/bin/initos-oci" && ! -L "$package/bin/initos-oci" ]]
    cmp "$root/sidecar/bin/initos-oci" "$package/bin/initos-oci"
    for tool in env sh tar gzip find sed grep awk comm install; do
        [[ "$(readlink "$package/bin/$tool")" = busybox ]]
    done
    for tool in bash busybox jq crane regctl umoci fsverity composefs-info; do
        headers=$(readelf -lW -dW "$package/bin/$tool")
        ! grep -Eq 'INTERP|[(]NEEDED[)]' <<< "$headers"
    done
    mkdir -p "$root/target/tmp"
    isolated=$(mktemp -d "$root/target/tmp/portable-oci.XXXXXX")
    trap 'chmod -R u+w "$isolated" 2>/dev/null || true; rm -rf "$isolated"' EXIT
    mkdir -p "$isolated/opt/initos"
    cp -a "$package/bin" "$isolated/opt/initos/"
    mkdir -p "$isolated/fixture/source" "$isolated/fixture/objects"
    printf fixture > "$isolated/fixture/source/file"
    "${INITOS_TEST_MKCOMPOSEFS:-mkcomposefs}" \
        --digest-store="$isolated/fixture/objects" "$isolated/fixture/source" "$isolated/fixture/image"
    bwrap --unshare-all --die-with-parent --new-session \
        --bind "$isolated" / --proc /proc --dev /dev --dir /tmp \
        --dir /usr --symlink /opt/initos/bin /usr/bin \
        --symlink /opt/initos/bin /bin --chdir /tmp \
        --clearenv --setenv PATH /nonexistent --setenv HOME /tmp \
        /opt/initos/bin/bash <<'SH'
set -euo pipefail
bin=/opt/initos/bin
"$bin/bash" "$bin/initos-oci" --help
if "$bin/bash" "$bin/initos-oci" publish /missing 2>guard; then exit 1; fi
export PATH="$bin"
grep -q 'publish requires REGISTRY/PREFIX or INITOS_OCI' guard
if "$bin/bash" "$bin/initos-oci" publish /missing registry.example/team/initos 2>guard; then exit 1; fi
grep -q 'expected unpacked signed release' guard
mkdir -p objects/00
printf fixture > "objects/00/$(printf '%062d' 0)"
initos-oci baseline objects /tmp/layout base /tmp/inventory
initos-oci ratio /tmp/layout base | grep -qx delta_bytes=0
fsverity digest "objects/00/$(printf '%062d' 0)"
mkdir -p release/img/composefs
cp -a /fixture/objects release/img/composefs/
for image in slot.composefs firmware-light.composefs; do
    cp /fixture/image "release/img/$image"
    printf signature > "release/img/$image.test.db.sig"
done
initos-oci serve 127.0.0.1:5058 >registry.log 2>&1 &
pid=$!
trap 'kill "$pid"' EXIT
regctl registry set 127.0.0.1:5058 --tls disabled
for ((attempt=0; attempt<100; attempt++)); do
    if crane catalog --insecure 127.0.0.1:5058 >/dev/null 2>&1; then break; fi
    sleep .05
done
INITOS_OCI=http://127.0.0.1:5058/fixture initos-oci publish release
regctl manifest get 127.0.0.1:5058/fixture:latest --format raw-body |
    jq -e '.manifests | length == 3'
tar -czf fixture.tar.gz objects
tar -tzf fixture.tar.gz >/dev/null
echo 'relocated OCI runtime without /nix: PASS'
SH
    exit
fi
mkdir -p "$root/target/tmp"
work=$(mktemp -d "$root/target/tmp/firmware-oci.XXXXXX")
registry_pid=""
trap '[[ -z "$registry_pid" ]] || kill "$registry_pid" 2>/dev/null || true; chmod -R u+w "$work" 2>/dev/null || true; rm -rf "$work"' EXIT
if [[ -d "$root/target/nix/signer/bin" ]]; then
    PATH="$PATH:$root/target/nix/signer/bin"
fi
for tool in regctl umoci jq crane python3 composefs-info mkcomposefs fsverity openssl; do command -v "$tool" >/dev/null; done
script="$root/sidecar/bin/initos-oci"
source <(sed '/^case "${1:-}" in/,$d' "$script")
export REGCTL_CONFIG="$work/regctl.json"
export DOCKER_CONFIG="$work/docker"
mkdir -p "$DOCKER_CONFIG" "$work/objects"
add_object() {
    python3 - "$work/objects" "$1" "$2" <<'PY'
import hashlib, pathlib, random, sys
data = random.Random(int(sys.argv[2])).randbytes(int(sys.argv[3]))
digest = hashlib.sha256(data).hexdigest()
path = pathlib.Path(sys.argv[1]) / digest[:2] / digest[2:]
path.parent.mkdir(exist_ok=True)
path.write_bytes(data)
PY
}
manifest() { regctl manifest get "$1" --format raw-body; }
add_object 1 262144
bash "$script" baseline "$work/objects" "$work/layout" base "$work/base.objects"
bash "$script" ratio "$work/layout" base | grep -qx 'delta_bytes=0'
add_object 2 32768
bash "$script" delta "$work/objects" "$work/base.objects" "$work/layout" base d1 "$work/d1.objects"
bash "$script" ratio "$work/layout" d1 20
add_object 3 32768
bash "$script" delta "$work/objects" "$work/d1.objects" "$work/layout" d1 d2 "$work/d2.objects"
if bash "$script" ratio "$work/layout" d2 20 > "$work/ratio"; then
    echo "FAIL: cumulative delta should require rebase" >&2; exit 1
else
    [[ "$?" = 10 ]]
fi
expected=$(manifest "ocidir://$work/layout:d2" | jq '[.layers[1:][].size] | add')
grep -qx "delta_bytes=$expected" "$work/ratio"
[[ "$(wc -l < "$work/d2.objects")" = 3 ]]
if bash "$script" ratio "$work/layout" d2 invalid; then
    echo "FAIL: invalid ratio accepted" >&2; exit 1
fi

cp -a "$work/layout" "$work/layout with spaces:colon"
for source in "ocidir://$work/layout:d2" "oci:$work/layout with spaces:colon:d2"; do
    destination=$(mktemp -d "$work/import.XXXXXX")
    import_transport "$source" "$destination"
    umoci unpack --rootless --image "$destination:import" "$destination/bundle"
    diff -r "$work/objects" "$destination/bundle/rootfs/objects"
done

port=$(python3 - <<'PY'
import socket
with socket.socket() as s:
    s.bind(("127.0.0.1", 0))
    print(s.getsockname()[1])
PY
)
registry="127.0.0.1:$port"
crane registry serve --address "$registry" > "$work/registry.log" 2>&1 &
registry_pid=$!
regctl registry set "$registry" --tls disabled
python3 - "$port" <<'PY'
import socket, sys, time
for _ in range(100):
    try:
        with socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=.1):
            break
    except OSError:
        time.sleep(.05)
else:
    raise SystemExit("registry did not become ready")
PY
regctl image copy "ocidir://$work/layout:d2" "$registry/firmware:current"
for source in "$registry/firmware:current" "docker://$registry/firmware:current"; do
    destination=$(mktemp -d "$work/pull.XXXXXX")
    import_transport "$source" "$destination"
    diff <(manifest "ocidir://$work/layout:d2") <(manifest "ocidir://$destination:import")
    umoci unpack --rootless --image "$destination:import" "$destination/bundle"
    diff -r "$work/objects" "$destination/bundle/rootfs/objects"
done
mkdir -p "$work/release/img/composefs" "$work/fw" "$work/boot" "$work/keys"
cp -a "$work/objects" "$work/release/img/composefs/objects"
cp "$work/objects/"*/* "$work/fw/"
cp "$work/fw/"* "$work/boot/"
rm "$work/boot/"*
head -c 16384 /dev/urandom > "$work/boot/initos.erofs"
openssl req -new -x509 -newkey rsa:2048 -nodes -days 1 \
    -subj /CN=oci-fixture/ -keyout "$work/keys/db.key" -out "$work/keys/db.crt" 2>/dev/null
openssl x509 -in "$work/keys/db.crt" -pubkey -noout > "$work/keys/public.pem"
sign_fixture() (
    name=$1
    set -- true
    source "$root/sidecar/bin/sign.sh"
    SECRETS="$work/keys" SIGNING_KEYS_REQUIRED=1 image "$work/release/img" "$name"
)
mkcomposefs --digest-store="$work/release/img/composefs/objects" "$work/fw" "$work/release/img/firmware-light.composefs"
cp "$work/release/img/firmware-light.composefs" "$work/boot/"
mkcomposefs --digest-store="$work/release/img/composefs/objects" "$work/boot" "$work/release/img/slot.composefs"
for image in slot.composefs firmware-light.composefs; do
    sign_fixture "$image"
done
stale=$(head -n 1 "$work/base.objects")
OCI_INSECURE=1 bash "$script" publish "$work/release" "$registry/initos" \
    20261116T120000Z "$work/release.refs"
diff <(manifest "$registry/initos:latest") <(manifest "$registry/initos:20261116T120000Z")
[[ "$(manifest "$registry/initos:latest" | jq '.manifests | length')" = 3 ]]
for component in objects firmware; do
    ref=$(sed -n "s/^$component=//p" "$work/release.refs")
    import_transport "$ref" "$work/$component-import"
    umoci unpack --rootless --image "$work/$component-import:import" "$work/$component-import/bundle"
    [[ ! -e "$work/$component-import/bundle/rootfs/objects/$stale" ]]
    image=slot.composefs
    [[ "$component" != firmware ]] || image=firmware-light.composefs
    composefs-info --basedir="$work/$component-import/bundle/rootfs/objects" objects "$work/release/img/$image" | sort > "$work/$component.expected"
    find "$work/$component-import/bundle/rootfs/objects" -type f | sed "s#^$work/$component-import/bundle/rootfs/objects/##" | sort > "$work/$component.actual"
    diff "$work/$component.expected" "$work/$component.actual"
done
[[ -f "$work/release/img/composefs/objects/$stale" ]]
umoci init --layout "$work/legacy"
umoci new --image "$work/legacy:base"
regctl image copy "ocidir://$work/legacy:base" "$registry/legacy-firmware:latest"
OCI_INSECURE=1 bash "$script" publish "$work/release" "$registry/legacy" \
    fixture-rebase "$work/legacy.refs" 2> "$work/legacy.log"
grep -q 'firmware inventory missing or empty.*building a new baseline' "$work/legacy.log"
legacy_ref=$(sed -n 's/^firmware=//p' "$work/legacy.refs")
diff <(manifest "$legacy_ref") <(manifest "$registry/legacy-firmware:latest")
manifest "$legacy_ref" | jq -e '(.layers | length)==1'
import_transport "$legacy_ref" "$work/legacy-import"
umoci unpack --rootless --image "$work/legacy-import:import" "$work/legacy-import/bundle"
diff -r "$work/firmware-import/bundle/rootfs/objects" "$work/legacy-import/bundle/rootfs/objects"
(
    mkdir -p "$work/signed/img"
    cp "$work/boot/initos.erofs" "$work/signed/img/"
    cp "$work/release/img/firmware-light.composefs"* "$work/signed/img/"
    printf 'fixture revision\tv1\n' > "$work/signed/img/revision"
    head -c 131072 /dev/urandom > "$work/signed/img/boot-initos-signed.vfat"
    for name in initos.erofs boot-initos-signed.vfat; do
        SECRETS="$work/keys" SIGNING_KEYS_REQUIRED=1 \
            "$root/sidecar/bin/sign.sh" image "$work/signed/img" "$name"
    done
    SECRETS="$work/keys" bash "$script" pack "$work/signed" \
        "$work/release/img/composefs/objects" "$work/packed"
    while IFS=$'\t' read -r object name; do
        [[ "$work/packed/img/$name" -ef "$work/packed/img/composefs/objects/$object" ]]
        [[ ! "$work/packed/img/$name" -ef "$work/signed/img/$name" ]]
    done < "$work/packed/img/slot.links"
    [[ ! -e "$work/packed/img/composefs/objects/$stale" ]]
    composefs-info --basedir="$work/packed/img/composefs/objects" objects "$work/packed/img/slot.composefs" > "$work/packed.closure"
    digest=$(fsverity digest "$work/packed/img/slot.composefs")
    printf '%s' "${digest%% *}" | sed 's/^sha256://' | xxd -r -p > "$work/packed.digest"
    openssl dgst -sha256 -verify "$work/keys/public.pem" \
        -signature "$work/packed/img/slot.composefs."*.db.sig "$work/packed.digest"
    if SECRETS="$work/keys" bash "$script" pack "$work/signed" \
        "$work/release/img/composefs/objects" "$work/packed"; then
        echo 'FAIL: replaced published release'; exit 1
    fi
    mkdir "$work/missing-objects"
    if SECRETS="$work/keys" bash "$script" pack "$work/signed" \
        "$work/missing-objects" "$work/partial"; then
        echo 'FAIL: accepted missing firmware closure'; exit 1
    fi
    [[ ! -e "$work/partial" ]]
    ! compgen -G "$work/partial.pack.????????" >/dev/null
)
bash "$script" export "$work/packed" "$work/exported"
if bash "$script" export "$work/packed" "$work/exported"; then
    echo 'FAIL: replaced existing OCI layout'; exit 1
fi
regctl image copy "ocidir://$work/exported:firmware" "$registry/exported-firmware:fixture"
regctl image copy "ocidir://$work/exported:release" "$registry/exported:fixture"
diff <(manifest "ocidir://$work/exported:release") <(manifest "$registry/exported:fixture")
for role in images objects firmware; do
    digest=$(manifest "$registry/exported:fixture" |
        jq -er --arg role "$role" '.manifests[] | select(.annotations["info.webinf.initos.role"] == $role) | .digest')
    [[ "$(regctl image digest "ocidir://$work/exported:$role")" = "$digest" ]]
    manifest "$registry/exported@$digest" >/dev/null
    if [[ "$role" = firmware ]]; then
        [[ "$(regctl image digest "$registry/exported-firmware:fixture")" = "$digest" ]]
    fi
done
(
    set --
    export UPDATE_DIR="$work/prepared"
    export OCI_INSECURE=1
    . "$root/sidecar/bin/setup-initos-host"
    fixture_verify() {
        local digest image=$2
        [[ $1 = verify ]] || return 1
        digest=$(fsverity digest "$image") || return 1
        printf '%s' "${digest%% *}" | sed 's/^sha256://' | xxd -r -p > "$work/prepare.digest"
        openssl dgst -sha256 -verify "$work/keys/public.pem" \
            -signature "$image".*.db.sig "$work/prepare.digest"
    }
    _initos_bin() { echo fixture_verify; }
    cas_verity() {
        local object digest
        for object in "$1"/*/*; do
            [[ -f "$object" ]] || continue
            digest=$(fsverity digest "$object") || return 1
            [[ "${digest%% *}" = "sha256:$(printf '%s' "${object#"$1"/}" | tr -d /)" ]] || return 1
        done
    }
    ref="$registry/exported:fixture"
    if prepare_oci "$ref"; then echo 'FAIL: guessed a next slot'; exit 1; fi
    prepare_oci "$ref" --first-install
    if prepare_oci "$ref" --first-install; then echo 'FAIL: installed over first slot'; exit 1; fi
    ln -s 102 "$UPDATE_DIR/next"
    prepare_oci "$ref" > "$work/prepare-again.log" 2>&1
    ! grep -q 'blob-fetch.*ref=.*-firmware@' "$work/prepare-again.log"
    receipt="$UPDATE_DIR/boot-cfs/.firmware-layers"
    [[ -s "$receipt" ]]
    object=$(composefs-info --basedir="$UPDATE_DIR/boot-cfs/objects" \
        objects "$work/packed/img/firmware-light.composefs" | sed -n '1p')
    rm "$UPDATE_DIR/boot-cfs/objects/$object"
    prepare_oci "$ref" > "$work/prepare-repair.log" 2>&1
    grep -q 'already applied' "$work/prepare-repair.log"
    [[ -f "$UPDATE_DIR/boot-cfs/objects/$object" ]]
    for slot in 101 102; do
        cmp "$work/packed/img/revision" "$UPDATE_DIR/$slot/revision"
        cmp "$work/packed/img/boot-initos-signed.vfat" "$UPDATE_DIR/$slot/boot-initos-signed.vfat"
    done
    [[ "$(readlink "$UPDATE_DIR/next")" = 102 ]]
)
source "$root/tests/lib/busybox.sh"
busybox_bin=$(initos_busybox)
export SCRIPT="$root/sidecar/bin/setup-initos-host" UPDATE_DIR="$work/import-update"
export FIXTURE_IMG="$work/release/img" FIXTURE_PUBLIC="$work/keys/public.pem" EXPECTED_REFS="$work/release.refs" OCI_INSECURE=1
mkdir "$UPDATE_DIR"
"$busybox_bin" sh <<'SH'
set --
. "$SCRIPT"
verify_fixture() {
  digest=$(fsverity digest "$1"); digest=${digest%% *}; digest=${digest#sha256:}
  printf '%s' "$digest" | xxd -r -p > "$UPDATE_DIR/digest"
  sig=$(find "$FIXTURE_IMG" -name "$(basename "$1").*.db.sig" | head -1)
  openssl dgst -sha256 -verify "$FIXTURE_PUBLIC" -signature "$sig" "$UPDATE_DIR/digest"
}
verify_fixture "$FIXTURE_IMG/slot.composefs" || exit 1
verify_fixture "$FIXTURE_IMG/firmware-light.composefs" || exit 1
cas_verity() {
  for object in "$1"/*/*; do
    relative=${object#"$1"/}
    actual=$(fsverity digest "$object"); actual=${actual%% *}; actual=${actual#sha256:}
    [ "$actual" = "$(printf '%s' "$relative" | tr -d /)" ] || return 1
  done
}
objects=$(sed -n 's/^objects=//p' "$EXPECTED_REFS")
firmware=$(sed -n 's/^firmware=//p' "$EXPECTED_REFS")
oci_pull "$objects" "$UPDATE_DIR/objects" || exit 1
cas_missing "$UPDATE_DIR/objects" "$FIXTURE_IMG/slot.composefs" || exit 1
cas_missing "$UPDATE_DIR/objects" "$FIXTURE_IMG/firmware-light.composefs" && exit 1
oci_pull "$firmware" "$UPDATE_DIR/objects" || exit 1
cas_missing "$UPDATE_DIR/objects" "$FIXTURE_IMG/slot.composefs" || exit 1
cas_missing "$UPDATE_DIR/objects" "$FIXTURE_IMG/firmware-light.composefs" || exit 1
oci_pull "$firmware" "$UPDATE_DIR/objects" || exit 1
[ "$(wc -l < "$UPDATE_DIR/.oci-layers")" -eq 2 ] || exit 1
exit 0
SH
INITOS_OCI="http://$registry/wrapper" bash "$script" publish "$work/release"
wrapper_tag=$(regctl tag ls "$registry/wrapper" | grep -E '^[0-9]{8}T[0-9]{6}Z$')
diff <(manifest "$registry/wrapper:latest") <(manifest "$registry/wrapper:$wrapper_tag")
manifest "$registry/wrapper-firmware:latest" > "$work/firmware-before"
head -c 4096 /dev/urandom > "$work/fw/added"
mkcomposefs --digest-store="$work/release/img/composefs/objects" "$work/fw" "$work/release/img/firmware-light.composefs"
cp "$work/release/img/firmware-light.composefs" "$work/boot/"
mkcomposefs --digest-store="$work/release/img/composefs/objects" "$work/boot" "$work/release/img/slot.composefs"
sign_fixture firmware-light.composefs
sign_fixture slot.composefs
INITOS_OCI="http://$registry/wrapper" bash "$script" publish "$work/release" "$registry/wrapper" fixture-delta "$work/fixture-delta.refs"
manifest "$registry/wrapper-firmware:latest" | jq -e '(.layers | length)==2'
diff <(jq '.layers[0]' "$work/firmware-before") <(manifest "$registry/wrapper-firmware:latest" | jq '.layers[0]')
cpu_before=$(regctl image digest "$registry/wrapper:latest")
cpu_firmware_before=$(regctl image digest "$registry/wrapper-firmware:latest")
INITOS_OCI="http://$registry/wrapper" bash "$script" publish "$work/release" "$registry/wrapper" gpu-fixture
diff <(manifest "$registry/wrapper:gpu-fixture") <(manifest "$registry/wrapper:latest-gpu")
manifest "$registry/wrapper-firmware:latest-gpu" | jq -e '(.layers | length)==1'
[[ "$(regctl image digest "$registry/wrapper:latest")" = "$cpu_before" ]]
[[ "$(regctl image digest "$registry/wrapper-firmware:latest")" = "$cpu_firmware_before" ]]
boot_ref=$(sed -n 's/^objects=//p' "$work/fixture-delta.refs")
manifest "$boot_ref" | jq -e '(.layers | length)==1'
INITOS_PUBLISH_LATEST=0 INITOS_OCI="http://$registry/date-only" bash "$script" publish "$work/release"
if regctl manifest head "$registry/date-only:latest" >/dev/null 2>&1; then
    echo "FAIL: date-only push moved latest" >&2; exit 1
fi
export SCRIPT="$root/sidecar/bin/setup-initos-host" UPDATE_DIR="$work/update"
export RELEASE_REF="$registry/initos" EXPECTED_REFS="$work/release.refs" OCI_INSECURE=1
mkdir -p "$UPDATE_DIR"
ln -s 102 "$UPDATE_DIR/next"
"$busybox_bin" sh <<'SH'
set --
. "$SCRIPT"
boot_preflight() { [ "${1:-102}" != 101 ]; }
pull_slot() {
  [ "$1" = "$(sed -n 's/^images=//p' "$EXPECTED_REFS")" ] &&
  [ "$2" = "$(sed -n 's/^objects=//p' "$EXPECTED_REFS")" ] &&
  [ "$4" = "$(sed -n 's/^firmware=//p' "$EXPECTED_REFS")" ]
}
upgrade "$RELEASE_REF" || exit 1
upgrade "$RELEASE_REF:20261116T120000Z" 102 || exit 1
upgrade "$RELEASE_REF:missing" && exit 1
upgrade "$RELEASE_REF" 101 && exit 1
exit 0
SH
"$busybox_bin" sh <<'SH'
set --
. "$SCRIPT"
stat() { case "$*" in '-c %u '*) echo 0 ;; *) command stat "$@" ;; esac; }
boot_preflight() { :; }
pull_slot() {
  [ "$1" = "$(sed -n 's/^images=//p' "$EXPECTED_REFS")" ] &&
  [ "$2" = "$(sed -n 's/^objects=//p' "$EXPECTED_REFS")" ] &&
  [ "$4" = "$(sed -n 's/^firmware=//p' "$EXPECTED_REFS")" ] || return 1
  echo installed >> "$UPDATE_DIR/scheduled-calls"
}
config="$UPDATE_DIR/schedule.conf"
printf 'enabled=yes\nref=%s:latest\npolicy=install-only\n' "$RELEASE_REF" > "$config"
chmod 600 "$config"
scheduled_upgrade "$config" || exit 1
scheduled_upgrade "$config" || exit 1
[ "$(wc -l < "$UPDATE_DIR/scheduled-calls")" -eq 1 ] || exit 1
exit 0
SH
regctl image copy "$registry/firmware:current" "$registry/initos:images-20261116T120000Z"
OCI_INSECURE=1 "$busybox_bin" sh <<'SH'
set --
. "$SCRIPT"
boot_preflight() { :; }
pull_slot() {
  [ "$1" = "$(sed -n 's/^images=//p' "$EXPECTED_REFS")" ] &&
  [ "$2" = "$(sed -n 's/^objects=//p' "$EXPECTED_REFS")" ] &&
  [ "$4" = "$(sed -n 's/^firmware=//p' "$EXPECTED_REFS")" ]
}
upgrade "$RELEASE_REF" || exit 1
exit 0
SH
manifest "$registry/initos:latest" > "$work/latest-before"
printf another-release >> "$work/boot/initos.erofs"
mkcomposefs --digest-store="$work/release/img/composefs/objects" "$work/boot" "$work/release/img/slot.composefs"
sign_fixture slot.composefs
INITOS_PUBLISH_LATEST=0 OCI_INSECURE=1 bash "$script" publish "$work/release" \
    "$registry/initos" 20261116T130000Z "$work/date.refs"
diff "$work/latest-before" <(manifest "$registry/initos:latest")
! cmp -s "$work/latest-before" <(manifest "$registry/initos:20261116T130000Z")
manifest "$registry/initos:latest" |
    jq '.manifests[1].annotations["info.webinf.initos.role"]="objects"' |
    regctl manifest put "$registry/initos:bad-pair" \
        --content-type application/vnd.oci.image.index.v1+json
"$busybox_bin" sh <<'SH'
set --
. "$SCRIPT"
boot_preflight() { :; }
pull_slot() { echo "FAIL: accepted malformed release"; exit 99; }
upgrade "$RELEASE_REF:bad-pair" && exit 1
exit 0
SH
"$busybox_bin" sh <<'SH'
set --
. "$SCRIPT"
boot_preflight() { :; }
host_info() { printf '%s\n' disk=/dev/test active=101 inactive=102 esp=/dev/test102; }
_initos_bin() { echo false; }
oci_layers() { echo sha256:fixture; }
_oci_extract() { mkdir -p "$3/images"; echo untrusted > "$3/images/slot.composefs"; }
oci_pull() { echo premature > "$UPDATE_DIR/early-fetch"; return 1; }
upgrade "$RELEASE_REF" && exit 1
[ ! -e "$UPDATE_DIR/early-fetch" ] || exit 1
exit 0
SH
echo "PASS: closure-only firmware/boot publication, delta/rebase, import round-trip, release pairing and metadata rejection"

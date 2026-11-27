# VM support

There are many ways to run a VM - from 'full disk image with GPT and EFI' to micro-VMs.

This fits the 'minimal' category: it builds a kernel specifically to avoid the complex
`initrd` + module-loading overhead that most distro kernels require. Upstream NixOS
kernels need an initrd for early filesystems and VM block/transport drivers (`erofs`,
`ext4`, `squashfs`, `9p`, `virtiofs`, `virtio`, `virtio-pci`, `virtio-blk`,
`virtio-net`, `tun`, vsock).

This flake keeps a kernel for the no-initrd path.

## Flake outputs

Build with `nix build ./vm#<output>`:

| Output | Contents |
|--------|----------|
| `kernel-cloud` *(default)* | Kernel image (`bzImage`/`vmlinux`), merged config, `modules-cloud.erofs`, static BusyBox — all under `/opt/ssh-mesh-kernel/` |
| `vm-image` | `vm.erofs`: static Cloud Hypervisor, bootable VM kernel and matching modules |
| `vm-tools` | Symlinks to hypervisors: `cloud-hypervisor`, `ch-remote`, `virtiofsd`, `qemu-system-x86_64`, `crosvm`, `crun` |
| `vm-scripts` | `initos-init-vm` (VM PID-1 init, installed under `/opt/initos/bin/`), `vrun` multi-hypervisor launcher, `run_bwrap.sh` |
| `docker-image` | OCI image containing `kernel-cloud`, `vm-tools`, `vm-scripts`, `iproute2` and `erofs-utils`; published to `ghcr.io/costinm/initos-vm:latest` on main |

## Standalone VM image

`vm.erofs` is a host-side payload, not a guest root disk. It can be built
and replaced independently of `initos.erofs`. It is not part of the boot slot
or mounted automatically. Build it from the repository root:

```sh
nix build path:.#vm-image -o target/nix/vm-image
sudo mkdir -p /mnt/initos-vm
sudo mount -o loop,ro target/nix/vm-image/vm.erofs /mnt/initos-vm
```

With access to `/dev/kvm`, boot a separate raw EROFS guest disk:

```sh
/mnt/initos-vm/bin/cloud-hypervisor \
  --kernel /mnt/initos-vm/opt/ssh-mesh-kernel/bzImage \
  --disk path=./guest.erofs,image_type=raw,readonly=on \
  --cmdline 'console=ttyS0 root=/dev/vda rootfstype=erofs ro' \
  --serial tty --console off
```

The kernel has built-in virtio-blk and EROFS support, so this launch does not
need `virtiofsd` or an initrd. The matching `modules-cloud.erofs` is available
under `/opt/ssh-mesh-kernel` inside the payload if the guest needs modules.

## Directory layout

```
vm/
├── flake.nix          # this flake
├── flake.lock
├── base/
│   └── config/
│       ├── config.cloud       # base x86_64 kconfig for cloud VMs
│       └── config.cloud-amd64 # arch seed config
├── fragments/         # incremental kconfig fragments merged at build time
│   ├── common.fragment
│   ├── builtins.fragment
│   ├── filesystems.fragment
│   ├── crypto.fragment
│   ├── containers.fragment
│   ├── net.fragment
│   ├── cloud.fragment
│   └── virtio.fragment
├── bin/               # scripts shipped in the vm-scripts package
│   ├── initos-init-vm  # VM PID-1 init (busybox sh; no initrd required)
│   ├── vrun            # multi-hypervisor VM launcher (qemu/cloud-hv/crosvm)
│   └── run_bwrap.sh    # bwrap-based container launcher helper
└── tests/             # VM config and smoke tests
    ├── check_kernel_config.sh      # asserts required built-in kernel symbols
    ├── vmrun_composefs.sh          # unified single-boot suite via vm/bin/vrun
    └── guest/                      # scripts copied to writable state share (/x)
        ├── init.sh                 # guest mount/ro verification hook
        └── run.sh                  # guest loopback & payload SHA-256 verification hook
```

## Opinionated choices

- Custom kernel with enough built-in drivers to avoid initrd and module loading for
  most use cases (virtiofs, erofs, virtio-blk, virtio-net, vsock all built in).
- Rootfs is an erofs image with minimal userspace (based on BusyBox) and including
  `ssh-mesh` — since that is the primary workload being tested.
- `virtiofs` exposing a shared directory, including startup scripts.
- Console used either as a terminal, or as the main SSH connection. If used as a
  terminal, vsock is used for SSH.

## Network Model

Network is optional — the expectation is that the mesh will apply policies and handle
communication without having to intercept traffic, with application code using UDS or
localhost connections.

VMs that need to test `ssh-mesh` network integration use:
- **vsock** (`AF_VSOCK`): the VM guest connects to the host-side `ssh-mesh` over vsock.
- **mesh-init**: starts `ssh-mesh` and can activate a guest listener over vsock.
  Set `initos_mesh=1` to seed that listener on port 15022 with the sidecar
  defaults. This does not provide guest IP egress.

Transparent egress is a follow-up: wire guest iptables/nftables `REDIRECT`
to the mesh listener, exclude the proxy's own connections, and validate
original-destination forwarding over vsock without a tap, bridge, or veth.
The guest kernel includes the redirect and owner-match support; it does not
install rules at boot. `mesh-init` already has per-service
`[Network].egress_redirect_port` and `egress_redirect_uid` settings for
its `mesh-tun` backend; they are not wired to the VM's vsock transport.

## Hypervisors

`vrun` auto-detects the best available hypervisor (prefers crosvm → cloud-hypervisor
→ qemu when KVM is available, falls back to qemu via TCG). Override with `virt=ch`,
`virt=qemu`, or `virt=crosvm`.

The `vm-tools` package and `docker-image` output bundle all three hypervisors. The
kernel `kernel-cloud` package is intentionally kept separate so it can be copied to
another machine without pulling hypervisor closures along.

## Boot tests and composefs exports

The VM workflow builds the checked-in lock on push/PR and refreshes the VM
flake inputs before its weekly build. To refresh the local pin, run
`nix flake update --flake ./vm`.

```sh
nix build ./vm#kernel-cloud -o target/nix/vm-kernel
nix build ./vm#vm-tools -o target/nix/vm-tools
vm/tests/vmrun_composefs.sh all
```

`vm/tests/vmrun_composefs.sh` launches VMs through `vm/bin/vrun`
(`start_composefs` or `start_mounted`) across `cloud-hypervisor`, `crosvm`, or
`qemu9p` (or `all` to run the same suite once per hypervisor, with TCG fallback for
QEMU when KVM is unavailable). It boots the sidecar over virtio-blk using
`bzImage` by default (matching `vm-image`, with `vmlinux` fallback), attaches
both the read-only workload tree (`cfs` -> `/run/cfs/root`) and a writable state
share (`state` -> `/x`), and in a single boot runs `vm/tests/guest/init.sh` and
`vm/tests/guest/run.sh` to verify mountpoints, read-only rootfs and workload
enforcement, loopback networking, and payload SHA-256 hashes (omitting
`CFS_DIR`/`CFS_REF`/`CFS_MOUNT` auto-generates a disposable composefs CAS).
Set `REPACK_INIT_VM=1` (with `fsck.erofs`/`mkfs.erofs` on `PATH` or `EROFS_BIN`)
to repack `SIDECAR` with local `vm/bin/initos-init-vm` edits, `CFS_META_FILE=1`
to exercise the guest loop driver, or `MESH=1` to boot `mesh-init` interactively.
The old mesh-init hardening runner was also retired: it exercised a removed
supervisor CLI. This composefs smoke test does not replace those policy checks.

For host verification, mount the trusted metadata with `mount.composefs`
using `verity,digest=<trusted-image-digest>,basedir=<sealed-objects>`, then
export the **resulting mount**, not its lower directory:

```sh
SIDECAR=/path/to/initos.erofs CFS_MOUNT=/mnt/verified-tree CFS_PROBE=path/to/file \
  vm/tests/vmrun_composefs.sh all
```

The guest sees the tree read-only at `/run/cfs/root`. Its kernel does not verify
the data: the host enforces verity on the composefs lower. A host-side overlay
can add or replace files, but those upper-layer bytes are **not** covered by
the lower's verity guarantees. Prefer a read-only verified view when the guest
must see only verified files.

CI also runs `vm/tests/check_kernel_config.sh <config>` (built-in kernel
symbols) alongside `sh -n` / `bash -n` on VM scripts.

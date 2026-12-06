# VM support

## Launching a VM

Mount the `vm-runtime` Nix artifact at `/opt/vm` or symlink `/opt/vm` to its
output, with its Nix closure available on the host. Run
`/opt/vm/bin/vrun <command> [args...]` with the VM's environment. `VIRT`
defaults to `/opt/vm`; set `VIRT=/path/to/vm-runtime` to use another location.
The launcher does not infer the runtime from a Nix profile, the working
directory, or the launcher path. An explicitly set `NIX_PROFILE` can still
provide the `nix-profile` link for mesh app/host guests.

### Prepared root

Put the complete guest filesystem in `/x/vol/$POD/rootfs` (`POD_BASE`
overrides `/x/vol`). It is the same tree you can point chroot, LXC, or
`podman run --rootfs` at; don't run multiple writers against it concurrently.

```sh
POD=my-vm /opt/vm/bin/vrun start
```

`vrun` exports that directory as the single `src` virtiofs root. It doesn't
copy in BusyBox or init, create an overlay, or set up host mounts. Guest
writes go to the actual tree, subject to host filesystem permissions.
Keep `WORK` (default `/run/virt/$POD`) outside the tree.

Direct boot runs `/sbin/init` by default. Set `VIRT_GUEST_INIT` to an absolute
guest path to run an init or wrapper installed when the tree was prepared.
With distro PID 1, configure pseudo-filesystems, networking, workspace disks
and any `/x` or state mounts in the guest (for example, using its network
manager and `/etc/fstab`). Host QEMU provides user networking by default;
Cloud Hypervisor can attach a prepared `vm-$POD` tap. The launcher can
attach disks, but `vm_ip`, `vm_gw` and `initos_*` setup parameters do not
configure distro PID 1. A staged wrapper can consume them and exec the
distro init. Cloud Hypervisor and QEMU attach `IMGDIR/$POD-{rootfs,data*,cache}.img`
when present; use filesystem labels or UUIDs, not virtio-blk letters.

### Root selection and staged bootstrap

`vrun` sources `$SRC/env` first (`SRC` defaults to `$HOME/apps/$POD`).
`VIRT_ROOT_MODE=prepared` requires the tree and fails if it is missing.
In `auto` (default), an existing tree is used unless a custom `VM_SHARE`,
`VM_PRIVATE_SHARE=1`, or an SSH mesh launch mode selects its own staging.
Without a tree, `vrun` stages BusyBox and `initos-init-vm` in `$WORK/share`
and boots that directory directly over virtiofs. Use `VIRT_ROOT_MODE=legacy`
to request this explicitly. The staged boot supports `SRC/vm-share` and
`SRC/vm-init`. `VM_PRIVATE_SHARE=1` requires a private mount namespace.

`virt=qemu9p`, `VIRT_ROOT_MODE=erofs`, and the `VIRT_ROOTFS` and `ROOTFS`
root-image overrides are no longer supported. This does not affect the
separate EFI/TPM QEMU tests or EROFS modules disks.

`SSH_MESH_VRUN_APP` and `SSH_MESH_VRUN_HOST` still stage their state and
hooks and retain their transport settings, but now boot `VM_SHARE` as `/`.
Remove `SSH_MESH_APP_VM_ROOTFS` and `SSH_MESH_HOST_VM_ROOTFS` overrides.
Hooks that used `/run/initos-share` must use `/`; stage any guest binaries
or hooks previously provided by the root image yourself. The host mode no
longer copies `ssh-mesh.erofs` into the nested-VM artifacts directory.
End-to-end SSH mesh compatibility has not been verified.

See the [launch examples](../examples/vm/README.md). Run
`vm/tests/vmrun_distro.sh /opt/vm` with `mkfs.ext4` on `PATH` to smoke-test
the prepared QEMU virtiofs root and a separate workspace disk.

### mesh-init as guest PID 1 (experimental)

- **Boot:** Set `VIRT_MESH_INIT=/path/to/static-musl/mesh-init` and `virt=ch`
  for `vrun start`. Use an empty or already staged `VM_SHARE` (default:
  `$WORK/share`); staging is reused across restarts, and `SRC/etc/mesh-init`
  is only copied at first stage.
  `vrun` boots that single virtiofs root and stages `$SRC/etc/mesh-init`
  as `/etc/mesh-init`. Set `CMD_OPTS='MESH_INIT_DIR=/etc/mesh-init'` to use
  those service configs. No BusyBox, initrd, or boot disk is needed.
- **Guest setup:** `mesh-init` mounts the basic kernel filesystems and
  supervises services. For static IPv4, prepare the host `vm-$POD` tap
  and set `vm_ip` (CIDR) and `vm_gw`. Bridging stays on the host.
- **Disks (not wired up yet):** Have a separate InitOS mounter handle
  label-based `/x`, optional swap, and ComposeFS. A mesh-init device-event
  hook could invoke it on disk attach. There is no automatic mounting or
  distro-init handoff in this mode today.

### Light containers

`mesh-init` can supervise an app in a prepared root with a private mount
namespace, optional overlay and bind mounts, and a private network namespace
(`netns`). `pasta` or `mesh-tun` can connect that namespace when configured.
The app shares the host kernel; no guest boot is needed.

### Host, container, and VM environments

Linux consumes kernel options such as `root=`, `rootfstype=`, `ro`/`rw`,
`init=`, `rdinit=` and `console=`. Before `--`, Linux passes unrecognized,
undotted `NAME=value` tokens to init as environment variables, not CLI
options; unrecognized bare words and tokens after `--` become init arguments.
Neither the Rust InitOS initrd nor mesh-init's VM setup reads `/proc/cmdline`
directly. The host's signed command line remains visible to the next init
(e.g. systemd).

| Stage | Input | Boot/setup controls |
|---|---|---|
| Host: InitOS initrd | Init environment (from the verified loader config on signed boots) | `INITOS_IMG` (default `/initos/initos.erofs`), `INITOS_DATA` (STATE label, default `STATE`), `INITOS_ROOT` (root selection), `INITOS_INIT` (normal handoff executable), `INITOS_STATELESS=1`, `INITOS_PUB_KEY` (verification key override), `INITOS_EFI_PATH` (efivars path). No initrd CLI. `INITOS_BOOT_DISK`, `INITOS_BOOT_PARTITION`, `INITOS_NIXOS_SYSTEM` and `INITOS_BOOT_ERROR` are boot outputs, not selectors. |
| Host: test controls | Init environment | `INITOS_TEST_MODE`, `INITOS_TEST_PROVISION`, `INITOS_TEST_PROVISION_VERITY`, `INITOS_TEST_PASSWORD_BUDGET_SECS`; test provisioning/password controls, not production settings. |
| Host: handoff | Files / boot menu | Normal handoff can use executable `/z/c/initos/init-101` or `init-102` for the current slot, or `/z/c/home/system/etc/init`. The signed mesh sidecar uses `/home/system/etc/mesh-init` and a packaged read-only fallback; it clears inherited `MESH_INIT_DIR`, `MESH_HOME`, `MESH_HOME_BASE`, `MESH_INIT_DEFAULTS_DIR`, `MESH_LOG_DIR` and sets its own `MESH_INIT_FALLBACK_DIR`. No VM networking is applied to the host. |
| mesh-init: shared startup | Process environment | Config: `MESH_INIT_DIR`, `MESH_INIT_FALLBACK_DIR`, `MESH_INIT_DEFAULTS_DIR`, `MESH_INIT_SEED`; paths: `HOME`, `MESH_HOME`, `MESH_HOME_BASE`, `MESH_OPT_BASE`; control: `MESH_INIT_SOCK`, `MESH_INIT_RUN` (legacy fallback), `MESH_INIT_SEQPACKET_SOCK`; logs: `MESH_LOG_DIR`. On-demand setup: `USER_INIT`, `MESH_INIT_UIDMAP`, `MESH_INIT_UID_MIN`, `MESH_INIT_UID_MAX`, `MESH_RUN_USER_BASE`. |
| mesh-init: shared startup | CLI | `mesh-init` supervises configured services; `mesh-init COMMAND [args…]` runs a foreground command. `--help`, `--version` and `seed [--preview]` are operator interfaces, not guest boot flags. |
| Light container | Service TOML, not boot env | `[Service]` `RootDirectory`, `RootOverlay`, `PrivateTmp`, `PrivateDevices`, `ProtectSystem`, `ProtectHome`, `ReadWritePaths`, `ReadOnlyPaths`, `InaccessiblePaths`, `PrivateNetwork`; `[Network]` selects `backend` (`none`, `pasta`, `mesh-tun`) and attachment settings (`command`, `args`, `env`, `if_name`, `address`, `gateway`, `mtu`, `default_route`, `control_socket`, `egress_redirect_port`, `egress_redirect_uid`). `MESH_TUN_CONTROL_SOCKET` is the socket fallback. No guest kernel or guest command line. |
| VM: mesh-init PID 1 | Guest kernel command line → init environment | `MESH_INIT_VM=1` enables VM setup only for PID 1. `initos_ip=<IPv4>/<prefix>` configures `eth0` and brings up `lo` and `eth0`; optional `initos_gw=<IPv4>` adds the default route. Neither set means no network setup. `initos_root`, `initos_data` and other InitOS-specific guest keys do not configure mesh-init. |
| VM: launcher | Host CLI and environment | `vrun start` with `VIRT_MESH_INIT` selects direct mesh-init boot (`virt=ch`) and emits `MESH_INIT_VM=1`; arguments encoded as `initos_cmd` are not mesh-init CLI arguments. `CMD_OPTS` supplies guest kernel tokens; `OPTS` supplies hypervisor options. `NO_NET`, `NETX`, `vm_ip`, `vm_gw`, `VSOCK_CID` and `SSH_MESH_VSOCK_PORT` are launcher inputs, not mesh-init guest-setup variables. |
| VM: launcher | Host artifacts and devices | In addition to the paths above: `POD` may fall back to `RC_SVCNAME`, `SSH_MESH_VM_NODE`, or the `vrun-<name>` filename; `VIRT_{ROOT,BIN,IMG,BOOT,OPT}` and `VIRT_{KERNEL,MODULES,BUSYBOX,INITOS_INIT_VM,CLOUD_HYPERVISOR,VIRTIOFSD,QEMU,CROSVM}` override artifact lookup (QEMU/crosvm also accept `KERNEL`). `IMGDIR`, `DISKS`, `QDISKS`, `vm_cpu`, `vm_mem`, `vm_mem_mb`, `vm_balloon`, `DEBUG`, `QEMU_UI`, `STDIO_ACTIVATION`, and `virtiofsd_*` tune disks, compute, console or file sharing. See [`vrun`](bin/vrun) for per-backend applicability and SSH mesh inputs. |
| VM: shell bootstrap only | Guest init environment | `initos-init-vm`, **not** mesh-init, uses `initos_direct_root`, `initos_root`, `initos_modules`, `initos_data`, `initos_cache`, `initos_host`, `initos_dbg`, and static/bridge network inputs `initos_ip`, `initos_gw`, `ipv6_addr`, `ipv6_gw`, `ipv4_addr`, `br_addr`. It checks whether `/proc/cmdline` exists but does not parse it. |

See mesh-init's [environment inventory](https://github.com/costinm/ssh-mesh/blob/main/crates/mesh-init/ENV.md)
for supervisor tuning and inherited activation variables, and its
[configuration reference](https://github.com/costinm/ssh-mesh/blob/main/crates/mesh-init/CONFIG.md)
for service settings. Service `[Environment]` sets the child's environment,
not the supervisor's boot options.

## Flake outputs

| Output | Contents |
|--------|----------|
| `kernel-cloud` *(default)* | Kernel image (`bzImage`/`vmlinux`), merged config, `modules-cloud.erofs`, static BusyBox — all under `/opt/ssh-mesh-kernel/` |
| `vm-image` | `vm.erofs`: host-side payload with static Cloud Hypervisor, VM kernel and matching modules; not a guest root disk |
| `vm-tools` | Symlinks to hypervisors: `cloud-hypervisor`, `ch-remote`, `virtiofsd`, `qemu-system-x86_64`, `crosvm`, `crun` |
| `vm-scripts` | `initos-init-vm` (VM PID-1 init, installed under `/opt/initos/bin/`), `vrun` multi-hypervisor launcher, `run_bwrap.sh` |
| `vm-runtime` | Kernel, hypervisors, launch scripts and `unshare` in one output |
| `docker-image` | OCI image containing `kernel-cloud`, `vm-tools`, `vm-scripts`, `iproute2` and `erofs-utils`; published to `ghcr.io/costinm/initos-vm:latest` on main |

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
│   ├── vrun            # multi-hypervisor VM launcher (qemu/cloud-hv/crosvm)
│   └── run_bwrap.sh    # bwrap-based container launcher helper
└── tests/             # VM config and smoke tests
    ├── check_kernel_config.sh      # asserts required built-in kernel symbols
    └── vmrun_distro.sh             # prepared distro and single-share boot smoke test
```

## Opinionated choices

- Custom kernel with enough built-in drivers to avoid initrd and module loading for
  most use cases (virtiofs, erofs, virtio-blk, virtio-net, vsock all built in).
- The InitOS sidecar is an EROFS image with minimal BusyBox userspace and
  `ssh-mesh`; it is separate from the supplied guest root.
- `virtiofs` exposing a shared directory, including startup scripts.
- The serial console is available independently of guest SSH.

## Network Model

Network is optional — the expectation is that the mesh will apply policies and handle
communication without having to intercept traffic, with application code using UDS or
localhost connections.

`VSOCK_CID` can attach a vsock device where supported. VM init does not
configure a listener or start `mesh-init`; configure those in the guest
workload.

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

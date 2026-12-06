# VM launch examples

The [NixOS](nixos-vm.toml) and [Debian](debian-vm.toml) mesh-init manifests use
the standard [VM runtime layout and launcher environment](../../vm/README.md#launching-a-vm).
Prepare `/x/vol/debian-vm/rootfs` and `/x/vol/nixos-vm/rootfs` before
starting. Each tree needs its own `/sbin/init` and all its dependencies;
for NixOS this includes the closure under the guest's `/nix/store`.
The launcher exports each root directly over virtiofs, with no setup mounts
or separate boot image. Attach any workspace disks via `IMGDIR` and mount
them by label or UUID in the guest.

For bridged networking on host4, attach the `vm-nixos-vm` and `vm-debian-vm`
taps to `br-lan`. Configure guest `eth0` inside NixOS and Debian, for example
with `192.168.4.2/18` and `192.168.4.3/18` respectively, both via
`192.168.1.254`. Stop any prototype VMs using those addresses before launch.

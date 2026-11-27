#!/usr/bin/env bash
set -euo pipefail
config=${1:?usage: check_kernel_config.sh KERNEL_CONFIG}
for symbol in BLK_DEV_LOOP EXT4_FS EROFS_FS EROFS_FS_BACKED_BY_FILE \
    EROFS_FS_XATTR OVERLAY_FS OVERLAY_FS_METACOPY FS_VERITY \
    VIRTIO_PCI VIRTIO_BLK VIRTIO_CONSOLE VIRTIO_FS FUSE_FS \
    NET_9P_VIRTIO 9P_FS VSOCKETS VIRTIO_VSOCKETS \
    NF_CONNTRACK NF_NAT NF_TABLES NFT_REDIR \
    NETFILTER_XT_TARGET_REDIRECT NETFILTER_XT_MATCH_OWNER; do
    grep -Fxq "CONFIG_${symbol}=y" "$config" || {
        echo "VM config needs CONFIG_${symbol}=y" >&2
        exit 1
    }
done

#!/bin/sh
# Run on a KVM host with a current static mesh-init prototype.
set -eu
runtime=$(realpath -e "${1:?usage: $0 VM_RUNTIME STATIC_MESH_INIT}")
mesh_init=$(realpath -e "${2:?usage: $0 VM_RUNTIME STATIC_MESH_INIT}")
repo=$(cd "$(dirname "$0")/../.." && pwd)
scratch=${VM_SMOKE_DIR:-"$repo/target"}
mkdir -p "$scratch"
w=$(mktemp -d "$scratch/vm-mesh-init.XXXXXXXX")
launcher=${VM_SMOKE_VRUN:-"$repo/vm/bin/vrun"}
# Keep the vm- prefixed tap name within Linux's 15-character limit.
pod="mi-${w##*.}"
tap=
cleanup() {
    POD="$pod" WORK="$w/work" VIRT="$runtime" "$launcher" stop || :
    if [ -n "$tap" ]; then ip link del "$tap"; fi
}
trap cleanup EXIT

net_check=0
if [ "${VM_SMOKE_NET:-0}" = 1 ]; then
    ip tuntap add dev "vm-$pod" mode tap
    tap="vm-$pod"
    ip link set "$tap" up
    net_check=1
fi

mkdir -p "$w/src/etc/mesh-init" "$w/disks"
cat > "$w/src/etc/mesh-init/init-smoke.toml" <<'EOF'
[Service]
Type = "oneshot"
ExecStart = "/etc/mesh-init/smoke"
EOF
cat > "$w/smoke.c" <<'EOF'
#include <arpa/inet.h>
#include <net/if.h>
#include <signal.h>
#include <stdlib.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <unistd.h>

#if NET_CHECK
static int network_ready(void) {
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    struct ifreq ifr = { .ifr_name = "lo" };
    if (fd < 0 || ioctl(fd, SIOCGIFFLAGS, &ifr) < 0 || !(ifr.ifr_flags & IFF_UP))
        return 0;
    strcpy(ifr.ifr_name, "eth0");
    if (ioctl(fd, SIOCGIFFLAGS, &ifr) < 0 || !(ifr.ifr_flags & IFF_UP) ||
        ioctl(fd, SIOCGIFADDR, &ifr) < 0 ||
        ((struct sockaddr_in *)&ifr.ifr_addr)->sin_addr.s_addr != inet_addr("198.18.153.2") ||
        ioctl(fd, SIOCGIFNETMASK, &ifr) < 0 ||
        ((struct sockaddr_in *)&ifr.ifr_netmask)->sin_addr.s_addr != inet_addr("255.255.255.0"))
        return 0;
    close(fd);
    FILE *routes = fopen("/proc/net/route", "r");
    if (!routes)
        return 0;
    char line[512], iface[IFNAMSIZ];
    unsigned dest, gateway, flags;
    while (fgets(line, sizeof line, routes)) {
        if (sscanf(line, "%15s %x %x %x", iface, &dest, &gateway, &flags) == 4 &&
            !strcmp(iface, "eth0") && dest == 0 &&
            gateway == inet_addr("198.18.153.1") && (flags & 3) == 3) {
            fclose(routes);
            return 1;
        }
    }
    fclose(routes);
    return 0;
}
#endif

int main(void) {
    const char init[] = "/bin/mesh-init";
    char exe[128], line[4096], device[256], target[256], fs[32];
    int roots = 0, shares = 0;
    if (readlink("/proc/1/exe", exe, sizeof exe) != sizeof init - 1 ||
        memcmp(exe, init, sizeof init - 1) != 0)
        return 1;
    FILE *mounts = fopen("/proc/mounts", "r");
    if (!mounts)
        return 1;
    while (fgets(line, sizeof line, mounts)) {
        if (sscanf(line, "%255s %255s %31s", device, target, fs) != 3)
            return 1;
        if (!strcmp(target, "/x"))
            return 1;
        if (!strcmp(fs, "virtiofs") || !strcmp(fs, "9p"))
            shares++;
        if (!strcmp(device, "src") && !strcmp(target, "/") && !strcmp(fs, "virtiofs"))
            roots++;
    }
    if (ferror(mounts) || roots != 1 || shares != 1)
        return 1;
    fclose(mounts);
#if NET_CHECK
    if (!network_ready())
        return 1;
#else
    if (if_nametoindex("eth0"))
        return 1;
#endif
    FILE *console = fopen("/dev/console", "w");
    if (!console || fputs("MESH-INIT-VM-PASS\n", console) < 0 || fclose(console))
        return 1;
    /* PID 1 ignores SIGTERM until the supervisor installs its handler. */
    for (int i = 0; i < 100; ++i) {
        FILE *status = fopen("/proc/1/status", "r");
        if (!status)
            return 1;
        int ready = 0;
        while (fgets(line, sizeof line, status))
            if (!strncmp(line, "SigCgt:", 7))
                ready = (strtoull(line + 7, NULL, 16) >> (SIGTERM - 1)) & 1;
        fclose(status);
        if (ready)
            return kill(1, SIGTERM) != 0;
        usleep(10000);
    }
    return 1;
}
EOF
"${CC:-x86_64-linux-musl-gcc}" -static -no-pie -Os -Wall -Wextra -Werror -DNET_CHECK="$net_check" \
    -o "$w/src/etc/mesh-init/smoke" "$w/smoke.c"

echo "VM log: $w/boot.log"
POD="$pod" WORK="$w/work" IMGDIR="$w/disks" VIRT="$runtime" SRC="$w/src" \
    VIRT_MESH_INIT="$mesh_init" virt=ch NO_NET=1 STDIO_ACTIVATION=1 \
    vm_ip=198.18.153.2/24 vm_gw=198.18.153.1 \
    CMD_OPTS="MESH_INIT_DIR=/etc/mesh-init MESH_LOG_DIR=/run/mesh-logs ${VM_SMOKE_CMD_OPTS:-}" \
    timeout 30s "$launcher" start > "$w/boot.log" 2>&1 ||
    { cat "$w/boot.log" "$w/work/console.log" >&2; exit 1; }
grep -aF MESH-INIT-VM-PASS "$w/work/console.log" ||
    { cat "$w/boot.log" "$w/work/console.log" >&2; exit 1; }
# Cloud Hypervisor can exit before the kernel's final console line is flushed.
grep -aF 'VM supervisor finished; powering off' "$w/work/console.log" ||
    { cat "$w/work/console.log" >&2; exit 1; }

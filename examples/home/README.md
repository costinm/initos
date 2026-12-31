# Host-neutral `/home` templates

Checked-in configs for persistent `STATE` (`/home` / `/z/c/home`), with zero hostnames, IPs, SSIDs, or keys. Site-specific files use `*.tmpl` and `envsubst`.

Keep `/etc` pristine (never create `/etc/mesh-init`).

## Layout

| Path | Required | Notes |
| --- | --- | --- |
| `admin/etc/mesh-init/lmesh.toml` | yes | `lmesh` owning Wi-Fi as `net` (`1006:1006`) |
| `admin/etc/mesh-init/ssh-mesh.toml` | yes | `ssh-mesh` as `150:150`; uncomment `seqpacket` once the boot slot's `mesh-init` supports it |
| `admin/etc/mesh-init/desktop-launch.toml` | desktop | Managed launcher template for `system` (`1000`) |
| `admin/etc/mesh-init/initos-upgrade.toml` | optional | Boot auto-upgrade service (scheduled via `mesh-init`, not autostarted) |
| `admin/etc/mesh-init/fscache.toml` | optional | `cachefiles` backing daemon for 9p mounts |
| `admin/etc/mesh-init/peer-9p.toml` | optional | Read-only 9p mount over `ssh-mesh` `local_forward` (`127.0.0.1:15102`) |
| `admin/etc/mesh-init/net-recovery.toml` | optional | Manual `/home/net/start.sh` fallback (not autostarted) |
| `net/net.toml.tmpl` | yes | Network policy for `lmesh` (`ipv4_auto` uses `host<N>`) |
| `ssh-mesh/etc/mesh.toml.tmpl` | optional | Outbound `ssh-mesh` tunnel for `peer-9p.toml` |
| `root/etc/rc.local` | desktop | Creates `/run/{wayland-apps,mesh-bus}` and registers `greeters` |
| `system/.profile`, `system/bin/start-labwc`, `system/.config/labwc/*` | desktop | `system` (`1000`) login and `labwc` session |
| `system/.config/cfs/worker.conf.tmpl` | yes | Non-root `cfs` remote for `system` |

## Apply

Set site values:

```sh
export CFS_REMOTE=tcp://SIGNER_IP:15032
export IPV4_AUTO_BASE=192.168.0.0 IPV4_PREFIX=22 DEFAULT_GATEWAY=192.168.0.1 DNS_SERVER=1.1.1.1
# Optional (only for peer-9p.toml):
export PEER_NAME=peer PEER_HOST=SIGNER_IP PEER_PUBKEY='ecdsa-sha2-nistp256 ...'
```

Copy and render as root (omit optional unit files you do not want):

```sh
# admin (core services)
install -d -o admin -g admin -m 0700 /home/admin/etc/mesh-init
install -o admin -g admin -m 0600 examples/home/admin/etc/mesh-init/*.toml /home/admin/etc/mesh-init/

# net (lmesh reads net.toml and wpa_supplicant.conf as group net)
install -d -o root -g net -m 0755 /home/net
install -d -o net -g net -m 0700 /home/net/log /home/net/etc /home/net/etc/paired
envsubst < examples/home/net/net.toml.tmpl > /home/net/net.toml
chown root:net /home/net/net.toml && chmod 0640 /home/net/net.toml
chgrp net /home/net/wpa_supplicant.conf && chmod 0640 /home/net/wpa_supplicant.conf
chown net:net /home/lmesh 2>/dev/null || true

# optional ssh-mesh outbound tunnel
install -d -o ssh-mesh -g ssh-mesh -m 0750 /home/ssh-mesh/etc
envsubst < examples/home/ssh-mesh/etc/mesh.toml.tmpl > /home/ssh-mesh/etc/mesh.toml
chown root:ssh-mesh /home/ssh-mesh/etc/mesh.toml && chmod 0640 /home/ssh-mesh/etc/mesh.toml

# root boot hook
install -d -o root -g root -m 0700 /z/c/home/root/etc
install -o root -g root -m 0700 examples/home/root/etc/rc.local /z/c/home/root/etc/rc.local

# system (desktop owner)
cp -a examples/home/system/. /home/system/
rm -f /home/system/.config/cfs/worker.conf.tmpl
envsubst < examples/home/system/.config/cfs/worker.conf.tmpl > /home/system/.config/cfs/worker.conf
chown -R system:system /home/system/.profile /home/system/bin /home/system/.config/cfs /home/system/.config/labwc
```

Copy the signer public key `<16-hex-key-id>` into `/home/system/.config/cfs/trust/` (`0644`, `system:system`) and `/z/c/initos/trust/` (`0644`, `root:root`).

## Schedule auto-upgrade

After `mesh-init` is running with `initos-upgrade.toml`:

```sh
mesh unix:///run/mesh/mesh-init/mesh.sock.fval mesh-init schedule_job \
  'config={"name":"initos-upgrade","service":"initos-upgrade","schedule":{"periodic_secs":86400},"constraints":{"network_type":"any"},"persisted":true}'
```

# Single host configuration. Rendered by `sidecar/bin/setup-nixos`, which
# substitutes the hostname and the per-host role (examples/hosts.txt:
# <name>=ui or <name>=server) into the placeholders below.
# Comment note: the renderer replaces placeholders everywhere, so this
# header intentionally avoids spelling them with their dollar prefix.
# Host-specific one-off overrides belong in /z/c/home/system/etc/rc.local or a
# user-level profile - keep this file uniform so any rootfs boots any slot.
import <initos/examples/base/configuration.nix> {
  hostname = "$INITOS_HOSTNAME";
  ui = $INITOS_UI;
  extraUsers = [ "net" "llama" ];
  extraPackages = _pkgs: [ ];
}

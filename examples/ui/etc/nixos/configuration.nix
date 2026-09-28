# UI host: shared base plus the labwc/wayland desktop stack.

import <initos/examples/base/configuration.nix> {
  # Rendered by `sidecar/bin/setup-nixos` on the build machine.
  hostname = "$INITOS_HOSTNAME";
  ui = true;
  extraPackages = pkgs: with pkgs; [
    labwc
    foot
    waybar
    fuzzel
  ];
}

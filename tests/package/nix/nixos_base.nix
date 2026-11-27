# Evaluate the actual shared rootfs module without building a system image.
let
  nixpkgs = (builtins.getFlake ("path:" + toString ../../..)).inputs.nixpkgs;
  system = import (nixpkgs + "/nixos/lib/eval-config.nix") {
    system = "x86_64-linux";
    modules = [
      ../../../examples/etc/nixos/configuration.nix
      { system.copySystemConfiguration = false; }
    ];
  };
  c = system.config;
in {
  mesh = {
    inherit (c.systemd.units."mesh-init.service") wantedBy overrideStrategy text;
  };
  login = c.services.logind.settings.Login;
  manager = c.systemd.settings.Manager;
  hostname = c.networking.hostName;
  sshMeshUid = c.users.users.ssh-mesh.uid;
  sshMeshGid = c.users.groups.ssh-mesh.gid;
  graphics = c.hardware.graphics.enable;
  seatd = c.services.seatd.enable;
  labwc = c.programs.labwc.enable;
  portal = c.xdg.portal.enable;
  pam = builtins.attrNames c.security.pam.services;
  packages = map (p: p.pname or p.name) c.environment.systemPackages;
  shellInit = c.environment.shellInit;
  tmpfiles = c.systemd.tmpfiles.rules;
  wireless = c.networking.wireless.enable;
}

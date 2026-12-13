# Evaluate the real example identities with NixOS, without building/activating.
let
  nixpkgs = (builtins.getFlake ("path:" + toString ../..)).inputs.nixpkgs;
  evaluated = import (nixpkgs + "/nixos/lib/eval-config.nix") {
    system = "x86_64-linux";
    modules = [
      ../../etc/nixos/configuration.nix
      { system.copySystemConfiguration = false; }
    ];
  };
  users = evaluated.config.users.users;
  groups = evaluated.config.users.groups;
  names = [ "system" "ui" "build" "net" "llama" "browser" "dev" ];
  ids = map (name: users.${name}.uid) names;
in
assert builtins.length ids == builtins.length (evaluated.lib.unique ids);
assert users.system.uid == 1000 && users.system.group == "system";
assert users.ui.uid == 1001 && users.ui.group == "ui";
assert groups.ui.gid == 1001 && users.ui.home == "/home/ui" && users.ui.createHome;
assert builtins.all (group: builtins.elem group users.ui.extraGroups
  && builtins.elem group users.system.extraGroups) [ "video" "audio" "input" "render" ];
assert !(builtins.elem "wheel" users.ui.extraGroups);
assert !(builtins.elem "networkmanager" users.ui.extraGroups);
assert users.build.uid == 1005 && users.build.group == "build";
assert users.net.uid == 1006 && users.net.group == "net";
assert users.llama.uid == 1007 && users.llama.group == "llama";
assert groups.system.gid == 1000 && groups.build.gid == 1005;
assert groups.net.gid == 1006 && groups.llama.gid == 1007;
assert users.browser.uid == 1008 && users.browser.group == "browser" && groups.browser.gid == 1008;
assert users.dev.uid == 1009 && users.dev.group == "dev" && groups.dev.gid == 1009;
assert groups.users.gid == 100;
assert builtins.all (user:
  user.openssh.authorizedKeys.keys == [ ]
  && user.openssh.authorizedKeys.keyFiles == [ ]
) (builtins.attrValues users);
builtins.listToAttrs (map (name: {
  inherit name;
  value = [ users.${name}.uid groups.${name}.gid ];
}) names)

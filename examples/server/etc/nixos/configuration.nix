# Server host (NVidia cards for llama and dev): shared base without UI.
# llama.cpp is compiled locally through the gpu profile below, not taken
# from nixpkgs prebuilt.
#
# The NVIDIA kernel modules are not handled by this configuration: the
# running kernel comes from the initos signed slot payload, built from
# ./linux#kernel-host-nvidia and signed like any other slot.

import <initos/examples/base/configuration.nix> {
  # Rendered by `sidecar/bin/setup-nixos` on the build machine.
  hostname = "$INITOS_HOSTNAME";
  ui = false;
  extraUsers = [ "net" "llama" ];
  extraPackages = pkgs:
    let
      # CUDA llama.cpp (llama-cli, llama-server, ...), setenv launcher,
      # CUDA toolkit and NVIDIA userspace (nvidia-smi, libcuda).
      gpu = import <initos/examples/server/gpu/profile.nix> { inherit pkgs; };
    in [ gpu.profile ];
}

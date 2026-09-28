# CUDA llama.cpp profile plus matching NVIDIA userspace, usable from the
# server NixOS configuration (examples/server) or through the wrapper flake:
#   nix build ./examples/server/gpu --out-link target/llama-cuda-profile
# About 5 GB unpacked; build it only on GPU hosts.
# The NVIDIA kernel modules are separate: built by linux#kernel-host-nvidia
# and shipped in the signed server slot payload.
# Binaries: llama-cpp suite, setenv, nvidia-smi, nvidia-cuda-mps-control.

{
  pkgs,
  llama-cpp ? pkgs.llama-cpp,
}:

let
  # nodejs runs its own test suite as part of the build; one of the fs
  # tests has been flaky on node 26. llama-cpp only needs the interpreter
  # at build time, so use a test-free build.
  nodejs-build = pkgs.nodejs.overrideAttrs (old: {
    doCheck = false;
    doInstallCheck = false;
  });
  llama-cuda = llama-cpp.override {
    cudaSupport = true;
    nodejs_latest = nodejs-build;
  };
  cuda-toolkit = pkgs.cudaPackages.cudatoolkit;
  nvidia = pkgs.linuxPackages.nvidia_x11;

  runtimePath = pkgs.lib.makeBinPath [
    cuda-toolkit
    nvidia.bin
  ];

  runtimeLibPath = pkgs.lib.makeLibraryPath [
    cuda-toolkit
    nvidia
    pkgs.stdenv.cc.cc.lib
  ];

  setenv = pkgs.writeShellScriptBin "setenv" ''
    # Source this file to update the current shell:
    #   source /run/current-system/sw/setenv
    #
    # Running it directly starts an interactive shell with the same env.
    if (return 0 2>/dev/null); then
      sourced=1
    else
      sourced=0
    fi

    script="''${BASH_SOURCE[0]:-$0}"
    profile_bin="$(cd "$(dirname "$script")" && pwd)"

    export CUDA_HOME="${cuda-toolkit}"
    export CUDA_PATH="${cuda-toolkit}"
    export PATH="$profile_bin:${runtimePath}:$PATH"
    export LD_LIBRARY_PATH="${runtimeLibPath}:''${LD_LIBRARY_PATH:-}"

    if [ "$sourced" -eq 0 ]; then
      exec "''${SHELL:-/bin/sh}" -i
    fi
  '';

  wrapped-llama = pkgs.runCommand "llama-cpp-cuda-wrapped"
    {
      nativeBuildInputs = [ pkgs.makeWrapper ];
    }
    ''
      mkdir -p $out/bin

      for bin in ${llama-cuda}/bin/*; do
        name="$(basename "$bin")"
        makeWrapper "$bin" "$out/bin/$name" \
          --set CUDA_HOME "${cuda-toolkit}" \
          --set CUDA_PATH "${cuda-toolkit}" \
          --prefix PATH : "${runtimePath}" \
          --prefix LD_LIBRARY_PATH : "${runtimeLibPath}"
      done
    '';

  profile = pkgs.buildEnv {
    name = "llama-cuda-profile";
    paths = [
      setenv
      wrapped-llama
      cuda-toolkit
      nvidia
      nvidia.bin
    ];
  };

in
{
  inherit
    profile
    setenv
    wrapped-llama
    llama-cuda
    cuda-toolkit
    nvidia
    ;
}

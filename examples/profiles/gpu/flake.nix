{
  description = "llama.cpp CUDA profile with matching NVIDIA userspace libraries; optional user-level profile, not part of any system image";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";

      pkgs = import nixpkgs {
        inherit system;
        config = {
          allowUnfree = true;
          cudaSupport = true;
          allowUnfreePredicate = pkg: true;
        };
      };
      gpuProfile = import ./profile.nix { inherit pkgs; llama-cpp = pkgs.llama-cpp; };
    in
    {
      packages.${system} = {
        default = gpuProfile.profile;
        opengl-driver = gpuProfile.opengl-driver;
      };
    };
}

{
  description = "InitOS example NixOS root configuration (optional reference)";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
    in
    {
      nixosConfigurations.initos = nixpkgs.lib.nixosSystem {
        inherit system;
        modules = [
          ./etc/nixos/configuration.nix
          { system.copySystemConfiguration = nixpkgs.lib.mkForce false; }
        ];
      };

      packages.${system} = rec {
        nixos-root = self.nixosConfigurations.initos.config.system.build.toplevel;
        root-tools = import ./profiles/root { pkgs = nixpkgs.legacyPackages.${system}; };
        default = nixos-root;
      };
    };
}

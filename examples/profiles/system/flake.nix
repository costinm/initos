{
  description = "Optional system user tools bundle consuming the InitOS flake";

  inputs = {
    initos.url = "github:costinm/initos";
    nixpkgs.follows = "initos/nixpkgs";
  };

  outputs = { self, initos, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
      initosPkgs = initos.packages.${system};
      sshMesh = initosPkgs.sshMesh or initos.initosDeps.${system}.ssh-mesh.packages.${system}.default;
    in
    {
      packages.${system} = rec {
        initos-system-user = import ./default.nix {
          inherit pkgs sshMesh;
          initos = initosPkgs.initos;
          dmeshPkg = initosPkgs.dmeshPkg;
        };
        default = initos-system-user;
      };
    };
}

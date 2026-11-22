{
  description = "InitOS user-level app profiles (never part of a system image)";

  # NOTE on pinning: this flake tracks nixpkgs-unstable on its OWN lock,
  # deliberately separate from the system's pinned nixpkgs (root
  # flake.lock). App profiles must never be linked against the system
  # PAM/glibc (the swaylock incident, docs/TODO.md) - they run fully
  # under nix-ld as per-user installs. Anything that DOES touch system
  # state (lock screens, setuid helpers) belongs in the base config's
  # ui package group instead, in the single system closure (swaylock
  # incident 2026-11-04: examples/base/configuration.nix).
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs {
        inherit system;
        config.allowUnfree = true;
      };
    in
    {
      packages.${system} = {
        # Browsers are by policy NEVER in an InitOS system image (chrome
        # ~1.6 GB closure incl. its own TTS backend; firefox ~900 MB).
        # Golden path - build on the build host, push, install per-user;
        # hosts never build:
        #   paths=$(nix build --no-link --print-out-paths \
        #     'path:/ws/initos/examples/profiles#browser' \
        #     'path:/ws/initos/examples/profiles#firefox')
        #   sidecar/bin/setup-nixos push host17 $paths
        #   ssh host17 "nix profile install '<store-path>'"   # per app, as the user
        browser = import ./browser.nix { inherit pkgs; };
        firefox = pkgs.firefox;
        # Optional tool for the user running the UI, not a system package.
        way-secure = pkgs.way-secure or (pkgs.callPackage ./way-secure.nix { });
      };
    };
}

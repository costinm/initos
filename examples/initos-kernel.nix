{ lib, pkgs, ... }:

let
  kernel = let
    configfile = pkgs.writeText "initos-kernel-stub-config" ''
      CONFIG_BINFMT_ELF=y
      CONFIG_ARCH_MMAP_RND_BITS_MAX=32
      CONFIG_ARCH_MMAP_RND_COMPAT_BITS_MAX=16
    '';
    drv = pkgs.runCommand "initos-kernel-stub" { } ''
      mkdir -p $out
      touch $out/bzImage
    '';
  in drv // {
    pname = "initos-kernel-stub";
    version = "0";
    modDirVersion = "0";
    features = [ ];
    inherit configfile;
    target = "bzImage";
    isXen = false;
    buildDTBs = false;
    commonMakeFlags = [ ];
    configs = { common = { }; hardened = { }; };
    kernelAtLeast = _: true;
    override = _: kernel;
    overrideAttrs = _: kernel;
  };
in
{
  boot.kernelPackages = lib.mkForce (pkgs.linuxPackagesFor kernel);
  system.requiredKernelConfig = lib.mkForce [ ];
  system.modulesTree = lib.mkForce [ ];
  hardware.firmware = lib.mkForce [ ];

  nixpkgs.overlays = [
    (final: prev: {
      aggregateModules = modules:
        if modules == [ ] then
          final.runCommand "initos-empty-modules-tree" { } "mkdir -p $out"
          // { override = _: final.runCommand "initos-empty-modules-tree" { } "mkdir -p $out"; }
        else prev.aggregateModules modules;
    })
  ];
}

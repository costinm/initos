{ pkgs }:

pkgs.buildEnv {
  name = "initos-root-tools";
  paths = with pkgs; [
    efibootmgr
    efitools
    iw
    pciutils
  ];
}

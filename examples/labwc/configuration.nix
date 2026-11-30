{ lib, pkgs, ... }:

{
  nix.settings.experimental-features = [ "nix-command" "flakes" ];
  nix.gc.automatic = false;
  system.autoUpgrade.enable = false;

  boot.loader.systemd-boot.enable = lib.mkForce false;
  boot.loader.grub.enable = lib.mkForce false;
  boot.loader.efi.canTouchEfiVariables = lib.mkForce false;
  boot.initrd.enable = lib.mkForce false;
  fileSystems = lib.mkForce { "/" = { device = "none"; fsType = "tmpfs"; }; };
  swapDevices = lib.mkDefault [ ];

  networking.networkmanager.enable = true;
  networking.networkmanager.wifi.powersave = false;
  services.logind.settings.Login.HandleLidSwitch = "ignore";
  services.libinput.enable = true;
  programs.labwc.enable = true;
  services.seatd.enable = true;
  xdg.portal = {
    enable = true;
    wlr.enable = true;
    extraPortals = [ pkgs.xdg-desktop-portal-wlr ];
  };

  users.users.system = {
    isNormalUser = true;
    uid = 1000;
    extraGroups = [ "wheel" "networkmanager" "seat" "video" "audio" "input" "render" ];
    packages = [ pkgs.tree ];
  };

  environment.systemPackages = with pkgs; [ tmux foot mc fuzzel waybar openssh vim wget curl ];
  services.openssh.enable = true;
  system.stateVersion = "26.05";
}

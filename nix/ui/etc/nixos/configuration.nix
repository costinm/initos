# Edit this configuration file to define what should be installed on
# your system. Help is available in the configuration.nix(5) man page, on
# https://search.nixos.org/options and in the NixOS manual (`nixos-help`).

# Use 'nixos-rebuild build --option substitute false --option binary-caches=""' in recovery 

{ config, lib, pkgs, ... }:

let
  # ssh-mesh module: mesh-init supervisor plus the ssh-mesh SSH/HTTP server.
  # The server runs as a child supervised by mesh-init, not as a systemd unit;
  # its configuration is seeded on first start from the packaged defaults.
  # Must match the ssh-mesh input in the top-level flake.nix.
  sshMesh = builtins.getFlake "github:costinm/ssh-mesh";
  # Build-side composefs tool: turns a Nix store closure into a composefs
  # image and /z/composefs object store.
  nixComposefs = (builtins.getFlake "github:costinm/nix-composefs").packages.${pkgs.system}.nixComposefs;
  # Packaged target-side upgrade tool; transferred with the system closure so
  # the activation step runs the version matching this configuration. The
  # <initos> search path must be provided by the caller (configure-nixos sets
  # it to the repository root).
  initos-upgrade = pkgs.callPackage <initos/nix/initos-upgrade.nix> { };
in
{
  #imports =
  #  [ # Include the results of the hardware scan.
  #    ./hardware-configuration.nix
  #  ];
  nix.settings.experimental-features = [
    "nix-command"
    "flakes"
    "git-hashing"
    "ca-derivations"
  ];
  nixpkgs.config.allowUnfree = true;

  #This breaks getty and other things - not the right approach
  boot.isContainer = false;

  imports = [ sshMesh.nixosModules.mesh-init ];

  fileSystems."/" = {
    device = "none";
    fsType = "tmpfs";
    #options = [ "size=1M" ];  
  } ;
  swapDevices = [];
 
  #boot.specialFileSystems = false;
  systemd.mounts = [];
  systemd.automounts = [];
  # Doesn't exist - systemd.debug-shell.enable = true;

  boot.loader.systemd-boot.enable = false;
  boot.loader.grub.enable = false;
  boot.loader.efi.canTouchEfiVariables = false;
  boot.initrd.enable = false;

  # Use latest kernel.
  boot.kernelPackages = pkgs.linuxPackages_latest;

  boot.enableContainers = true;
  # Rendered by `scripts/configure-nixos` on the build machine.
  networking.hostName = "$INITOS_HOSTNAME";

  systemd.tpm2.enable = false;
  boot.initrd.systemd.tpm2.enable = false;
 
  nix.settings.trusted-users = [ "root" "system" ];
  
  services.logind.settings.Login = {
     HandleLidSwitch = "ignore";
  };

  # Configure network connections interactively with nmcli or nmtui.
  networking.networkmanager.enable = false;
  
  #systemd.services.xdebug-shell = {
  #  wantedBy = [ "multi-user.target" ];
  #  serviceConfig = {
  #    ExecStart = "${pkgs.bash}/bin/bash";
  #    Restart = "always";
  #    StandardInput = "tty";
  #    TTYPath = "/dev/tty8";
  #    TTYReset = "true";
  #    TTYVHangup = "true";
  #  };
  #};

  # Set your time zone.
  # time.timeZone = "Europe/Amsterdam";

  # Configure network proxy if necessary
  # networking.proxy.default = "http://user:password@proxy:port/";
  # networking.proxy.noProxy = "127.0.0.1,localhost,internal.domain";

  # Select internationalisation properties.
  # i18n.defaultLocale = "en_US.UTF-8";
  # console = {
  #   font = "Lat2-Terminus16";
  #   keyMap = "us";
  #   useXkbConfig = true; # use xkb.options in tty.
  # };

  # Enable CUPS to print documents.
  # services.printing.enable = true;

  # Enable sound.
  # services.pulseaudio.enable = true;
  # OR
   services.pipewire = {
     enable = false;
  #   pulse.enable = true;
   };

  # Enable touchpad support (enabled default in most desktopManager).
  services.libinput.enable = true;

  # Define a user account. Don't forget to set a password with ‘passwd’.
  users.users.system = {
     isNormalUser = true;
     extraGroups = [ "wheel" "networkmanager" "video" "audio" ]; # Enable ‘sudo’ for the user.
     openssh.authorizedKeys.keys = [
      "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILKkZBAiTUDYeQNH2YWVBhY2ONSvD80akbrvDqmIiNyF build@devvm.h.webinf.info"
    ];

     packages = with pkgs; [
       tree
     ];
  };
  # Define app accounts.
  users.users.build = {
     isNormalUser = true;
     openssh.authorizedKeys.keys = [
      "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILKkZBAiTUDYeQNH2YWVBhY2ONSvD80akbrvDqmIiNyF build@devvm.h.webinf.info"
    ];
     packages = with pkgs; [
       tree
     ];
  };

  # System configs 
  system.autoUpgrade.enable = false;
  system.autoUpgrade.allowReboot = false;

  # This is the UI portion
  programs.labwc.enable = true;
  services.seatd.enable = true;

  systemd.defaultUnit = lib.mkForce "multi-user.target";

  xdg.portal = {
    enable = true;
    wlr.enable = true;
   extraPortals = [ pkgs.xdg-desktop-portal-wlr ];
  };
  # programs.firefox.enable = true;

  # List packages installed in system profile.
  # You can use https://search.nixos.org/ to find more packages (and options).
  environment.systemPackages = with pkgs; [
     tmux
     labwc
     foot
     mc
     fuzzel
     waybar
     openssh
     vim # Do not forget to add an editor to edit configuration.nix! The Nano editor is also installed by default.
     wget
     curl
     git
     composefs
     nixComposefs
     fsverity-utils
     jq
     skopeo
     umoci
     sshMesh.packages.${pkgs.system}.ssh-mesh
     initos-upgrade

     # Useful for debug
     net-tools
     lsof
     lnav # log navigator, sql
     fblog # structured log viewer

     # Not strictly required, but good to have a local web server
     #caddy
   ];

  systemd.services.initos-rc-local = {
    description = "InitOS local startup hook";
    wantedBy = [ "multi-user.target" ];
    after = [ "local-fs.target" ];
    unitConfig.ConditionPathExists = "/z/c/initos/rc.local";
    serviceConfig = {
      Type = "oneshot";
      ExecStart = "${pkgs.bash}/bin/bash /z/c/initos/rc.local";
    };
  };

  # Some programs need SUID wrappers, can be configured further or are
  # started in user sessions.
  # programs.mtr.enable = true;
  # programs.gnupg.agent = {
  #   enable = true;
  #   enableSSHSupport = true;
  # };

  # List services that you want to enable:

  # Enable the OpenSSH daemon.
  services.openssh = {
      enable = true;
      settings = {
       PasswordAuthentication = true;
       PermitRootLogin = "yes";
     };
   };

  # mesh-init supervises the ssh-mesh service (SSH on 15022, HTTP on 8080).
  # Service configuration lives in /home/system/etc/mesh-init and is seeded
  # from /opt/ssh-mesh/share/mesh-init/defaults on first start; the module
  # never rewrites operator-edited files there.
  services.mesh-init = {
    enable = true;
    package = sshMesh.packages.${pkgs.system}.ssh-mesh;
    authorizedKeys = [
      "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILKkZBAiTUDYeQNH2YWVBhY2ONSvD80akbrvDqmIiNyF build@devvm.h.webinf.info"
    ];
  };

  

  # Open ports in the firewall.
  # networking.firewall.allowedTCPPorts = [ ... ];
  # networking.firewall.allowedUDPPorts = [ ... ];
  # Or disable the firewall altogether.
  networking.firewall.enable = false;

  # Copy the NixOS configuration file and link it from the resulting system
  # (/run/current-system/configuration.nix). This is useful in case you
  # accidentally delete configuration.nix.
  system.copySystemConfiguration = true;

  # This option defines the first version of NixOS you have installed on this particular machine,
  # and is used to maintain compatibility with application data (e.g. databases) created on older NixOS versions.
  #
  # Most users should NEVER change this value after the initial install, for any reason,
  # even if you've upgraded your system to a new NixOS release.
  #
  # This value does NOT affect the Nixpkgs version your packages and OS are pulled from,
  # so changing it will NOT upgrade your system - see https://nixos.org/manual/nixos/stable/#sec-upgrading for how
  # to actually do that.
  #
  # This value being lower than the current NixOS release does NOT mean your system is
  # out of date, out of support, or vulnerable.
  #
  # Do NOT change this value unless you have manually inspected all the changes it would make to your configuration,
  # and migrated your data accordingly.
  #
  # For more information, see `man configuration.nix` or https://nixos.org/manual/nixos/stable/options#opt-system.stateVersion .
  system.stateVersion = "26.05"; # Did you read the comment?

}

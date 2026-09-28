# Shared InitOS NixOS configuration for all host variants.
#
# Not importing the hardware config - this is hardware independent, initos
# handles hardware. Host variants (examples/ui, examples/server) import this file with:
#
#   - hostname: rendered by `sidecar/bin/setup-nixos`, which replaces
#     $INITOS_HOSTNAME in the variant file before it imports this base;
#   - ui: enable the labwc/seatd desktop stack and UI packages;
#   - extraPackages: a pkgs -> list function with variant-specific packages;
#   - extraUsers: list of extra normal user account names.

{ hostname, ui ? false, extraPackages ? _pkgs: [ ], extraUsers ? [ ] }:

{ config, lib, pkgs, ... }:

let
  # Repository root, via the <initos> search path provided by the caller
  # (sidecar/bin/setup-nixos sets it to the repository root).
  initosRepo = <initos>;
  # ssh-mesh module: mesh-init supervisor plus the ssh-mesh SSH/HTTP server.
  # The server runs as a child supervised by mesh-init, not as a systemd unit;
  # its configuration is seeded on first start from the packaged defaults.
  # Must match the ssh-mesh input in the top-level flake.nix.
  sshMesh = builtins.getFlake "github:costinm/ssh-mesh";
  # DMesh device-mesh host binaries (lmesh, lmesh-wifi, mesh-tun,
  # dmesh-cli, dmeshtui) and the NAN-capable wpa_supplicant used by
  # lmesh-wifi. Services are supervised by mesh-init at runtime.
  dmesh = builtins.getFlake "github:costinm/dmesh";
  dmeshPackages = dmesh.packages.${pkgs.system};
  # Build-side composefs tool: turns a Nix store closure into a composefs
  # image and /z/composefs object store.
  nixComposefs = (builtins.getFlake "github:costinm/nix-composefs").packages.${pkgs.system}.nixComposefs;
  # The full sidecar/bin toolset (recovery init scripts, sign.sh,
  # setup-nixos, firmware OCI tooling, the initos-upgrade tool), copied
  # as-is exactly like the InitOS rootfs staging in scripts/build.sh.
  # Exposed at /opt/initos by the initos-opt activation script, never in the
  # system PATH: operational scripts stay out of /run/current-system/sw/bin,
  # and the scripts expect the InitOS layout (/opt/busybox, /opt/initos/bin).
  # '#!/usr/bin/env ...' scripts are patched to store interpreters so they
  # work regardless of PATH; '#!/opt/busybox/bin/...' recovery scripts keep
  # their shebangs and use the /opt/busybox link from the active system.
  # initos-upgrade is wrapped with the PATH of the tools it needs (configure
  # runs it via the closure-side path, which becomes /opt/initos/bin).
  # The example configurations ship in the package too, at
  # /opt/initos/examples.
  initos-sidecar = pkgs.runCommand "initos-sidecar"
    {
      nativeBuildInputs = with pkgs; [ bash python3 makeWrapper ];
    }
    ''
      mkdir -p $out/bin
      for f in ${initosRepo}/sidecar/bin/*; do
        install -m0755 "$f" $out/bin/$(basename "$f")
      done
      cp -r ${initosRepo}/examples $out/examples
      for f in $out/bin/*; do
        if head -n 1 "$f" | grep -q '^#!/usr/bin/env'; then
          patchShebangs "$f"
        fi
      done
      wrapProgram $out/bin/initos-upgrade \
        --prefix PATH : ${pkgs.lib.makeBinPath (with pkgs; [
          nix
          coreutils
          gnugrep
          gnused
          findutils
          efibootmgr
          systemd
        ])}
    '';
  # Static busybox with the full applet set, laid out exactly like the InitOS
  # rootfs staging (scripts/build.sh): /bin/busybox plus one link per applet.
  # Exposed at /opt/busybox by the initos-opt activation script.
  initos-busybox = pkgs.runCommand "initos-busybox" { }
    ''
      mkdir -p $out/bin
      install -m0755 ${pkgs.pkgsStatic.busybox}/bin/busybox $out/bin/busybox
      for applet in $($out/bin/busybox --list); do
        [ "$applet" = busybox ] && continue
        ln -sf busybox $out/bin/"$applet"
      done
    '';
in
{
  # InitOS runtime layout: the active system exposes /opt/busybox,
  # /opt/initos and /opt/ssh-mesh, with links to the actual Nix packages.
  # sidecar/bin scripts (initos-init, initos-initrd, setup-initos-host) and
  # the mesh services hardcode these paths. /opt/ssh-mesh itself is
  # maintained by the mesh-init module's activation script.
  system.activationScripts.initos-opt = lib.stringAfter [ "users" ] ''
    mkdir -p /opt
    # Fixed locations owned by the active system. If a previous runtime
    # layout (erofs slot, setup-initos-host install) left a real directory
    # there, move it aside instead of linking inside it.
    for o in busybox initos; do
      if [ -d "/opt/$o" ] && [ ! -L "/opt/$o" ]; then
        if [ -d "/opt/.pre-nix-$o" ]; then
          rm -rf "/opt/.pre-nix-$o"
        fi
        mv "/opt/$o" "/opt/.pre-nix-$o"
      fi
    done
    ln -sfn ${initos-busybox} /opt/busybox
    ln -sfn ${initos-sidecar} /opt/initos
  '';
  nix.settings.experimental-features = [
    "nix-command"
    "flakes"
    "git-hashing"
    "ca-derivations"
  ];
  nixpkgs.config.allowUnfree = true;
  nix.settings.trusted-users = [ "root" "system" ];

  # Setting to true breaks getty and other things - not the right approach for hosts
  boot.isContainer = false;

  imports = [ sshMesh.nixosModules.mesh-init ];

  fileSystems."/" = {
    device = "none";
    fsType = "tmpfs";
  };
  swapDevices = [ ];

  boot.loader.systemd-boot.enable = false;
  boot.loader.grub.enable = false;
  boot.loader.efi.canTouchEfiVariables = false;
  boot.initrd.enable = false;
  boot.initrd.systemd.tpm2.enable = false;

  # Use latest kernel.
  boot.kernelPackages = pkgs.linuxPackages_latest;

  boot.enableContainers = true;

  # Rendered by `sidecar/bin/setup-nixos` on the build machine.
  networking.hostName = hostname;

  # Open ports in the firewall.
  # networking.firewall.allowedTCPPorts = [ ... ];
  # networking.firewall.allowedUDPPorts = [ ... ];
  # Or disable the firewall altogether.
  networking.firewall.enable = false;
  # Configure network connections interactively with nmcli or nmtui.
  networking.networkmanager.enable = false;

  systemd.mounts = [ ];
  systemd.automounts = [ ];
  systemd.services.systemd-remount-fs.enable = false;

  systemd.tpm2.enable = false;

  systemd.defaultUnit = lib.mkForce "multi-user.target";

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

  services.logind.settings.Login = {
    HandleLidSwitch = "ignore";
  };

  # Opens a debug shell on tty8 - use if normal login fails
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
  # services.pipewire = {
  #   enable = true;
  #   pulse.enable = true;
  # };

  # Enable touchpad support (enabled default in most desktopManager).
  services.libinput.enable = true;

  # Define a user account. Don't forget to set a password with ‘passwd’.
  # Variant variants (net, llama, ...) come from the extraUsers parameter -
  # everything must stay in this single users.users definition.
  users.users = lib.mkMerge ([
    {
      system = {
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
      build.isNormalUser = true;
      net.isNormalUser = true;
    }
  ] ++ map (name: { ${name}.isNormalUser = true; }) extraUsers);

  programs.nix-ld.enable = true;

  # System configs
  system.autoUpgrade.enable = false;
  system.autoUpgrade.allowReboot = false;
  # Copy the NixOS configuration file and link it from the resulting system
  # (/run/current-system/configuration.nix). This is useful in case you
  # accidentally delete configuration.nix.
  system.copySystemConfiguration = true;
  system.stateVersion = "26.05"; # Did you read the comment?

  # List packages installed in system profile.
  # You can use https://search.nixos.org/ to find more packages (and options).
  environment.systemPackages = with pkgs; [
    # Common
    tmux
    mc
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
    podman

    sshMesh.packages.${pkgs.system}.ssh-mesh
    dmeshPackages.dmesh
    dmeshPackages.wpa-supplicant-nan

    # Useful for debug
    net-tools
    lsof
    lnav # log navigator, sql
    fblog # structured log viewer

    # Extra packages
    wpa_supplicant
    tcpdump
    smartmontools
    ripgrep
    nmap
    ndisc6
    iw
    ipmitool
    efitools
    dmidecode
    dhcpcd

    # Not strictly required, but good to have a local web server
    #caddy
  ] ++ extraPackages pkgs;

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

  # UI hosts: labwc/wayland session. Server hosts keep the portal disabled.

  programs.labwc.enable = ui;
  services.seatd.enable = ui;
  xdg.portal = {
    enable = ui;
    wlr.enable = lib.mkIf ui true;
    extraPortals = lib.mkIf ui [ pkgs.xdg-desktop-portal-wlr ];
  };

  # Server hosts: no UI stack, polkit explicitly off.
  security.polkit.enable = lib.mkIf (!ui) false;
}

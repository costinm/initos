# Shared InitOS NixOS root; provision hostname and SSH keys per host.
# Edit accounts here; install desktop/apps from remote-unlock (#hostui).
# Local init/rc.local hooks: /z/c/home/system/etc.

{ config, lib, pkgs, ... }:

let
  desktopGroups = [ "video" "audio" "input" "render" ];
  # InitOS supplies the kernel. Keep this stub and its x86-64 ASLR limits;
  # use `uname -r`, not the stub version, for runtime kernel identification.
  initosKernelStub = let
    stubConfig = pkgs.writeText "initos-kernel-stub-config" ''
      CONFIG_BINFMT_ELF=y
      CONFIG_ARCH_MMAP_RND_BITS_MAX=32
      CONFIG_ARCH_MMAP_RND_COMPAT_BITS_MAX=16
    '';
    stubDrv = pkgs.runCommand "initos-kernel-stub" { } ''
      mkdir -p $out
      touch $out/bzImage
    '';
  in stubDrv // {
    pname = "initos-kernel-stub";
    version = "0";
    modDirVersion = "0";
    features = [ ];
    configfile = stubConfig;
    target = "bzImage";
    isXen = false;
    buildDTBs = false;
    commonMakeFlags = [ ];
    configs = { common = { }; hardened = { }; };
    kernelAtLeast = _: true;
    override = _: initosKernelStub;
    overrideAttrs = _: initosKernelStub;
  };
in
{
  nix.settings.experimental-features = [
    "nix-command"
    "flakes"
    "git-hashing"
    "ca-derivations"
  ];
  # Bound Nix memory use on small, swapless hosts.
  systemd.services.nix-daemon.serviceConfig.MemoryMax = "1G";
  nixpkgs.config.allowUnfree = true;
  nix.settings.trusted-users = [ "root" "system" ];

  # This is a host root, not a NixOS container.
  boot.isContainer = false;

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

  # Kernel, modules and firmware must come from the boot slot.
  boot.kernelPackages = lib.mkForce (pkgs.linuxPackagesFor initosKernelStub);
  system.requiredKernelConfig = lib.mkForce [ ];

  # Do not create a root-local modules index: it shadows the slot's modules.
  nixpkgs.overlays = [
    (final: prev: {
      aggregateModules = modules:
        if modules == [ ] then
          final.runCommand "initos-empty-modules-tree" { } "mkdir -p $out"
          // {
            override = _: final.runCommand "initos-empty-modules-tree" { } "mkdir -p $out";
          }
        else prev.aggregateModules modules;
    })
  ];
  system.modulesTree = lib.mkForce [ ];
  hardware.firmware = lib.mkForce [ ];

  boot.enableContainers = true;

  # Leave the installer/boot hostname unchanged instead of baking in a host.
  networking.hostName = "";

  networking.firewall.enable = false;
  # NetworkManager is opt-in; manual Wi-Fi tools are installed below.
  networking.networkmanager.enable = false;

  systemd.mounts = [ ];
  systemd.automounts = [ ];
  systemd.services.systemd-remount-fs.enable = false;

  systemd.tpm2.enable = false;

  systemd.defaultUnit = lib.mkForce "multi-user.target";

  # Desktop packages belong in remote-unlock (#hostui), not every host root.
  services.graphical-desktop.enable = lib.mkForce false;
  # Keep NixOS's /run/opengl-driver integration for opt-in user UI profiles.
  hardware.graphics.enable = true;
  # Avoid dbus-broker's extra stock-systemd dependency.
  services.dbus.implementation = "dbus";
  # The host owns /opt/ui. Load only the BlueZ policy when the UI is installed;
  # mesh-init, not D-Bus activation, starts the optional daemon.
  services.dbus.packages = [
    (pkgs.writeTextDir "share/dbus-1/system.d/initos-bluez-ui.conf" ''
      <busconfig>
        <include ignore_missing="yes">/opt/ui/share/dbus-1/system.d/bluetooth.conf</include>
      </busconfig>
    '')
  ];

  # The verified boot slot supplies the service; the NixOS image enables it.
  systemd.packages = [
    (pkgs.runCommand "initos-mesh-unit-link" { } ''
      mkdir -p "$out/lib/systemd/system"
      ln -s /mnt/initos/opt/initos/lib/systemd/system/mesh-init.service \
        "$out/lib/systemd/system/mesh-init.service"
    '')
  ];
  systemd.units."mesh-init.service" = {
    wantedBy = [ "sysinit.target" ];
    overrideStrategy = "asDropin";
    # Keep operator units in shared STATE and retain the slot's signed fallback.
    text = lib.generators.toINI { } {
      Service = {
        # Use mesh-init's owner-home default even on roots with a stale
        # MESH_INIT_DIR setting from earlier generations.
        UnsetEnvironment = "MESH_INIT_DIR";
        ExecStartPre = pkgs.writeShellScript "initos-owner-runtime" ''
          set -eu
          dir=/run/user/1000
          if ${pkgs.util-linux}/bin/mountpoint -q "$dir"; then exit 0; fi
          ${pkgs.coreutils}/bin/mkdir -p "$dir"
          # A live upgrade must not hide sockets in a runtime already in use.
          if [ -L "$dir" ] || [ -n "$(${pkgs.coreutils}/bin/ls -A "$dir")" ]; then
            echo "Leaving existing owner runtime $dir in place until reboot" >&2
            exit 0
          fi
          ${pkgs.util-linux}/bin/mount -t tmpfs \
            -o nosuid,nodev,mode=0700,uid=1000,gid=1000,size=10% tmpfs "$dir"
        '';
      };
      Unit.AssertPathExists = "";
    };
  };

  services.logind.settings.Login = {
    HandleLidSwitch = "ignore";
  };
  # Resource limits belong to systemd's manager, not logind's [Login].
  systemd.settings.Manager.DefaultLimitNOFILE = "524288:1048576";

  # Fresh-image identities; never use activation to migrate live ownership.
  # Distro service groups retain NixOS's IDs.
  users.groups = {
    ssh-mesh.gid = 150;
    system.gid = 1000;
    ui.gid = 1001;
    build.gid = 1005;
    net.gid = 1006;
    llama.gid = 1007;
    browser.gid = 1008;
    dev.gid = 1009;
    wayland-apps = { };
  };
  # Provision passwords and authorized keys separately.
  users.users = {
      # The signed ssh-mesh manifest drops privileges to this fixed identity.
      ssh-mesh = {
        isSystemUser = true;
        uid = 150;
        group = "ssh-mesh";
        home = "/home/ssh-mesh";
        createHome = true;
      };
      system = {
        isNormalUser = true;
        # Pin the account targeted by the console unit's --user 1000.
        uid = 1000;
        group = "system";
        # Keep the early runtime mount available across SSH/console logouts.
        linger = true;
        # Unprivileged labwc uses direct DRM/input access, not seatd.
        extraGroups = [ "wheel" "networkmanager" ] ++ desktopGroups;

        packages = with pkgs; [
          tree
        ];
      };
      # Optional desktop identity; system remains the main/console account.
      ui = {
        isNormalUser = true;
        uid = 1001;
        group = "ui";
        home = "/home/ui";
        createHome = true;
        extraGroups = desktopGroups;
      };
      # These homes come from STATE; activation must not take ownership of them.
      build = { isNormalUser = true; uid = 1005; group = "build"; createHome = false; };
      net = { isNormalUser = true; uid = 1006; group = "net"; createHome = false; };
      llama = { isNormalUser = true; uid = 1007; group = "llama"; createHome = false; };
      browser = { isNormalUser = true; uid = 1008; group = "browser"; shell = pkgs.shadow + "/bin/nologin"; };
      dev = { isNormalUser = true; uid = 1009; group = "dev"; };
  };

  programs.nix-ld = {
    enable = true;
    # Replace defaults to reuse NixOS's systemd instead of adding a second copy.
    libraries = lib.mkForce (with pkgs; [
      zlib
      zstd
      stdenv.cc.cc
      curl
      openssl
      attr
      libssh
      bzip2
      libxml2
      acl
      libsodium
      util-linux
      xz
      # Libraries for foreign desktop binaries; reuse NixOS's libudev.
      config.systemd.package
      glib gtk3 gdk-pixbuf pango cairo harfbuzz fribidi atk
      at-spi2-atk at-spi2-core
      nss nspr
      alsa-lib pulseaudio
      cups
      dbus dbus-glib
      expat
      fontconfig freetype
      libxkbcommon
      mesa libgbm libdrm
      xorg.libX11 xorg.libXcomposite xorg.libXdamage xorg.libXext
      xorg.libXfixes xorg.libXrandr xorg.libxcb xorg.libXcursor xorg.libXi
      wayland
      libnotify
      pipewire
    ]);
  };
  systemd.tmpfiles.rules = [
    "d /run/mesh 0755 root root -"
    "d /home/ssh-mesh/.ssh 0750 ssh-mesh ssh-mesh -"
    "L /home/ssh-mesh/.ssh/authorized_keys - - - - /etc/ssh/authorized_keys.d/ssh-mesh"
    "d /home/ssh-mesh/etc 0750 ssh-mesh ssh-mesh -"
    "d /home/ssh-mesh/run/ssh-mesh/mux 0750 ssh-mesh ssh-mesh -"
    "d /home/ssh-mesh/logs 0750 ssh-mesh ssh-mesh -"
    "d /home/lmesh/log 0755 root root -"
    # Keep scripts and operator commands linked to the verified slot.
    "L /opt/initos - - - - /mnt/initos/opt/initos"
    "L /opt/busybox - - - - /mnt/initos/opt/busybox"
    "L /opt/ssh-mesh - - - - /mnt/initos/opt/ssh-mesh"
    "L /opt/dmesh - - - - /mnt/initos/opt/dmesh"
    # Foreign LSB loader alias; create the parent before the link.
    "d /lib64 0755 root root -"
    "L+ /lib64/ld-linux-x86-64.so.1 - - - - ${pkgs.nix-ld}/libexec/nix-ld"
    # FHS aliases for foreign binaries and desktop files.
    "d /usr 0755 root root -"
    "L+ /usr/bin - - - - /run/current-system/sw/bin"
    "L+ /usr/lib - - - - /run/current-system/sw/share/nix-ld/lib"
  ];

  system.autoUpgrade.enable = false;
  system.autoUpgrade.allowReboot = false;
  # Retain a copy at /run/current-system/configuration.nix.
  system.copySystemConfiguration = true;
  system.stateVersion = "26.05"; # Do not bump merely to upgrade nixpkgs.

  # Expose slot tools to shells, after distro commands.
  environment.shellInit = ''
    export PATH="$PATH:/opt/initos/bin:/opt/ssh-mesh/bin:/opt/dmesh/bin"
  '';

  # Host tools; desktop/apps live in remote-unlock (#hostui).
  environment.systemPackages = with pkgs; [
    # Common
    tmux
    mc
    openssh
    vim
    wget
    curl
    git
    # nix-composefs, cfsctl (also mkcomposefs), composefs-info and
    # mount.composefs come from the signed slot, as does the mesh runtime.
    fsverity-utils
    jq

    skopeo
    umoci
    podman
    # CAS transport.
    oras

    # Useful for debug
    net-tools
    lsof
    lnav # log navigator, sql
    fblog # structured log viewer

    # Extra packages
    wpa_supplicant # Stock manual Wi-Fi tools; no wireless service enabled.
    tcpdump
    smartmontools
    ripgrep
    nmap
    ndisc6
    iw
    ipmitool
    efitools
    efibootmgr
    dmidecode
    dhcpcd
    ifupdown-ng
    kmod
  ];

  services.openssh = {
    enable = true;
    settings = {
      PasswordAuthentication = true;
      PermitRootLogin = "yes";
    };
  };

  # The profile's unprivileged compositor/locker needs no seatd or PAM module.
  services.seatd.enable = false;
  security.polkit.enable = false;
}

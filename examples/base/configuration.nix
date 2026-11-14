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
  # One flake handle for the repo and its pinned dependencies: ssh-mesh
  # (mesh-init module + server), dmesh (lmesh, wpa-supplicant-nan),
  # nix-composefs, and the initos stage-2 verifier all resolve through
  # THIS repo's flake.lock (initosDeps, see flake.nix). Moving any of
  # them to head is exactly `nix flake update <name>` - no literal revs
  # here that could drift from the lock.
  initosSelf = builtins.getFlake ("git+file://" + toString initosRepo);
  # NOTE: literal x86_64-linux, NOT pkgs.system. The mesh-init import below
  # is forced by filterModules BEFORE module arguments (pkgs) exist; going
  # through pkgs here would query _module.args -> require config -> infinite
  # recursion. The repo's flake is x86_64-only anyway.
  initosDeps = initosSelf.initosDeps.x86_64-linux;
  sshMesh = initosDeps.ssh-mesh;
  dmesh = initosDeps.dmesh;
  dmeshPackages = dmesh.packages.${pkgs.system};
  nixComposefs = initosDeps.nix-composefs.packages.${pkgs.system}.nixComposefs;
  # Stage-2 verifier for slot payload images (nvidia bundle): `initos
  # mount_slot` checks the fs-verity digest against the UEFI db .sig.
  initosBin = initosSelf.packages.${pkgs.system}.initos;
  # cfsctl manages the composefs-rs repository format that nix-composefs
  # emits (objects/ + images/refs + gc) - same repo, native tools.
  # oci feature only; registry ops use skopeo (in systemPackages below).
  cfsctl = initosSelf.packages.${pkgs.system}.cfsctl;
  # Kernel stub for boot.kernelPackages (rootfs/kernel decoupling design).
  # The rootfs carries no kernel bytes and must not know the slot kernel's
  # identity at build time (the slot is upgraded independently; runtime
  # consumers use `uname -r`). So this stub has a constant version and a
  # config fragment only for the build-time ASLR grep in sysctl.nix - the
  # kernel clamps whatever it is told, and `features = [ ]` skips the
  # config assertions. Nothing kernel-shaped enters the closure.
  # sysctl.nix greps this fragment at BUILD time to generate the ASLR
  # entropy conf (see environment.etc below). 32/16 are the x86-64
  # ceilings: the value can never lower entropy below the kernel default
  # (the kernel REJECTS out-of-range writes with EINVAL rather than
  # clamping, and boots with max by default anyway).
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
    # linuxPackagesFor re-derives the kernel via .override (randstructSeed
    # etc.); the stub answers with itself.
    override = _: initosKernelStub;
    overrideAttrs = _: initosKernelStub;
  };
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
      # The package mirrors the source layout: sidecar/bin -> $out/bin,
      # sidecar/lib/systemd/system -> $out/lib/systemd/system (nixpkgs
      # convention for vendor units, consumed by systemd.packages).
      cp -r ${initosRepo}/sidecar/lib $out/lib
      for f in ${initosRepo}/sidecar/bin/*; do
        install -m0755 "$f" $out/bin/$(basename "$f")
      done
      # The verifier/mount_slot binary travels with the sidecar so
      # /opt/initos/bin/initos exists identically on NixOS and Debian.
      install -m0755 ${initosBin}/bin/initos $out/bin/initos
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
  # Small hosts (4-8 GB, no swap): keep the daemon from eating the box during
  # store operations. Delivery is batched (the batched delivery loop in sidecar/bin/setup-nixos); this
  # cap is the safety valve so a stray big import fails the daemon, not PID 1.
  systemd.services.nix-daemon.serviceConfig.MemoryMax = "1G";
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

  # The rootfs carries no kernel bytes: the running slot provides kernel,
  # modules and firmware (initrd binds them under /mnt). The stub in the
  # let block only satisfies NixOS toplevel plumbing.
  boot.kernelPackages = lib.mkForce (pkgs.linuxPackagesFor initosKernelStub);
  system.requiredKernelConfig = lib.mkForce [ ];

  # InitOS separates kernel from rootfs, so the closure carries no kernel
  # modules and no firmware of its own. The empty modulesTree must have no
  # lib/modules directory at all: kmod would otherwise trust that tree's
  # modules.dep first (an empty-but-indexed tree defeats lookup entirely).
  nixpkgs.overlays = [
    (final: prev: {
      aggregateModules = modules:
        if modules == [ ] then
          # stub derivations in this nixpkgs (runCommand included) lack
          # .override, which the modulesTree apply calls - supply it.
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

  # Runs /opt/initos/bin/rc.local-style host hook if the state dir
  # provides one (checked-in, machine-specific).
  # Replace the NixOS desktop-profile defaults (graphical-desktop) with an
  # explicit minimal set: that module pulls the accessibility speech stack
  # (speech-dispatcher -> espeak-ng -> mbrola-voices, ~700 MB) and font
  # bundles into every closure. UI hosts opt back into audio/graphics/
  # fonts in the optionals below; servers stay lean.
  services.graphical-desktop.enable = lib.mkForce false;
  # Plain dbus, not dbus-broker: dbus-broker build-references the stock
  # (unpatched) systemd derivation, which drags a second ~50 MB
  # systemd-262 into every closure. NixOS's own patched systemd is the
  # only one we want shipped.
  services.dbus.implementation = "dbus";
  # Instead of the desktop-profile module's implicit defaults, UI hosts opt
  # into exactly what the labwc session needs. NOT pipewire: the session's
  # labwc autostart runs the audio stack; enabling the module too gives two
  # pipewire instances fighting over the runtime dir (EMFILE flood).
  hardware.graphics.enable = lib.mkIf ui true;
  fonts.enableDefaultPackages = lib.mkIf ui true;

  # InitOS boot one-shots: the unit file is CHECKED IN under
  # sidecar/lib/systemd/system (mirroring the package layout this reads
  # through systemd.packages) and shipped by the sidecar package; nix here
  # is glue only - install units from the package and opt this one into
  # sysinit. The same tree travels inside the signed sidecar image
  # (mounted at /mnt/initos on every boot); Debian hosts symlink it into
  # /etc/systemd/system/sysinit.target.wants instead of copying, so the
  # bytes stay in the verified image. Non-systemd roots (openrc,
  # mesh-init) run the unit's script directly from initos-init's end_init.
  # All logic lives in sidecar/bin/initos-systemd-oneshot
  # (slot payload shadow + optional /z/c/initos/rc.local).
  systemd.packages = [ initos-sidecar ];
  systemd.services.initos-oneshot.wantedBy = [ "sysinit.target" ];

  services.logind.settings.Login = {
    HandleLidSwitch = "ignore";
    # The session default of 1024 fds is exhausted by a browser + portals +
    # waybar before lunch (chrome alone keeps ~30 open); EMFILE then shows
    # up as waybar/pipewire spam, not as a chrome error.
    DefaultLimitNOFILE = "524288:1048576";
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
        # input+seat replace the logind session ACLs on UI hosts (group seat
        # only exists when seatd runs, so both are ui-only).
        extraGroups = [ "wheel" "networkmanager" "video" "audio" ]
          ++ lib.optionals ui [ "input" "seat" ]; # Enable ‘sudo’ for the user.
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

  programs.nix-ld = {
    enable = true;
    # Default set includes stock `pkgs.systemd` as a "library" - that ships a
    # second, UNPATCHED systemd-262 next to the NixOS one in every closure
    # (the NixOS boot module patches the real one). Same list minus systemd -
  # and mkForce, because the module assigns its defaults with a plain
  # definition and list options APPEND on merge (without mkForce the
  # defaults, systemd included, concatenate right back in).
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
      # Electron/GTK runtime surface (Antigravity, VSCode, tarball apps):
      # nix-ld's flat /lib farm IS the "/usr/lib" those binaries expect.
      # libudev via the PATCHED systemd already in the closure (config.
      # systemd.package) - the farm symlinks it in, no second copy.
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
  # The NixOS module links the nix-ld shim only under the nixpkgs glibc
  # loader basename (/lib64/ld-linux-x86-64.so.2). Foreign LSB binaries -
  # .deb/.rpm extracts, vendor installers - hard-code the upstream name
  # /lib64/ld-linux-x86-64.so.1, which would ENOENT before nix-ld is ever
  # consulted. Alias it to the same shim.
  systemd.tmpfiles.rules = [
    # tmpfiles L+ does NOT create missing parents and /lib64 is not part of
    # the NixOS file hierarchy: the directory rule must precede the link or
    # the rule fails silently on first boot.
    "d /lib64 0755 root root -"
    "L+ /lib64/ld-linux-x86-64.so.1 - - - - ${pkgs.nix-ld}/libexec/nix-ld"
    # LSB path aliases for binaries that hard-code FHS locations
    # (chrome looks for /usr/lib helpers, desktop files carry
    # /usr/bin/env). /usr/lib -> the nix-ld library farm, /usr/bin -> the
    # system profile's bin - both symlinks, nothing is duplicated.
    "d /usr 0755 root root -"
    "L+ /usr/bin - - - - /run/current-system/sw/bin"
    "L+ /usr/lib - - - - /run/current-system/sw/share/nix-ld/lib"
  ];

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
    cfsctl
    fsverity-utils
    jq

    skopeo
    umoci
    podman
    # CAS over OCI: mirror/pull layout without containers-storage
    # (docs/oci-cas.md; also in hostRuntimeDeps and the signer image)
    oras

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
  ]
  ++ lib.optionals ui (with pkgs; [
    # Host UI stack, merged into the system closure (it used to be a separate
    # per-user `hostui` Nix profile). Everything here - and critically
    # swaylock - is built from the SAME nixpkgs as the system's
    # /etc/pam.d/swaylock (programs.labwc provides it) and the setuid
    # unix_chkpwd wrapper. That single-closure coupling is what guarantees a
    # matching glibc/linux-pam so swaylock's runtime dlopen of pam_unix.so
    # always succeeds and the screen can be unlocked. Splitting swaylock into
    # its own profile let its pin drift (glibc 2.42) from the system PAM
    # (glibc 2.44) -> pam_deny -> unlock was impossible (incident 2026-11-04).
    #
    # Compositor + session
    labwc foot waybar wofi fuzzel rofi alttab d-spy
    libinput libnotify font-awesome keyd kbd
    # Idle + lock. swaylock's PAM service comes from programs.labwc ->
    # wayland-session.nix (security.pam.services.swaylock); the binary must be
    # the system's so it matches that service.
    swaylock swayidle wlopm dunst mako
    # Wayland helpers
    wayland-utils wlr-randr wdisplays
    # Audio
    pipewire wireplumber rtkit
    # Portal + dbus + accessibility
    xdg-desktop-portal xdg-desktop-portal-wlr dbus dbus-glib nss atk at-spi2-atk
    # Bluetooth
    bluez blueman
    # Disk, firmware and host info tools
    efibootmgr e2tools wirelesstools ethtool gptfdisk hdparm
    dosfstools btrfs-progs erofs-utils e2fsprogs genext2fs
    pciutils usbutils i2c-tools sbsigntool
  ])
  ++ extraPackages pkgs;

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

  # UI hosts: the full desktop + swaylock stack is in environment.systemPackages
  # (lib.optionals ui) above, so swaylock and the PAM service below share one
  # nixpkgs closure. Server hosts (ui = false) get none of it and keep the
  # portal disabled.
  #
  # programs.labwc (wayland-session.nix) is what registers the swaylock PAM
  # service (/etc/pam.d/swaylock) and the setuid unix_chkpwd wrapper; the
  # matching swaylock BINARY is added to systemPackages above.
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

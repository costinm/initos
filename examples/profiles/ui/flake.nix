{
  description = "InitOS user-level app profiles (never part of a system image)";

  # NOTE on pinning: this flake tracks nixpkgs-unstable on its OWN lock,
  # deliberately separate from the system's pinned nixpkgs (root
  # flake.lock). App profiles must never be linked against the system
  # PAM/glibc. Nix apps use their
  # own closures; foreign binaries may use the host's nix-ld setup.
  # PAM lock screens and privileged helpers are NOT part of this profile.
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
  # Standalone, unprivileged locker; retain upstream's own pinned build inputs.
  inputs.remote-unlock.url = "github:costinm/remote-unlock/12a0d5030aeb332c597e3ba276b62ec82eb95d8a?dir=crates/lock-wayland";

  outputs = { self, nixpkgs, remote-unlock }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs {
        inherit system;
        config.allowUnfree = true;
      };
      chrome = import ./browser.nix { inherit pkgs; };
      waySecure = pkgs.way-secure or (pkgs.callPackage ./way-secure.nix { });
      lockWayland = remote-unlock.packages.${system}.default;
      fontDefaults = pkgs.writeText "hostui-font-defaults.conf" ''
        <?xml version="1.0"?>
        <!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
        <fontconfig>
          <!-- Drop Fontconfig's platform font directories before our store dirs. -->
          <reset-dirs/>
          <alias binding="strong"><family>monospace</family><prefer><family>Liberation Mono</family></prefer></alias>
          <alias binding="strong"><family>sans-serif</family><prefer><family>Liberation Sans</family></prefer></alias>
          <alias binding="strong"><family>serif</family><prefer><family>Liberation Serif</family></prefer></alias>
        </fontconfig>
      '';
      # Use the rules from the same pin as labwc/foot, never the host's /etc/fonts.
      fontsConf = pkgs.makeFontsConf {
        fontDirectories = [
          "${pkgs.liberation_ttf}/share/fonts"
          "${pkgs.font-awesome}/share/fonts"
        ];
        impureFontDirectories = [ ];
        includes = [ "${pkgs.fontconfig.out}/etc/fonts/conf.d" fontDefaults ];
      };
    in
    {
      packages.${system} = {
        # Browsers are by policy NEVER in an InitOS system image (chrome
        # ~1.6 GB closure incl. its own TTS backend; firefox ~900 MB).
        # Golden path - build on the build host, push, install per-user;
        # hosts never build:
        #   paths=$(nix build --no-link --print-out-paths \
        #     'path:/ws/initos/examples/profiles/ui#browser' \
        #     'path:/ws/initos/examples/profiles/ui#firefox')
        #   examples/bin/setup-nixos push host17 $paths
        #   ssh host17 "nix profile install '<store-path>'"   # per app, as the user
        # Explicit Google Chrome profile; browser remains a compatibility alias.
        inherit chrome;
        browser = chrome;
        firefox = pkgs.firefox;
        # Optional tool for the user running the UI, not a system package.
        way-secure = waySecure;
        lock-wayland = lockWayland;
        # Default /run/opengl-driver aggregation for Intel/Mesa hosts without
        # NixOS activation: Mesa (DRI, GBM, GLVND EGL, Vulkan ANV/HasVK),
        # VA-API (intel-media-driver + intel-vaapi-driver), Intel OpenCL /
        # Level Zero compute runtime, and the Level Zero loader.
        graphics-drivers = pkgs.symlinkJoin {
          name = "graphics-drivers";
          paths = with pkgs; [
            mesa
            intel-media-driver
            intel-vaapi-driver
            intel-compute-runtime
            level-zero
          ];
        };
        opengl-driver = pkgs.symlinkJoin {
          name = "initos-opengl-driver-intel";
          paths = with pkgs; [
            mesa
            intel-media-driver
            intel-vaapi-driver
            intel-compute-runtime
            level-zero
          ];
        };
        # Opt-in user profile only: no services, PAM or setuid wrappers.
        hostui = pkgs.buildEnv {
          name = "initos-hostui";
          nativeBuildInputs = [ pkgs.makeWrapper ];
          # Extend this aggregate here; keep Chrome's wrapper/dependency bundle.
          paths = [ chrome ] ++ (with pkgs; [
            mesa # run/opengl-driver  
            
            intel-gpu-tools
            level-zero
            clinfo
            intel-compute-runtime
            intel-media-driver
              
            waySecure
            lockWayland
            # Desktop applications and their user-session helpers.
            labwc
            firefox
            foot
            waybar
            wofi
            fuzzel
            rofi
            alttab
            d-spy
            libinput
            libnotify
            swayidle
            wlopm
            dunst
            mako
            wayland-utils
            wlr-randr
            wdisplays
            # Binaries only: the user chooses how/when to start these.
            pipewire
            wireplumber
            xdg-desktop-portal
            xdg-desktop-portal-wlr
            dbus
            at-spi2-core
            # Clients require a host Bluetooth service and authorization.
            bluez
            blueman
            fontconfig
            liberation_ttf
            font-awesome
          ]);
          postBuild = ''
            mkdir -p "$out/etc/fonts"
            ln -s ${fontsConf} "$out/etc/fonts/fonts.conf"
            # Wrap the real shipped entry points; no session launcher is added.
            # labwc's children also inherit these matching Fontconfig rules.
            for app in labwc labnag foot footclient fuzzel waybar wofi rofi \
              d-spy wdisplays dunst mako \
              ${pkgs.lib.concatStringsSep " " (map (name: "fc-${name}") [
                "cache" "cat" "conflist" "list" "match" "pattern" "query" "scan" "validate"
              ])}; do
              wrapProgram "$out/bin/$app" \
                --set FONTCONFIG_FILE ${fontsConf} \
                --set FONTCONFIG_PATH ${pkgs.fontconfig.out}/etc/fonts
            done
          '';
        };
      };
    };
}

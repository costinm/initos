{
  description = "initos — verified boot + mesh-init artifacts";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    crane.url = "github:ipetkov/crane";
    flake-utils.url = "github:numtide/flake-utils";
    ssh-mesh = {
      url = "github:costinm/ssh-mesh";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    nix-composefs = {
      url = "github:costinm/nix-composefs";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    dmesh = {
      url = "github:costinm/dmesh";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { self, nixpkgs, rust-overlay, crane, flake-utils, ssh-mesh, nix-composefs, dmesh }:
    let
       system = "x86_64-linux";
      muslTarget = "x86_64-unknown-linux-musl";
      efiTarget = "x86_64-unknown-uefi";

      overlays = [ (import rust-overlay) ];
      pkgs = import nixpkgs {
        inherit system overlays;
      };

      rustToolchain = pkgs.rust-bin.stable.latest.default.override {
        targets = [ muslTarget efiTarget ];
      };

      craneLib = (crane.mkLib pkgs).overrideToolchain (_: rustToolchain);
      src = craneLib.cleanCargoSource ./.;
      # Keep signing/sidecar rebuilds independent of local target/ output,
      # while including new scripts supplied by a path: flake source.
      sidecarSrc = pkgs.lib.fileset.toSource {
        root = ./.;
        fileset = pkgs.lib.fileset.unions [ ./scripts ./sidecar ];
      };

      muslLinkerName = "x86_64-unknown-linux-musl-gcc";
      muslLinkerVar = "CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER";

      commonArgs = {
        inherit src;
        strictDeps = true;
        doCheck = false;
        preBuild = ''
          mkdir -p .bin
          ln -s ${pkgs.pkgsStatic.stdenv.cc}/bin/${muslLinkerName} .bin/musl-gcc
          export PATH=$PWD/.bin:$PATH
        '';
      };

      # Build workspace dependencies for musl
      cargoArtifactsMusl = craneLib.buildDepsOnly (commonArgs // {
        CARGO_BUILD_TARGET = muslTarget;
        CARGO_BUILD_RUSTFLAGS = "-C target-feature=+crt-static";
        "${muslLinkerVar}" = "${pkgs.pkgsStatic.stdenv.cc}/bin/${muslLinkerName}";
        cargoExtraArgs = "--bin initos --bin initos-initrd --bin initos-login";
      });

      initos = craneLib.buildPackage (commonArgs // {
        cargoArtifacts = cargoArtifactsMusl;
        pname = "initos";
        cargoExtraArgs = "--bin initos --bin initos-initrd --bin initos-login";
        CARGO_BUILD_TARGET = muslTarget;
        CARGO_BUILD_RUSTFLAGS = "-C target-feature=+crt-static";
        "${muslLinkerVar}" = "${pkgs.pkgsStatic.stdenv.cc}/bin/${muslLinkerName}";
      });

      efi = craneLib.buildPackage (commonArgs // {
        cargoArtifacts = null;
        pname = "efi";
        cargoExtraArgs = "--bin efi";
        CARGO_BUILD_TARGET = efiTarget;
        
        postInstall = ''
          mkdir -p $out/bin
          if [ -f $out/bin/efi.efi ]; then
              cp $out/bin/efi.efi $out/bin/BOOTX64.EFI
          elif [ -f $out/bin/efi ]; then
              mv $out/bin/efi $out/bin/efi.efi
              cp $out/bin/efi.efi $out/bin/BOOTX64.EFI
          fi
        '';
      });

      # ── Runtime deps for signing ────────────────────────────────────────
      signRuntimeDeps = with pkgs; [
        nixComposefs
        coreutils
        diffutils
        erofs-utils
        gnused
        efitools
        findutils
        fsverity-utils
        gnugrep
        gnutar
        gawk
        kmod
        mtools
        openssl
        rsync
        sbsigntool
        tinyxxd
        util-linux
      ];

      signRuntimePath = pkgs.lib.makeBinPath signRuntimeDeps;
      vmFlake = (import ./vm/flake.nix).outputs {
        self = ./vm;
        inherit nixpkgs flake-utils;
      };
      sshMesh = ssh-mesh.packages.${system}.default;
      wpaSupplicantNan = dmesh.packages.${system}.wpa-supplicant-nan;
      dmeshPkg =
        if dmesh ? lib && dmesh.lib ? ${system} && dmesh.lib.${system} ? mkDmesh then
          dmesh.lib.${system}.mkDmesh {
            sshMeshRoot = ssh-mesh;
            fvalGenBin = "${sshMesh}/bin/fval-gen";
          }
        else
          pkgs.pkgsStatic.rustPlatform.buildRustPackage {
            pname = "dmesh";
            version = "0.1.0";
            src = pkgs.lib.cleanSourceWith {
              src = dmesh;
              filter = path: type:
                let name = builtins.baseNameOf (toString path);
                in !(builtins.elem name [ ".git" "target" "result" ".vscode" ".agents" "android" ]);
            };
            cargoLock = {
              lockFile = "${dmesh}/Cargo.lock";
              allowBuiltinFetchGit = true;
            };
            postPatch = ''
              cat >> Cargo.toml <<'EOF'
              [patch."https://github.com/costinm/ssh-mesh"]
              ssh-mesh = { path = "${ssh-mesh}/crates/ssh-mesh" }
              mesh = { path = "${ssh-mesh}/crates/mesh" }
              quic-base = { path = "${ssh-mesh}/crates/quic-base" }
              quic-link = { path = "${ssh-mesh}/crates/quic-link" }
              quic-mux = { path = "${ssh-mesh}/crates/quic-mux" }
              quic-relay = { path = "${ssh-mesh}/crates/quic-relay" }
              quic-tools = { path = "${ssh-mesh}/crates/quic-tools" }
              EOF
            '';
            doCheck = false;
            env.RUSTFLAGS = "-C target-feature=+crt-static";
            cargoBuildFlags = [
              "-p" "lmesh"
              "-p" "mesh-tun"
              "-p" "dmeshtui"
            ];
            nativeBuildInputs = [ pkgs.makeWrapper pkgs.binutils ];
            postInstall = ''
              install -Dm644 crates/lmesh/resources/tools.json "$out/share/mesh/schemas/lmesh/1/tools.json"
              install -Dm644 crates/lmesh/mesh-init/lmesh.toml "$out/etc/mesh-init/lmesh.toml"
              ln -sfn ../share/mesh/schemas "$out/etc/schemas"
              mkdir -p "$out/opt"
              ln -sfn .. "$out/opt/dmesh"
              for tool in wpa_supplicant wpa_cli; do
                if [ -x "${wpaSupplicantNan}/sbin/$tool" ]; then
                  install -Dm755 "${wpaSupplicantNan}/sbin/$tool" "$out/bin/$tool"
                elif [ -x "${wpaSupplicantNan}/bin/$tool" ]; then
                  install -Dm755 "${wpaSupplicantNan}/bin/$tool" "$out/bin/$tool"
                else
                  echo "missing $tool in ${wpaSupplicantNan}" >&2
                  exit 1
                fi
              done
            '';
            postFixup = ''
              for tool in lmesh mesh-tun wpa_supplicant wpa_cli; do
                test -x "$out/bin/$tool"
                headers=$(readelf -lW -dW "$out/bin/$tool") || exit 1
                if grep -Eq 'INTERP|[(]NEEDED[)]' <<< "$headers"; then
                  echo "ERROR: dmesh $tool must be static" >&2
                  exit 1
                fi
              done
            '';
          };
      nixComposefs = nix-composefs.packages.${system}.nixComposefs.overrideAttrs {
        # Upstream 8b60bca1 mount_cli test assumes host /sys/firmware/efi/efivars in the Nix sandbox.
        doCheck = false;
      };
      # OCI tooling shipped in the sidecar (static musl, so any host can be
      # an OCI client or serve as a registry):
      #   crane   - push/pull/copy and `crane registry serve` (local registry)
      #   regctl  - registry/OCI-layout client (replaces skopeo: its gpgme
      #             dependency does not build static)
      #   umoci   - build/unpack OCI layouts (firmware CAS layers)
      ociCrane = pkgs.pkgsStatic.go-containerregistry;
      ociRegctl = pkgs.pkgsStatic.regclient;
      ociUmoci = pkgs.pkgsStatic.umoci;
      # Standalone sandbox launcher for the BusyBox root.
      initos-bwrap = pkgs.runCommand "initos-bwrap" {
        allowedReferences = [];
        nativeBuildInputs = [ pkgs.binutils ];
      } ''
        install -Dm755 ${pkgs.pkgsStatic.bubblewrap}/bin/bwrap "$out/bin/bwrap"
        strip --strip-all "$out/bin/bwrap"
        "$out/bin/bwrap" --version
      '';
      # Portable runtime, not a Nix wrapper/symlink forest. Nix builds these
      # tools; the installed /opt/initos tree does not need the store.
      initos-registry-tools = pkgs.runCommand "initos-registry-tools" {} ''
        mkdir -p "$out/bin"
        cp ${pkgs.pkgsStatic.busybox}/bin/busybox "$out/bin/"
        for applet in $("$out/bin/busybox" --list); do
          ln -s busybox "$out/bin/$applet"
        done
        for tool in ${ociCrane}/bin/crane ${ociRegctl}/bin/regctl \
          ${ociUmoci}/bin/umoci ${pkgs.pkgsStatic.bash}/bin/bash \
          ${pkgs.pkgsStatic.jq}/bin/jq \
          ${pkgs.pkgsStatic.fsverity-utils}/bin/fsverity \
          ${nixComposefs}/bin/cfs; do
          cp -L --remove-destination "$tool" "$out/bin/"
        done
        cp ${./sidecar/bin/initos-oci} "$out/bin/initos-oci"
        chmod +x "$out/bin/initos-oci"
      '';
      # Optional distributor supervisor: loading this unit does not start it.
      # Explicit mesh-init start keeps it alive; idle exit is future work.
      initos-registry-service = pkgs.runCommand "initos-registry-service" {} ''
        mkdir -p "$out/bin" "$out/share/mesh-init"
        ln -s ${sshMesh}/bin/mesh-init "$out/bin/mesh-init"
        ln -s ${sshMesh}/bin/mesh "$out/bin/mesh"
        cat > "$out/bin/initos-registry-serve" <<'EOF'
        #!${pkgs.runtimeShell}
        exec ${initos-registry-tools}/bin/initos-oci serve "''${INITOS_REGISTRY_ADDRESS:-127.0.0.1:5058}"
        EOF
        chmod +x "$out/bin/initos-registry-serve"
        cat > "$out/share/mesh-init/initos-registry.toml" <<EOF
        [Service]
        ExecStart = "$out/bin/initos-registry-serve"
        Restart = "always"
        RestartSec = "1s"
        EOF
      '';
      # Explicit target acquisition, independent of signing/kernel builds.
      # Copy static executables, not /nix/store symlinks: the same bin tree
      # can be extracted from a trusted OCI package on a non-Nix target.
      # Install-only helpers; use the local OS for bash, rsync and disk tools:
      # sgdisk, partprobe, udevadm, mkfs.ext4/e2label/tune2fs, blkid/lsblk,
      # findmnt/mount and lsattr. Path/copy tools may use packaged BusyBox.
      # The signer image supplies the external disk tools.
      # Separate from the normal OCI receiver and its C completeness inspector.
      initos-install-tools = pkgs.runCommand "initos-install-tools" {} ''
        mkdir -p "$out/bin"
        cp ${initos}/bin/initos "$out/bin/"
        cp ${./sidecar/bin/initos-installer} "$out/bin/initos-installer"
        chmod 755 "$out/bin/"*
      '';
      initos-host-tools = pkgs.runCommand "initos-host-tools" {} ''
        mkdir -p "$out/bin"
        mkdir -p "$out/share"
        cp -r ${./sidecar/share}/. "$out/share/"
        cp -a ${initos-registry-tools}/bin/. "$out/bin/"
        chmod u+w "$out/bin"
        cp ${initos}/bin/initos "$out/bin/"
        cp --remove-destination ${pkgs.pkgsStatic.rsync}/bin/rsync "$out/bin/"
        for script in setup-initos-host initos-init-nixos nix-initos; do
          cp ${./sidecar/bin}/"$script" "$out/bin/$script"
        done
        # Working OS entrypoints must not require the boot-only /opt shell.
        sed -i '1c#!/usr/bin/env sh' "$out/bin/setup-initos-host"
        chmod 755 "$out/bin/"*
      '';
      docker-host-tools-image = pkgs.dockerTools.buildLayeredImage {
        name = "initos-host-tools";
        tag = "local";
        contents = [];
        extraCommands = ''
          mkdir -p opt/initos-host-tools
          cp -a ${initos-host-tools}/bin opt/initos-host-tools/
        '';
        config.Labels."org.opencontainers.image.description" =
          "Trusted target tools; acquisition does not install a boot slot";
      };
      vm = pkgs.symlinkJoin {
        name = "initos-vm";
        paths = with vmFlake.packages.${system}; [ kernel-cloud vm-tools vm-scripts ];
      };

      initos-signer = pkgs.runCommand "initos-signer" {
        src = sidecarSrc;
        nativeBuildInputs = with pkgs; [
          cpio gzip erofs-utils mtools makeWrapper
        ] ++ [ initos efi nixComposefs pkgs.binutils ];
      } ''
        export out="$out"
        export USE_BUSYBOX="${pkgs.pkgsStatic.busybox}/bin/busybox"
        export INITOS_BIN="${initos}/bin/initos"
        export INITOS_INITRD_BIN="${initos}/bin/initos-initrd"
        export INITOS_LOGIN_BIN="${initos}/bin/initos-login"
        export EFI_BIN="${efi}/bin/efi.efi"
        export NIX_COMPOSEFS_PKG="${nixComposefs}"
        export OCI_CRANE_PKG="${ociCrane}"
        export OCI_REGCTL_PKG="${ociRegctl}"
        export OCI_UMOCI_PKG="${ociUmoci}"
        export OCI_RUNTIME_PKG="${initos-registry-tools}"
        # Mesh stack in the root image: ssh-mesh and dmesh ship musl
        # static-pie binaries; staging refuses dynamic ones. Opt-in by env -
        # Debian/Docker builds without
        # these vars skip the section.
        export MESH_PKG="${sshMesh}"
        export DMESH_PKG="${dmeshPkg}"
        export BASH_BIN="${pkgs.pkgsStatic.bash}/bin/bash"
        export BWRAP_BIN="${initos-bwrap}/bin/bwrap"

        bash $src/scripts/build.sh build_initos
        bash $src/scripts/build.sh build_initrd
        bash $src/scripts/build.sh build_bin

        # The signer owns only the unsigned InitOS/EFI inputs.  The kernel,
        # including bzImage, modules, composefs metadata, and NVIDIA, belongs exclusively
        # to kernel-host.  Do not leave build staging in the package output.
        mkdir -p "$out/img"
        mv "$out/artifacts/img/initos.erofs" "$out/img/"
        mv "$out/artifacts/boot/EFI/BOOT/initrd.img" "$out/img/"
        mv "$out/artifacts/boot/EFI/BOOT/initrd-dev.img" "$out/img/"
        cp "$EFI_BIN" "$out/img/initos.EFI"
        mv "$out/artifacts/bin" "$out/bin"
        mv "$out/artifacts/share" "$out/share"
        # Mesh schema copies retain read-only store directory modes. Only
        # relax disposable staging directories, after payloads are built.
        find "$out/staging" -type d -exec chmod u+w {} +
        rm -rf "$out/artifacts" "$out/staging"

        # Wrap sign.sh and initos-oci portably so they work in a Nix profile or container root
        for script in sign.sh initos-oci; do
          mv "$out/bin/$script" "$out/bin/.$script-wrapped"
          cat > "$out/bin/$script" <<EOF
        #!/bin/sh
        case "\$0" in */*) _dir=\''${0%/*} ;; *) _dir=. ;; esac
        _dir=\$(CDPATH= cd -- "\$_dir" && pwd)
        PATH="${signRuntimePath}:${pkgs.lib.makeBinPath [ pkgs.bash ]}:\$PATH:\$_dir"
        export PATH
        exec bash "\$_dir/.$script-wrapped" "\$@"
        EOF
          chmod 755 "$out/bin/$script"
        done
      '';

      usrBinEnv = pkgs.runCommand "usr-bin-env" {} ''
        mkdir -p $out/usr/bin
        ln -s ${pkgs.coreutils}/bin/env $out/usr/bin/env
      '';

      tmpDir = pkgs.runCommand "tmp-dir" {} ''
        mkdir -p $out/tmp
        chmod 1777 $out/tmp
      '';

      # ── Docker images ───────────────────────────────────────────────────

      # Shared signer-image scaffolding: contents without the kernel payload,
      # portable /opt/initos tree, and container config. Used by the tools-only
      # image (published as initos-signer:latest). /opt/initos/bin carries the
      # portable busybox plus regctl/umoci/crane/jq, so the signer container can
      # pull and mount the kernel payload separately (docs/1-sign.md).
      signerCommonContents = with pkgs; [
        coreutils e2fsprogs oras efibootmgr gptfdisk parted systemdMinimal
        openssh rsync procps cacert usrBinEnv bash tmpDir
      ] ++ signRuntimeDeps;
      signerExtraCommands = ''
        mkdir -p etc
        printf 'root:x:0:0:root:/root:/bin/bash\n' > etc/passwd
        printf 'root:x:0:\n' > etc/group
        printf 'passwd: files\ngroup: files\nhosts: files dns\n' > etc/nsswitch.conf
        mkdir -p opt/initos
        cp -a ${initos-host-tools}/bin opt/initos/
        cp -a ${initos-host-tools}/share opt/initos/
        chmod u+w opt/initos/bin
        cp ${initos-install-tools}/bin/initos-installer opt/initos/bin/
        # Fetchable as one file with regctl; use the portable runtime only.
        tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner \
          -cf - -C opt/initos bin share | gzip -n > initos-installer.tar.gz
        # initos-host-tools already includes cfs via initos-registry-tools.
        cp -L ${nixComposefs}/bin/{nix-cfs,cfs-oci} opt/initos/bin/
        ln -sf nix-cfs opt/initos/bin/nix-composefs
        ln -sf cfs opt/initos/bin/composefs-sync
      '';
      signerImageConfig = {
        Entrypoint = [ "/bin/sign.sh" ];
        # Relocatable receiver/installer tools, independent of the signing
        # wrapper's Nix closure. Keep their private PATH ahead of /bin.
        Env = [
          "PATH=/opt/initos/bin:/bin"
          "SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
        ];
        WorkingDir = "/";
      };

      # Tools-only signer image: sign.sh, unsigned img/ inputs, signing
      # runtime and portable install/pull tools. Published as
      # ghcr.io/<owner>/initos-signer:latest. Kernel artifacts are
      # intentionally excluded so this image can be updated independently
      # from the kernel/NVIDIA payload; the kernel comes from the
      # initos-kernel-artifacts image (:latest / :latest-gpu).
      docker-signer-tools-image = pkgs.dockerTools.buildLayeredImage {
        name = "initos-signer-tools";
        tag = "latest";
        contents = [ initos-signer ] ++ signerCommonContents;
        extraCommands = signerExtraCommands;
        config = signerImageConfig;
      };

      deps = pkgs.symlinkJoin {
        name = "initos-deps";
        paths = signRuntimeDeps;
      };

      # Portable activation helper binaries copied into QEMU guest tmpfs.
      qemu-activation-tools = pkgs.symlinkJoin {
        name = "qemu-activation-tools";
        paths = [ pkgs.efibootmgr pkgs.pkgsStatic.rsync ociRegctl ];
      };

      # Package-directory inputs expected by scripts/build.sh and tests/qemu/lib/build-fixture.sh.
      dev-inputs = pkgs.runCommand "initos-dev-inputs" {} ''
        mkdir -p "$out"
        ln -s ${pkgs.pkgsStatic.busybox}/bin/busybox "$out/busybox"
        ln -s ${nixComposefs} "$out/nix-composefs"
        ln -s ${initos-registry-tools} "$out/oci-runtime"
        ln -s ${sshMesh} "$out/ssh-mesh"
        ln -s ${dmeshPkg} "$out/dmesh"
        ln -s ${pkgs.pkgsStatic.bash}/bin/bash "$out/bash"
        ln -s ${initos-bwrap}/bin/bwrap "$out/bwrap"
        ln -s ${qemu-activation-tools} "$out/qemu-activation-tools"
      '';

      hostRuntimeDeps = with pkgs; [
        bash
        bash-completion
        bind
        bridge-utils
        btrfs-progs
        bubblewrap
        cacert
        coreutils
        curl
        dig
        dosfstools
        e2fsprogs
        e2tools
        efibootmgr
        erofs-utils
        ethtool
        file
        findutils
        fsverity-utils
        fuse-overlayfs
        fuse3
        genext2fs
        git
        gnupg
        gptfdisk
        hdparm
        i2c-tools
        inetutils
        iperf3
        iproute2
        iptables
        iputils
        iw
        kmod
        less
        lsof
        mc
        minisign
        mtools
        nettools
        nftables
        nix
        nixComposefs
        openssh
        openssl
        oras
        pciutils
        radvd
        rsync
        sbsigntool
        tini
        tmux
        unzip
        usbutils
        util-linux
        vim
        wget
        wpa_supplicant
        sshMesh
      ];

      initos-host = pkgs.symlinkJoin {
        name = "initos-host";
        # Host tooling intentionally excludes kernel-coupled userspace.  The
        # matching NVIDIA compute payload is packaged by kernel-host under
        # /opt/kernel-image/nvidia-compute and ships with the signer-kernel
        # image so driver modules and userspace upgrade together.  Signing
        # tools are generic host capabilities and are included here without
        # their kernel or NVIDIA inputs.
        paths = hostRuntimeDeps ++ signRuntimeDeps;
      };

      # Package roots copied into a Docker image do not include the Nix store
      # registration database.  Keep closure metadata alongside /result so
      # sign.sh can register the image's store paths in a temporary source DB
      # before copying them to a daemon or fresh chroot store.
      initos-host-closure = pkgs.closureInfo {
        rootPaths = [ initos-host ];
      };

      host-runtime-root = pkgs.runCommand "initos-host-runtime-root" { } ''
        mkdir -p "$out"
        ln -s ${initos-host} "$out/result"
        ln -s ${initos-host-closure} "$out/result-closure"
        printf '%s\n' '${initos-host}' > "$out/result-path"
      '';

      docker-host-runtime-image = pkgs.dockerTools.buildLayeredImage {
        name = "initos-host-runtime";
        tag = "latest";
        contents = [ host-runtime-root ];
        config = {
          WorkingDir = "/";
        };
      };

      # Local-only experiment: distribute Nix packages through an OCI
      # registry instead of the usual nix mirrors. Carries the host-runtime
      # closure as data (/result, /result-closure, /result-path) and drives
      # the sidecar's init_nix / copy_nix subcommands to seed or sync a
      # machine's /nix - no builds, no nix on the delivery host beforehand.
      # Deliberately NOT published to GHCR: build and load it locally
      #   nix build .#docker-nix-sync-image -o /tmp/syncer.tar.gz
      #   gzip -dc /tmp/syncer.tar.gz | docker load
      # The core docker-signer-tools-image stays the trusted slot producer with no Nix
      # runtime inside.
      docker-nix-sync-image = pkgs.dockerTools.buildLayeredImage {
        name = "initos-nix-syncer";
        tag = "experimental";
        contents = [ initos-signer pkgs.coreutils usrBinEnv pkgs.bash tmpDir host-runtime-root ] ++ signRuntimeDeps;
        config = {
          Entrypoint = [ "/bin/sign.sh" ];
          Env = [ "PATH=/bin" ];
          WorkingDir = "/";
        };
      };

    in
    {
      # Pinned flake re-exports for build tooling and external consumers.
      # Single source of
      # truth is THIS flake.lock; moving a dependency to head is exactly
      # `nix flake update <name>` here, never a literal rev in the config.
      initosDeps.${system} = { inherit ssh-mesh dmesh nix-composefs; };

      packages.${system} = {
        inherit initos-bwrap;
        inherit (vmFlake.packages.${system}) vm-image;
        inherit initos efi sshMesh initos-signer initos-install-tools initos-host-tools initos-registry-tools initos-registry-service docker-host-tools-image docker-nix-sync-image docker-signer-tools-image docker-host-runtime-image deps dev-inputs qemu-activation-tools initos-host vm nixComposefs ociCrane ociRegctl ociUmoci dmeshPkg;
        default = initos-signer;
      };
    };
}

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
        "\${muslLinkerVar}" = "\${pkgs.pkgsStatic.stdenv.cc}/bin/\${muslLinkerName}";
        cargoExtraArgs = "--bin initos";
      });

      initos = craneLib.buildPackage (commonArgs // {
        cargoArtifacts = cargoArtifactsMusl;
        pname = "initos";
        cargoExtraArgs = "--bin initos";
        CARGO_BUILD_TARGET = muslTarget;
        CARGO_BUILD_RUSTFLAGS = "-C target-feature=+crt-static";
        "\${muslLinkerVar}" = "\${pkgs.pkgsStatic.stdenv.cc}/bin/\${muslLinkerName}";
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
        composefs
        coreutils
        diffutils
        erofs-utils
        gnused
        efitools
        findutils
        fsverity-utils
        gnugrep
        gawk
        kmod
        mtools
        openssl
        sbsigntool
        tinyxxd
        util-linux
      ];

      signRuntimePath = pkgs.lib.makeBinPath signRuntimeDeps;
      linuxFlake = (import ./linux/flake.nix).outputs {
        self = ./linux;
        inherit nixpkgs;
      };
      vmFlake = (import ./vm/flake.nix).outputs {
        self = ./vm;
        inherit nixpkgs flake-utils;
      };
      sshMesh = ssh-mesh.packages.${system}.default;
      dmeshPkg = dmesh.packages.${system}.dmesh;
      nixComposefs = nix-composefs.packages.${system}.nixComposefs;
      # cfsctl - the composefs-rs CLI, managing the repository format that
      # nix-composefs emits (--cas: objects/ + images/refs roots + gc).
      # composefs-rs ships no flake and is not in nixpkgs yet, so build
      # from the published crates.io tarball. The heavy optional C links
      # (fuse, ostree/containers-storage) are disabled; oci keeps registry
      # and OCI-layout repo management. Runtime registry ops spawn skopeo
      # (packaged alongside); local layouts - e.g. 'oras cp --to-oci-layout'
      # mirrors - are read directly, no daemon needed. See docs/oci-cas.md.
      cfsctl = pkgs.rustPlatform.buildRustPackage {
        pname = "cfsctl";
        version = "0.10.0";
        src = pkgs.fetchCrate {
          crateName = "composefs-ctl";
          version = "0.10.0";
          sha256 = "sha256-mtLjAVMKpkDzUq8ewgQkj89u/bqc0ugAfjILrO4oYPI=";
        };
        cargoHash = "sha256-uuTN0V11xKgh5jHWRPHttRJRSlFuICvZDa6HJjcc8H8=";
        noDefaultFeatures = true;
        features = [ "oci" "pre-6.15" ];
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [ pkgs.openssl pkgs.zlib pkgs.zstd ];
      };
      vm = pkgs.symlinkJoin {
        name = "initos-vm";
        paths = with vmFlake.packages.${system}; [ kernel-cloud vm-tools vm-scripts ];
      };

      initos-signer = pkgs.runCommand "initos-signer" {
        src = ./.;
        nativeBuildInputs = with pkgs; [
          cpio gzip erofs-utils mtools makeWrapper
        ] ++ [ initos efi ];
      } ''
        export out="$out"
        export USE_BUSYBOX="${pkgs.pkgsStatic.busybox}/bin/busybox"
        export INITOS_BIN="${initos}/bin/initos"
        export EFI_BIN="${efi}/bin/efi.efi"
        # Mesh stack in the root image: ssh-mesh and dmesh ship musl
        # static-pie binaries; staging refuses dynamic ones (scripts/build.sh
        # _populate_staging). Opt-in by env - debian/docker builds without
        # these vars skip the section.
        export MESH_PKG="${sshMesh}"
        export DMESH_PKG="${dmeshPkg}"

        bash $src/scripts/build.sh build_initos
        bash $src/scripts/build.sh build_initrd
        bash $src/scripts/build.sh build_bin

        # The signer owns only the unsigned InitOS/EFI inputs.  The kernel,
        # including bzImage, modules, composefs metadata, and NVIDIA, belongs exclusively
        # to kernel-host.  Do not leave build staging in the package output.
        mkdir -p "$out/img"
        mv "$out/artifacts/img/initos.erofs" "$out/img/"
        mv "$out/artifacts/boot/EFI/BOOT/initrd.img" "$out/img/"
        cp "$EFI_BIN" "$out/img/initos.EFI"
        mv "$out/artifacts/bin" "$out/bin"
        rm -rf "$out/artifacts" "$out/staging"

        # Wrap sign.sh so it finds all runtime tools when invoked from a nix profile
        wrapProgram $out/bin/sign.sh \
          --prefix PATH : "${signRuntimePath}"
      '';

      directBootInitrd = pkgs.runCommand "initos-direct-boot-initrd" {
        src = ./.;
        nativeBuildInputs = with pkgs; [
          cpio gzip erofs-utils mtools makeWrapper
        ] ++ [ initos efi ];
      } ''
        finalOut="$out"
        buildOut="$TMPDIR/initos-direct-boot-initrd-build"
        export out="$buildOut"
        export USE_BUSYBOX="${pkgs.pkgsStatic.busybox}/bin/busybox"
        export INITOS_BIN="${initos}/bin/initos"
        export EFI_BIN="${efi}/bin/efi.efi"
        export KERNEL_DIR="${linuxFlake.packages.${system}.kernel-host}/opt/kernel-image"

        bash $src/scripts/build.sh build_initrd

        mkdir -p "$finalOut"
        cp "$buildOut/artifacts/boot/EFI/BOOT/initrd.img" "$finalOut/initrd.cpio.gz"
      '';

      directBootCmdline =
        "rdinit=/init console=tty1 console=ttyS0,115200 console=hvc0 loglevel=6 net.ifnames=0 panic=5";

      linux-direct-efi =
        linuxFlake.packages.${system}.kernel-host.passthru.mkKernelHostWithExtraConfig {
          packageName = "initos-linux-direct-efi";
          outputDir = "linux-direct-efi";
          extraConfigText = ''
            CONFIG_INITRAMFS_SOURCE="${directBootInitrd}/initrd.cpio.gz"
            CONFIG_INITRAMFS_COMPRESSION_NONE=y
            # CONFIG_INITRAMFS_COMPRESSION_GZIP is not set
            CONFIG_CMDLINE_BOOL=y
            CONFIG_CMDLINE="${directBootCmdline}"
            CONFIG_CMDLINE_OVERRIDE=y
          '';
        };
      kernel-host-direct-efi = linux-direct-efi;

      usrBinEnv = pkgs.runCommand "usr-bin-env" {} ''
        mkdir -p $out/usr/bin
        ln -s ${pkgs.coreutils}/bin/env $out/usr/bin/env
      '';

      tmpDir = pkgs.runCommand "tmp-dir" {} ''
        mkdir -p $out/tmp
        chmod 1777 $out/tmp
      '';

      # ── Docker images ───────────────────────────────────────────────────

      # Signing executable, unsigned initrd/boot inputs, and signing tools.
      # Kernel artifacts are intentionally excluded so this image can be
      # updated independently from the kernel/NVIDIA payload.
      docker-signer-tools-image = pkgs.dockerTools.buildLayeredImage {
        name = "initos-signer-tools";
        tag = "latest";
        contents = [ initos-signer pkgs.coreutils usrBinEnv pkgs.bash tmpDir ] ++ signRuntimeDeps;
        config = {
          Entrypoint = [ "/bin/sign.sh" ];
          Env = [ "PATH=/bin" ];
          WorkingDir = "/";
        };
      };

      # Build artifacts matched as one unit: kernel, unpacked modules,
      # composefs firmware metadata, sign-file, and NVIDIA compute userspace under
      # /opt/kernel-image. No signer scripts or signing runtime tools.
      docker-kernel-artifacts-image = pkgs.dockerTools.buildLayeredImage {
        name = "initos-kernel-artifacts";
        tag = "latest";
        contents = [ linuxFlake.packages.${system}.kernel-host ];
        config = {
          WorkingDir = "/";
        };
      };

      # Compatibility image for workflows that still need both halves.
      docker-signer-kernel-image = pkgs.dockerTools.buildLayeredImage {
        name = "initos-signer";
        tag = "latest";
        contents = [ initos-signer pkgs.coreutils usrBinEnv pkgs.bash tmpDir linuxFlake.packages.${system}.kernel-host ] ++ signRuntimeDeps;
        config = {
          Entrypoint = [ "/bin/sign.sh" ];
          Env = [ "PATH=/bin" ];
          WorkingDir = "/";
        };
      };

      deps = pkgs.symlinkJoin {
        name = "initos-deps";
        paths = signRuntimeDeps;
      };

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

      # Published core signer image: produces the signed slot (VFAT, modules,
      # firmware, initos.erofs) completely offline - signer scripts, the
      # kernel payload at /opt/kernel-image, and the signing toolchain. The
      # host-runtime /result closure is deliberately NOT here any more: it
      # served only the experimental init_nix/copy_nix subcommands, and
      # bundling a whole Nix distribution into the trusted core image made
      # it heavier without making the slot any more verified. That flow now
      # lives in docker-nix-sync-image (initos-nix-syncer).
      docker-image = pkgs.dockerTools.buildLayeredImage {
        # Keep this tag aligned with the published GHCR workflow.
        name = "initos-signer";
        tag = "latest";
        # e2fsprogs: mkfs.ext4 for the shipped sidecar/bin/setup-initos-host
        # disk helpers (disk_setup/setup_fs) run via `docker run --privileged`.
        # oras: CAS mirror/pull without containers-storage (docs/oci-cas.md).
        contents = [ initos-signer pkgs.coreutils pkgs.e2fsprogs pkgs.oras usrBinEnv pkgs.bash tmpDir linuxFlake.packages.${system}.kernel-host ] ++ signRuntimeDeps;
        config = {
          Entrypoint = [ "/bin/sign.sh" ];
          Env = [ "PATH=/bin" ];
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
      # The core docker-image stays the trusted slot producer with no Nix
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
      # Pinned flake re-exports (ssh-mesh, dmesh) for consumers that
      # evaluate this repo through <initos> / NIX_PATH rather than as a
      # flake - e.g. examples/base/configuration.nix. Single source of
      # truth is THIS flake.lock; moving a dependency to head is exactly
      # `nix flake update <name>` here, never a literal rev in the config.
      initosDeps.${system} = { inherit ssh-mesh dmesh nix-composefs; };

      packages.${system} = {
        inherit initos efi initos-signer directBootInitrd linux-direct-efi kernel-host-direct-efi docker-image docker-nix-sync-image docker-signer-tools-image docker-kernel-artifacts-image docker-signer-kernel-image docker-host-runtime-image deps initos-host vm nixComposefs cfsctl;
        default = initos-signer;
      };
    };
}

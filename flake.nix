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
        fileset = pkgs.lib.fileset.unions [ ./scripts ./sidecar ./vm/bin/initos-init-vm ];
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
        cfsMkcomposefs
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
      linuxFlake = (import ./linux/flake.nix).outputs {
        self = ./linux;
        inherit nixpkgs;
      };
      vmFlake = (import ./vm/flake.nix).outputs {
        self = ./vm;
        inherit nixpkgs flake-utils;
      };
      sshMesh = ssh-mesh.packages.${system}.default;
      # Upstream now supplies the static musl package.
      dmeshPkg = dmesh.packages.${system}.dmesh.overrideAttrs (old: {
        # ecca51b's lockfile records local ssh-mesh crates, while its
        # manifests still request git dependencies and its flake supplies
        # a stale git output hash. Align all workspace members (including
        # Android) with the same immutable ssh-mesh input used by InitOS.
        cargoDeps = pkgs.rustPlatform.importCargoLock {
          lockFile = "${dmesh}/Cargo.lock";
        };
        postPatch = (old.postPatch or "") + ''
          cat >> Cargo.toml <<'EOF'
          [patch."https://github.com/costinm/ssh-mesh"]
          ssh-mesh = { path = "${ssh-mesh}/crates/ssh-mesh" }
          mesh = { path = "${ssh-mesh}/crates/mesh" }
          mesh-api = { path = "${ssh-mesh}/crates/mesh-api" }
          quic-base = { path = "${ssh-mesh}/crates/quic-base" }
          quic-link = { path = "${ssh-mesh}/crates/quic-link" }
          quic-mux = { path = "${ssh-mesh}/crates/quic-mux" }
          quic-relay = { path = "${ssh-mesh}/crates/quic-relay" }
          quic-tools = { path = "${ssh-mesh}/crates/quic-tools" }
          EOF
        '';
        nativeBuildInputs = (old.nativeBuildInputs or []) ++ [ pkgs.binutils ];
        postFixup = (old.postFixup or "") + ''
          for tool in lmesh mesh-tun; do
            test -x "$out/bin/$tool"
            headers=$(readelf -lW -dW "$out/bin/$tool") || exit 1
            if grep -Eq 'INTERP|[(]NEEDED[)]' <<< "$headers"; then
              echo "ERROR: dmesh $tool must be static" >&2
              exit 1
            fi
          done
        '';
      });
      nixComposefs = nix-composefs.packages.${system}.nixComposefs;
      # cfsctl - the composefs-rs CLI, managing the repository format that
      # nix-composefs emits (--cas: objects/ + images/refs roots + gc).
      # composefs-rs ships no flake and is not in nixpkgs yet, so build
      # from the published crates.io tarball. The heavy optional C links
      # (fuse, ostree/containers-storage) are disabled; oci keeps registry
      # and OCI-layout repo management. Runtime registry ops spawn skopeo
      # (packaged alongside); local layouts - e.g. 'oras cp --to-oci-layout'
      # mirrors - are read directly, no daemon needed.
      cfsctl = pkgs.pkgsStatic.rustPlatform.buildRustPackage {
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
        buildInputs = with pkgs.pkgsStatic; [ openssl zlib zstd ];
      };
      composefsTools = pkgs.pkgsStatic.composefs;
      # Rust multicall CLI; do not confuse this with the remaining C tools.
      cfsMkcomposefs = pkgs.runCommand "cfs-mkcomposefs" {} ''
        mkdir -p "$out/bin"
        ln -s ${cfsctl}/bin/cfsctl "$out/bin/mkcomposefs"
      '';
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
          ${composefsTools}/bin/composefs-info; do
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
        cp --remove-destination ${pkgs.lib.getBin pkgs.pkgsStatic.util-linux}/bin/flock "$out/bin/"
        for script in setup-initos-host setup-deb setup-nixos initos-init-nixos; do
          cp ${./sidecar/bin}/"$script" "$out/bin/$script"
        done
        # Working OS entrypoints must not require the boot-only /opt shell.
        sed -i '1c#!/usr/bin/env sh' "$out/bin/setup-initos-host" "$out/bin/setup-deb"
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
        export COMPOSEFS_TOOLS_PKG="${composefsTools}"
        export CFSCTL_PKG="${cfsctl}"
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
        cp "$EFI_BIN" "$out/img/initos.EFI"
        mv "$out/artifacts/bin" "$out/bin"
        mv "$out/artifacts/share" "$out/share"
        # Mesh schema copies retain read-only store directory modes. Only
        # relax disposable staging directories, after payloads are built.
        find "$out/staging" -type d -exec chmod u+w {} +
        rm -rf "$out/artifacts" "$out/staging"

        # Wrap sign.sh so it finds all runtime tools when invoked from a nix profile
        wrapProgram $out/bin/sign.sh \
          --prefix PATH : "${pkgs.lib.makeBinPath [ pkgs.bash ]}:${signRuntimePath}"
        wrapProgram $out/bin/initos-oci \
          --prefix PATH : "$out/bin:${signRuntimePath}"
      '';

      directBootInitrd = pkgs.runCommand "initos-direct-boot-initrd" {
        src = sidecarSrc;
        nativeBuildInputs = with pkgs; [
          cpio gzip erofs-utils mtools makeWrapper
        ] ++ [ initos efi ];
      } ''
        finalOut="$out"
        buildOut="$TMPDIR/initos-direct-boot-initrd-build"
        export out="$buildOut"
        export USE_BUSYBOX="${pkgs.pkgsStatic.busybox}/bin/busybox"
        export INITOS_BIN="${initos}/bin/initos"
        export INITOS_INITRD_BIN="${initos}/bin/initos-initrd"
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

      # Shared signer-image scaffolding: contents without the kernel payload,
      # portable /opt/initos tree, and container config. Used by both the
      # tools-only image (published as initos-signer:latest) and the optional
      # combined docker-image. /opt/initos/bin carries the portable busybox
      # plus regctl/umoci/crane/jq, so a tools-only container can pull and
      # mount the kernel payload separately (docs/1-sign.md).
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
        cp ${nixComposefs}/bin/nix-composefs ${cfsctl}/bin/cfsctl opt/initos/bin/
        ln -s cfsctl opt/initos/bin/mkcomposefs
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

      # Opaque kernel payload, reused by every image that carries kernel
      # artifacts (kernel-only images and the optional combined image).
      # Module debug strings mention the kernel development output, which
      # contains the build's autogenerated signing key. They are data, not
      # runtime dependencies. Preserve payload bytes without exporting that
      # development closure. Root sign-file separately so its actual ELF
      # interpreter/OpenSSL dependencies remain available.
      kernelPayloadFor = kernel: pkgs.runCommand "initos-container-kernel" {
        __structuredAttrs = true;
        unsafeDiscardReferences.out = true;
      } ''
        mkdir -p "$out/opt/kernel-image"
        cp -a ${kernel}/opt/kernel-image/. "$out/opt/kernel-image/"
      '';
      kernelSignToolFor = kernel: pkgs.runCommand "initos-kernel-sign-tool" {} ''
        mkdir -p "$out/bin"
        cp ${kernel}/opt/kernel-image/sign-file "$out/bin/sign-file"
      '';

      # Kernel-only image: the /opt/kernel-image payload (bzImage, .config,
      # modules-*.erofs, firmware CAS, sign-file) with no signer scripts and
      # no development-key closure. CPU payload is published as
      # ghcr.io/<owner>/initos-kernel-artifacts:latest, the GPU
      # kernel-host-nvidia payload as ...:latest-gpu.
      mkKernelArtifactsImage = { kernel, tag, name ? "initos-kernel-artifacts" }:
        pkgs.dockerTools.buildLayeredImage {
          inherit name tag;
          contents = [
            (kernelSignToolFor kernel)
            pkgs.coreutils usrBinEnv tmpDir
          ];
          # An image mount relocates the root. Avoid absolute store links in
          # the public payload; the dedicated sign-file closure stays bundled.
          extraCommands = ''
            mkdir -p opt/kernel-image
            cp -aL ${kernelPayloadFor kernel}/opt/kernel-image/. opt/kernel-image/
          '';
          config = {
            WorkingDir = "/";
          };
        };
      docker-kernel-artifacts-image = mkKernelArtifactsImage {
        kernel = linuxFlake.packages.${system}.kernel-host;
        tag = "latest";
      };
      docker-kernel-artifacts-gpu-image = mkKernelArtifactsImage {
        kernel = linuxFlake.packages.${system}.kernel-host-nvidia;
        tag = "latest-gpu";
      };

      # Compatibility image for workflows that still need both halves.
      # Same opaque kernel payload rule as the other images: never expose the
      # kernel development output / autogenerated signing key.
      docker-signer-kernel-image = pkgs.dockerTools.buildLayeredImage {
        name = "initos-signer";
        tag = "latest";
        contents = [
          initos-signer
          (kernelPayloadFor linuxFlake.packages.${system}.kernel-host)
          (kernelSignToolFor linuxFlake.packages.${system}.kernel-host)
        ] ++ signerCommonContents;
        extraCommands = signerExtraCommands;
        config = signerImageConfig;
      };

      deps = pkgs.symlinkJoin {
        name = "initos-deps";
        paths = signRuntimeDeps;
      };

      rust-sdk = rustToolchain;
      ssh-mesh-runtime-deps = ssh-mesh.packages.${system}.runtime-deps;

      # Portable activation helper binaries copied into QEMU guest tmpfs.
      qemu-activation-tools = pkgs.symlinkJoin {
        name = "qemu-activation-tools";
        paths = [ pkgs.efibootmgr pkgs.pkgsStatic.rsync ];
      };

      # Developer & test toolchain (Rust musl+UEFI, composefs, OCI, disk/QEMU tools).
      # Keep busybox out of bin/ so GNU timeout/find/sed/tar are never shadowed.
      dev-deps = pkgs.symlinkJoin {
        name = "initos-dev-deps";
        paths = [
          rustToolchain
          ssh-mesh.packages.${system}.musl-toolchain
          (pkgs.lib.hiPrio cfsMkcomposefs)
          (pkgs.lib.lowPrio composefsTools)
          cfsctl
          nixComposefs
          ociCrane
          ociRegctl
          ociUmoci
        ] ++ signRuntimeDeps ++ (with pkgs; [
          gptfdisk
          dosfstools
          e2fsprogs
          efibootmgr
          swtpm
          qemu_kvm
          (pkgs.lib.lowPrio systemdMinimal)
          python3
          python3Packages.virt-firmware
          cpio
          gzip
          zstd
          binutils
          bash
          curl
          openssh
          age
          bubblewrap
          jq
          oras
          pkg-config
        ]);
      };

      # Package-directory inputs expected by scripts/build.sh and tests/qemu/lib/build-fixture.sh.
      dev-inputs = pkgs.runCommand "initos-dev-inputs" {} ''
        mkdir -p "$out"
        ln -s ${pkgs.pkgsStatic.busybox}/bin/busybox "$out/busybox"
        ln -s ${composefsTools} "$out/composefs-tools"
        ln -s ${cfsctl} "$out/cfsctl"
        ln -s ${nixComposefs} "$out/nix-composefs"
        ln -s ${initos-registry-tools} "$out/oci-runtime"
        ln -s ${sshMesh} "$out/ssh-mesh"
        ln -s ${dmeshPkg} "$out/dmesh"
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

      # Legacy combined signer image (kept as an optional local output; see
      # below). The host-runtime /result closure is deliberately NOT here: it
      # served only the experimental init_nix/copy_nix subcommands, and
      # bundling a whole Nix distribution into the trusted core image made
      # it heavier without making the slot any more verified. That flow now
      # lives in docker-nix-sync-image (initos-nix-syncer).
      # Allow publication to reuse explicitly selected, already built unsigned
      # inputs without accidentally rebuilding a kernel through another lock.
      # Optional combined image (tools + kernel payload in one): local
      # convenience for consumers that want both halves. NOT the default
      # published output any more: CI publishes the tools-only
      # initos-signer:latest and the separate initos-kernel-artifacts
      # image instead. Override { kernel = ...; } for a different payload
      # (e.g. kernel-host-nvidia).
      docker-image = pkgs.lib.makeOverridable ({
        kernel ? linuxFlake.packages.${system}.kernel-host,
        signer ? initos-signer
      }:
        pkgs.dockerTools.buildLayeredImage {
          # Keep this tag aligned with the published GHCR workflow.
          name = "initos-signer";
          tag = "latest";
          contents = [
            signer
            (kernelPayloadFor kernel)
            (kernelSignToolFor kernel)
          ] ++ signerCommonContents;
          extraCommands = signerExtraCommands;
          config = signerImageConfig;
        }) {};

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
      nixosConfigurations.initos = nixpkgs.lib.nixosSystem {
        inherit system;
        modules = [
          ./examples/etc/nixos/configuration.nix
          { system.copySystemConfiguration = nixpkgs.lib.mkForce false; }
        ];
      };

      # Pinned flake re-exports for build tooling and external consumers.
      # The standalone NixOS example uses the signed slot runtime instead.
      # Single source of
      # truth is THIS flake.lock; moving a dependency to head is exactly
      # `nix flake update <name>` here, never a literal rev in the config.
      initosDeps.${system} = { inherit ssh-mesh dmesh nix-composefs; };

      packages.${system} = {
        nixos-root = self.nixosConfigurations.initos.config.system.build.toplevel;
        # Optional mutable user selection; never a boot/supervisor dependency.
        initos-system-user = import ./examples/profiles/system {
          inherit pkgs initos sshMesh dmeshPkg;
        };
        inherit initos-bwrap;
        inherit (vmFlake.packages.${system}) vm-image;
        inherit initos efi initos-signer initos-install-tools initos-host-tools initos-registry-tools initos-registry-service docker-host-tools-image directBootInitrd linux-direct-efi kernel-host-direct-efi docker-image docker-nix-sync-image docker-signer-tools-image docker-kernel-artifacts-image docker-kernel-artifacts-gpu-image docker-signer-kernel-image docker-host-runtime-image deps dev-deps dev-inputs qemu-activation-tools rust-sdk ssh-mesh-runtime-deps initos-host vm nixComposefs cfsctl cfsMkcomposefs composefsTools ociCrane ociRegctl ociUmoci dmeshPkg;
        default = initos-signer;
      };
    };
}

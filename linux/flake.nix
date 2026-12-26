{
  description = "initos — standalone kernel build";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs {
        inherit system;
        config = {
          allowUnfree = true;
        };
      };

      lib = pkgs.lib;
      # Keep the host on the same rolling kernel selection as the VM build.
      baseKernel = pkgs.linuxPackages_latest.kernel;
      src = ./.;
      # The existing Debian config remains the migration seed. olddefconfig
      # resolves it and all host fragments against the selected kernel.
      configBranch = "6.18";
      kernelPatchFiles = [
        ./patches/module-signing-use-platform-keyring.patch
      ];
      applyKernelPatchCommands = lib.concatMapStringsSep "\n" (patchFile: ''
        patch -p1 < ${patchFile}
      '') kernelPatchFiles;

      configFragments = [
        "builtins.fragment"
        "filesystems.fragment"
        "crypto.fragment"
        "containers.fragment"
        "net.fragment"
        "block.fragment"
        "usb.fragment"
        "networking.fragment"
        "mods2.fragment"
        "efi.fragment"
        "host-lenovo.fragment"
        "host-laptop.fragment"
        "host-surface.fragment"
        "cros/hatch.fragment"
        "host-chromeos.fragment"
        "tpm2.fragment"
        "display.fragment"
        "y-remove.fragment"
        "host-rust.fragment"
      ];

      mergeFragmentCommands = lib.concatMapStringsSep "\n" (fragment: ''
        "$kernelSrc/scripts/kconfig/merge_config.sh" -m -O "$buildRoot" "$buildRoot/.config" ${src}/${fragment}
      '') configFragments;

      mergedConfig = pkgs.runCommand "initos-kernel-host-config-${baseKernel.version}" {
        nativeBuildInputs = with pkgs; [
          bc
          bison
          flex
          gnumake
          openssl
          perl
          rust-bindgen-unwrapped
          rustc-unwrapped
          stdenv.cc
          xz
        ];
        RUST_LIB_SRC = pkgs.rustPlatform.rustLibSrc;
      } ''
        tar -xf ${baseKernel.src}
        kernelSrc="$PWD/linux-${baseKernel.version}"
        buildRoot="$PWD/build"
        mergeRoot="$PWD/merge"
        mkdir -p "$buildRoot" "$mergeRoot"

        install -m 0644 ${src}/${configBranch}/config.amd64 "$buildRoot/.config"
        cd "$mergeRoot"
        "$kernelSrc/scripts/kconfig/merge_config.sh" -m -O "$buildRoot" "$buildRoot/.config" ${src}/${configBranch}/config
        ${mergeFragmentCommands}

        make -C "$kernelSrc" O="$buildRoot" ARCH=x86 olddefconfig
        cp "$buildRoot/.config" "$out"
      '';

      kernelBase = pkgs.linuxKernel.manualConfig {
        pname = "initos-kernel-host";
        inherit (baseKernel) version src modDirVersion;
        configfile = mergedConfig;
        allowImportFromDerivation = true;
      };
      kernel = kernelBase.overrideAttrs (old: {
        patches = (old.patches or [ ]) ++ kernelPatchFiles;
      });

      nvidiaPackage = (pkgs.linuxPackagesFor kernel).nvidiaPackages.stable;
      nvidiaOpen = nvidiaPackage.open.overrideAttrs (old: {
        nativeBuildInputs = (old.nativeBuildInputs or [ ]) ++ [ pkgs.removeReferencesTo ];
        postFixup = (old.postFixup or "") + ''
          find "$out" -type f -name '*.ko' -exec remove-references-to -t ${kernel.dev} '{}' +
        '';
      });

      firmwarePackages = [
        pkgs.linux-firmware
        pkgs.sof-firmware
        pkgs.alsa-firmware
      ];

      firmwareCopyCommands = lib.concatMapStringsSep "\n" (pkg: ''
        if [ -d ${pkg}/lib/firmware ]; then
          chmod -R u+w "$firmwareRoot"
          cp -a ${pkg}/lib/firmware/. "$firmwareRoot/"
        fi
      '') firmwarePackages;

      mkFirmwareTree = { nvidiaFirmware ? null }:
        pkgs.runCommand "initos-firmware-tree" {
          nativeBuildInputs = [ pkgs.python3 pkgs.zstd ];
        } ''
          firmwareRoot="$out/lib/firmware"
          mkdir -p "$firmwareRoot"
          ${firmwareCopyCommands}
          ${lib.optionalString (nvidiaFirmware != null) ''
            if [ -d ${nvidiaFirmware}/lib/firmware ]; then
              cp -a ${nvidiaFirmware}/lib/firmware/. "$firmwareRoot/"
            fi
          ''}
          chmod -R u+w "$firmwareRoot"
          # wireless-regdb: the cfg80211 regulatory database (regulatory.db
          # + regulatory.db.p7s) is NOT part of linux-firmware anymore;
          # without it wifi hosts log "Direct firmware load for
          # regulatory.db failed" and fall back to the world regulatory
          # domain every boot (observed 2026-11-04). It rides the composefs
          # tree so the kernel-free rootfs stays firmware-free. Must run
          # AFTER the chmod: the cp -a copies above restore source modes,
          # leaving $firmwareRoot read-only until u+w is reapplied.
          cp ${pkgs.wireless-regdb}/lib/firmware/regulatory.db* "$firmwareRoot/"
          # Compress before metadata and fs-verity digest generation, so the
          # installed CAS (not only its OCI transport) stores compressed bytes.
          # nixpkgs.compressFirmwareZstd compresses ancillary/direct-open files
          # too; use the conservative policy shared with our fixture tests.
          python3 ${./compress-firmware.py} "$firmwareRoot"
        '';

      mkFirmwareImages = firmwareTree:
        pkgs.runCommand "initos-firmware-images" {
          nativeBuildInputs = with pkgs; [ composefs fsverity-utils ];
        } ''
          firmwareRoot=${firmwareTree}/lib/firmware
          mkdir -p "$out/objects"

          # This image contains the same tree metadata, but regular file data
          # is resolved through a content-addressed backing directory. Its
          # object entries are symlinks into the immutable Nix firmware tree.
          mkcomposefs --use-epoch --threads=1 \
            "$firmwareRoot" "$out/firmware-light.composefs"
          find "$firmwareRoot" -type f -print0 | while IFS= read -r -d "" firmwareFile; do
            digest=$(fsverity digest "$firmwareFile" | awk '{print $1}' | sed 's/^sha256://')
            objectDir="$out/objects/$(printf '%s' "$digest" | cut -c1-2)"
            objectName=$(printf '%s' "$digest" | cut -c3-)
            mkdir -p "$objectDir"
            if [ ! -e "$objectDir/$objectName" ]; then
              ln -s "$firmwareFile" "$objectDir/$objectName"
            fi
          done
        '';

      # Default firmware trees contain no NVIDIA-specific firmware; the
      # NVIDIA variants are the kernel-host-nvidia payload only.
      firmwareTree = mkFirmwareTree { };
      firmwareImages = mkFirmwareImages firmwareTree;
      firmwareTreeNvidia = mkFirmwareTree { nvidiaFirmware = nvidiaPackage.firmware; };
      firmwareImagesNvidia = mkFirmwareImages firmwareTreeNvidia;

      mkMergedConfigWithExtra = { packageName, extraConfigText ? "" }:
        let
          extraConfigFile = pkgs.writeText "${packageName}-extra.config" extraConfigText;
        in
        pkgs.runCommand "${packageName}-config-${baseKernel.version}" {
          nativeBuildInputs = with pkgs; [
            bc
            bison
            flex
            gnumake
            openssl
            perl
            rust-bindgen-unwrapped
            rustc-unwrapped
            stdenv.cc
            xz
          ];
          RUST_LIB_SRC = pkgs.rustPlatform.rustLibSrc;
        } ''
          tar -xf ${baseKernel.src}
          kernelSrc="$PWD/linux-${baseKernel.version}"
          buildRoot="$PWD/build"
          mergeRoot="$PWD/merge"
          mkdir -p "$buildRoot" "$mergeRoot"

          install -m 0644 ${src}/${configBranch}/config.amd64 "$buildRoot/.config"
          cd "$mergeRoot"
          "$kernelSrc/scripts/kconfig/merge_config.sh" -m -O "$buildRoot" "$buildRoot/.config" ${src}/${configBranch}/config
          ${mergeFragmentCommands}
          ${lib.optionalString (extraConfigText != "") ''
            "$kernelSrc/scripts/kconfig/merge_config.sh" -m -O "$buildRoot" "$buildRoot/.config" ${extraConfigFile}
          ''}

          make -C "$kernelSrc" O="$buildRoot" ARCH=x86 olddefconfig
          cp "$buildRoot/.config" "$out"
        '';

      mkPatchedKernel = { packageName, configfile }:
        let
          kernelBaseForConfig = pkgs.linuxKernel.manualConfig {
            pname = packageName;
            inherit (baseKernel) version src modDirVersion;
            inherit configfile;
            allowImportFromDerivation = true;
          };
        in
        kernelBaseForConfig.overrideAttrs (old: {
          patches = (old.patches or [ ]) ++ kernelPatchFiles;
        });

      mkNvidiaPackage = kernelForModules:
        (pkgs.linuxPackagesFor kernelForModules).nvidiaPackages.stable;

      mkNvidiaOpen = kernelForModules:
        (mkNvidiaPackage kernelForModules).open.overrideAttrs (old: {
          nativeBuildInputs = (old.nativeBuildInputs or [ ]) ++ [ pkgs.removeReferencesTo ];
          postFixup = (old.postFixup or "") + ''
            find "$out" -type f -name '*.ko' -exec remove-references-to -t ${kernelForModules.dev} '{}' +
          '';
        });

      # Kernel host payload. NVIDIA support is optional: the standard
      # kernel-host carries no NVIDIA modules, userspace, or firmware, and
      # the nvidia variant folds the open-kernel-modules build, the
      # nvidia-compute userspace, and NVIDIA firmware into the bundle for
      # GPU servers only.
      mkKernelHostPackage = { packageName, kernel, configfile, firmwareImages, outputDir ? "kernel-image", nvidiaPackage ? null, nvidiaOpen ? null }:
        pkgs.runCommand packageName {
          nativeBuildInputs = [ pkgs.erofs-utils pkgs.kmod ];
          passthru = {
            mergedConfig = configfile;
            inherit kernel firmwarePackages;
            inherit nvidiaPackage nvidiaOpen;
            withNvidia = nvidiaOpen != null;
          };
        } ''
          imageOut="$out/opt/${outputDir}"
          mkdir -p "$imageOut"

          if [ -f ${kernel}/bzImage ]; then
            cp ${kernel}/bzImage "$imageOut/bzImage"
          elif [ -f ${kernel}/vmlinuz ]; then
            cp ${kernel}/vmlinuz "$imageOut/bzImage"
          else
            echo "ERROR: could not find built x86 kernel image in ${kernel}" >&2
            find ${kernel} -maxdepth 2 -type f >&2
            exit 1
          fi

          cp ${configfile} "$imageOut/config"
          cp ${kernel.dev}/lib/modules/${kernel.modDirVersion}/build/scripts/sign-file "$imageOut/sign-file"

          moduleDir=${kernel.modules}/lib/modules/${kernel.modDirVersion}
          if [ -d "$moduleDir" ]; then
            moduleRoot="$TMPDIR/module-root"
            combined="$moduleRoot/lib/modules/${kernel.modDirVersion}"
            mkdir -p "$combined"
            cp -a "$moduleDir/." "$combined/"
            chmod -R u+w "$combined"
            ${lib.optionalString (nvidiaOpen != null) ''
              nvidiaModuleDir=${nvidiaOpen}/lib/modules/${kernel.modDirVersion}
              if [ -d "$nvidiaModuleDir" ]; then
                cp -a "$nvidiaModuleDir/." "$combined/"
              else
                echo "ERROR: NVIDIA open modules missing for ${kernel.modDirVersion}" >&2
                find ${nvidiaOpen} -maxdepth 4 -type f >&2
                exit 1
              fi
            ''}
            depmod -b "$moduleRoot" ${kernel.modDirVersion}
            cp -a "$combined" "$imageOut/modules-${kernel.modDirVersion}"
          fi

          ${lib.optionalString (nvidiaPackage != null) ''
            nvidiaCompute="$imageOut/nvidia-compute"
            mkdir -p "$nvidiaCompute/bin" "$nvidiaCompute/lib"
            for bin in \
              nvidia-cuda-mps-control \
              nvidia-cuda-mps-server \
              nvidia-smi
            do
              if [ -e "${nvidiaPackage.bin}/bin/$bin" ]; then
                cp -a "${nvidiaPackage.bin}/bin/$bin" "$nvidiaCompute/bin/"
              fi
            done
            for libPattern in \
              'libcuda.so*' \
              'libcudadebugger.so*' \
              'libnvcuvid.so*' \
              'libnvidia-allocator.so*' \
              'libnvidia-cfg.so*' \
              'libnvidia-encode.so*' \
              'libnvidia-fbc.so*' \
              'libnvidia-ml.so*' \
              'libnvidia-ngx.so*' \
              'libnvidia-nvvm.so*' \
              'libnvidia-nvvm70.so*' \
              'libnvidia-opticalflow.so*' \
              'libnvidia-ptxjitcompiler.so*'
            do
              find ${nvidiaPackage.out}/lib -maxdepth 1 \( -type f -o -type l \) -name "$libPattern" \
                -exec cp -a '{}' "$nvidiaCompute/lib/" \;
            done
            printf '%s\n' '${nvidiaPackage.version}' > "$imageOut/nvidia-version"
          ''}

          cp ${firmwareImages}/firmware-light.composefs "$imageOut/"
          # Digest objects backing the light view. Without them the
          # composefs metadata still mounts, but every file READ fails at
          # runtime ("overlayfs: lazy lowerdata lookup failed") - e.g.
          # iwlwifi reporting "no suitable firmware" though the ucodes
          # are visible. Ship them with the payload; hosts merge them
          # content-addressed into /z/initos/boot-cfs/objects.
          mkdir -p "$imageOut/composefs-objects"
          cp -aL "${firmwareImages}/objects/." "$imageOut/composefs-objects/"

          echo "${packageName}:"
          ls -lh "$imageOut"
        '';

      mkKernelHostWithExtraConfig = { packageName ? "initos-kernel-host-extra", extraConfigText ? "", outputDir ? "kernel-image", withNvidia ? false }:
        let
          # With no extra config, reuse the generic kernel and merged config;
          # a new kernel derivation would rebuild the whole kernel just for
          # the difference in pname.
          configfile = if extraConfigText == "" then mergedConfig else mkMergedConfigWithExtra { inherit packageName extraConfigText; };
          kernelForConfig = if extraConfigText == "" then kernel else mkPatchedKernel { inherit packageName configfile; };
          nvidiaPackageForConfig = if withNvidia then mkNvidiaPackage kernelForConfig else null;
          nvidiaOpenForConfig = if withNvidia then mkNvidiaOpen kernelForConfig else null;
          firmwareTreeForConfig =
            if withNvidia
            then mkFirmwareTree { nvidiaFirmware = nvidiaPackageForConfig.firmware; }
            else mkFirmwareTree { };
          firmwareImagesForConfig = mkFirmwareImages firmwareTreeForConfig;
        in
        mkKernelHostPackage {
          inherit packageName configfile outputDir;
          kernel = kernelForConfig;
          nvidiaPackage = nvidiaPackageForConfig;
          nvidiaOpen = nvidiaOpenForConfig;
          firmwareImages = firmwareImagesForConfig;
        };

      nvidiaUserspace = pkgs.linuxPackages.nvidiaPackages.stable;

      # Host-transfer helper: NVIDIA compute userspace shipped with the
      # initos-host-with-nvidia root. Deliberately built from the stock
      # linuxPackages userspace (no kernel build needed here). The version
      # pin is the same nvidiaPackages.stable used to compile the modules in
      # kernel-host-nvidia; kernel-host-nvidia writes its own nvidia-version
      # file into the slot payload, which the runtime sign/upgrade flow
      # compares when it needs a machine-checked pairing.
      nvidia-compute =
        pkgs.runCommand "initos-nvidia-compute" { } ''
          imageOut="$out/opt/kernel-image"
          nvidiaCompute="$imageOut/nvidia-compute"
          mkdir -p "$nvidiaCompute/bin" "$nvidiaCompute/lib"
          for bin in \
            nvidia-cuda-mps-control \
            nvidia-cuda-mps-server \
            nvidia-smi
          do
            if [ -e "${nvidiaUserspace.bin}/bin/$bin" ]; then
              cp -a "${nvidiaUserspace.bin}/bin/$bin" "$nvidiaCompute/bin/"
            fi
          done
          for libPattern in \
            'libcuda.so*' \
            'libcudadebugger.so*' \
            'libnvcuvid.so*' \
            'libnvidia-allocator.so*' \
            'libnvidia-cfg.so*' \
            'libnvidia-encode.so*' \
            'libnvidia-fbc.so*' \
            'libnvidia-ml.so*' \
            'libnvidia-ngx.so*' \
            'libnvidia-nvvm.so*' \
            'libnvidia-nvvm70.so*' \
            'libnvidia-opticalflow.so*' \
            'libnvidia-ptxjitcompiler.so*'
          do
            find ${nvidiaUserspace.out}/lib -maxdepth 1 \( -type f -o -type l \) -name "$libPattern" \
              -exec cp -a '{}' "$nvidiaCompute/lib/" \;
          done
          printf '%s\n' '${nvidiaUserspace.version}' > "$imageOut/nvidia-version"
          test -e "$nvidiaCompute/bin/nvidia-smi"
          test -e "$nvidiaCompute/lib/libcuda.so"
        '';

      # Default /run/opengl-driver tree (linked from /z/c/initos/opengl-driver):
      # Mesa (ANV/HasVK Vulkan, GLX/EGL/DRI/GBM), VA-API (intel-media-driver +
      # intel-vaapi-driver), Intel OpenCL + Level Zero compute runtime, and the
      # Level Zero loader. Set legacyCompute = true for Gen8/Gen9/Gen11 hosts.
      mkOpenglDriverIntel = { legacyCompute ? false }:
        let
          computePackages =
            if legacyCompute then [
              pkgs.intel-compute-runtime-legacy1
              pkgs.intel-compute-runtime-legacy1.drivers
            ] else [
              pkgs.intel-compute-runtime
            ];
        in
        pkgs.symlinkJoin {
          name = "initos-opengl-driver-intel${lib.optionalString legacyCompute "-legacy"}";
          paths = [
            pkgs.mesa
            pkgs.intel-media-driver
            pkgs.intel-vaapi-driver
            pkgs.level-zero
          ] ++ computePackages;
          postBuild = ''
            test -d "$out/lib/dri"
            test -e "$out/lib/dri/iris_dri.so"
            test -e "$out/lib/dri/iHD_drv_video.so"
            test -e "$out/lib/dri/i965_drv_video.so"
            test -e "$out/lib/libEGL_mesa.so.0"
            test -e "$out/lib/libGLX_mesa.so.0"
            test -e "$out/lib/libvulkan_intel.so"
            test -e "$out/lib/libze_loader.so.1"
            test -e "$out/lib/libze_intel_gpu.so.1"
            test -f "$out/share/vulkan/icd.d/intel_icd.x86_64.json"
            test -f "$out/share/glvnd/egl_vendor.d/50_mesa.json"
            test -f "$out/etc/OpenCL/vendors/intel-neo.icd"
          '';
        };

      opengl-driver = mkOpenglDriverIntel { };
      opengl-driver-intel-legacy = mkOpenglDriverIntel { legacyCompute = true; };

      # NVIDIA /run/opengl-driver tree (linked from /z/c/initos/opengl-driver on
      # GPU hosts): full merged nvidia-x11 (.out + .bin) userspace + EGL external
      # platforms matching the kernel-host-nvidia open module version.
      # Provides libcuda*, libGLX_nvidia*, libEGL_nvidia*, libnvidia-*,
      # Vulkan ICD, GLVND EGL vendor JSON, OpenCL ICD, and nvidia-smi/MPS tools.
      opengl-driver-nvidia = pkgs.symlinkJoin {
        name = "initos-opengl-driver-nvidia-${nvidiaUserspace.version}";
        paths = [
          nvidiaUserspace.out
          nvidiaUserspace.bin
          pkgs.egl-wayland
          pkgs.egl-gbm
          pkgs.egl-wayland2
          pkgs.egl-x11
        ];
        postBuild = ''
          printf '%s\n' '${nvidiaUserspace.version}' > "$out/nvidia-version"
          for bin in nvidia-smi nvidia-cuda-mps-control nvidia-cuda-mps-server; do
            test -x "$out/bin/$bin"
          done
          for lib in \
            libcuda.so \
            libcuda.so.1 \
            libGLX_nvidia.so.0 \
            libEGL_nvidia.so.0 \
            libnvidia-ml.so.1 \
            libnvidia-opencl.so.1 \
            libnvidia-ptxjitcompiler.so.1
          do
            test -e "$out/lib/$lib"
          done
          test -f "$out/share/vulkan/icd.d/nvidia_icd.json"
          test -f "$out/share/glvnd/egl_vendor.d/10_nvidia.json"
          test -f "$out/etc/OpenCL/vendors/nvidia.icd"
        '';
        passthru = {
          version = nvidiaUserspace.version;
          nvidiaPackage = nvidiaUserspace;
        };
      };

      kernel-host = (mkKernelHostPackage {
        packageName = "initos-kernel-host";
        configfile = mergedConfig;
        inherit kernel firmwareImages;
      }).overrideAttrs (old: {
        passthru = (old.passthru or { }) // {
          inherit mkKernelHostWithExtraConfig;
        };
      });

      # GPU server variant: NVIDIA open modules merged into the modules
      # image, nvidia-compute userspace (nvidia-smi, libcuda, CUDA MPS) and
      # NVIDIA firmware included. Build and sign it on the trusted machine
      # for hosts that run CUDA payloads (strata is installed at user level);
      # the regular signed releases
      # and CI use kernel-host without NVIDIA.
      kernel-host-nvidia = (mkKernelHostWithExtraConfig {
        packageName = "initos-kernel-host-nvidia";
        withNvidia = true;
      }).overrideAttrs (old: {
        passthru = (old.passthru or { }) // {
          inherit mkKernelHostWithExtraConfig;
        };
      });

      usrBinEnv = pkgs.runCommand "usr-bin-env" {} ''
        mkdir -p $out/usr/bin
        ln -s ${pkgs.coreutils}/bin/env $out/usr/bin/env
      '';

      tmpDir = pkgs.runCommand "tmp-dir" {} ''
        mkdir -p $out/tmp
        chmod 1777 $out/tmp
      '';

      # Opaque kernel payload, reused by container images that carry kernel
      # artifacts without exporting kernel.dev or its autogenerated signing key.
      kernelPayloadFor = pkg: pkgs.runCommand "initos-container-kernel" {
        __structuredAttrs = true;
        unsafeDiscardReferences.out = true;
      } ''
        mkdir -p "$out/opt/kernel-image"
        cp -a ${pkg}/opt/kernel-image/. "$out/opt/kernel-image/"
      '';
      kernelSignToolFor = pkg: pkgs.runCommand "initos-kernel-sign-tool" {} ''
        mkdir -p "$out/bin"
        cp ${pkg}/opt/kernel-image/sign-file "$out/bin/sign-file"
      '';

      mkKernelArtifactsImage = { kernelPkg, tag, name ? "initos-kernel-artifacts" }:
        pkgs.dockerTools.buildLayeredImage {
          inherit name tag;
          contents = [
            (kernelSignToolFor kernelPkg)
            pkgs.coreutils usrBinEnv tmpDir
          ];
          extraCommands = ''
            mkdir -p opt/kernel-image
            cp -aL ${kernelPayloadFor kernelPkg}/opt/kernel-image/. opt/kernel-image/
          '';
          config = {
            WorkingDir = "/";
          };
        };

      docker-kernel-artifacts-image = mkKernelArtifactsImage {
        kernelPkg = kernel-host;
        tag = "latest";
      };

      docker-kernel-artifacts-gpu-image = mkKernelArtifactsImage {
        kernelPkg = kernel-host-nvidia;
        tag = "latest-gpu";
      };

      # This is a 'pure data' image - no app inside, just the artifacts.
      # Same as a tar
      docker-image = pkgs.dockerTools.buildImage {
        name = "initos-kernel-host";
        tag = "latest";
        copyToRoot = [ kernel-host ];
        config = {
          WorkingDir = "/";
        };
      };

    in
    {
      packages.${system} = {
        inherit kernel kernel-host kernel-host-nvidia docker-image
          docker-kernel-artifacts-image docker-kernel-artifacts-gpu-image
          nvidia-compute opengl-driver opengl-driver-intel-legacy opengl-driver-nvidia
          firmwareTree firmwareImages firmwareTreeNvidia firmwareImagesNvidia;
        opengl-driver-intel = opengl-driver;
        opengl-driver-gpu = opengl-driver-nvidia;
        firmwareImagesLight = firmwareImages;
        default = kernel-host;
      };
    };
}

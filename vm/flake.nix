{
  description = "kernel for VMs";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = { self, nixpkgs, flake-utils }:
    flake-utils.lib.eachSystem [ "x86_64-linux" ] (system:
      let
        lib = pkgs.lib;
        pkgs = import nixpkgs {
          inherit system;
        };

        kernelConfigSrc = pkgs.lib.cleanSourceWith {
          src = ./.;
          filter = path: type:
            let
              rel = pkgs.lib.removePrefix "${toString ./.}/" (toString path);
            in
            rel == "base" || pkgs.lib.hasPrefix "base/" rel
            || rel == "fragments" || pkgs.lib.hasPrefix "fragments/" rel;
        };

        baseKernel = pkgs.linuxPackages_latest.kernel;

        configBranch = "base";
        configFragments = [
          "common.fragment"
          "builtins.fragment"
          "filesystems.fragment"
          "crypto.fragment"
          "containers.fragment"
          "net.fragment"
          "cloud.fragment"
          "virtio.fragment"
        ];

        mergeFragmentCommands = lib.concatMapStringsSep "\n" (fragment: ''
          "$kernelSrc/scripts/kconfig/merge_config.sh" -m -O "$buildRoot" "$buildRoot/.config" ${kernelConfigSrc}/fragments/${fragment}
        '') configFragments;

        mergedConfig = pkgs.runCommand "initos-kernel-cloud-config-${baseKernel.version}" {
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
          KRUSTFLAGS = "--remap-path-prefix ${pkgs.rustPlatform.rustLibSrc}=/";
        } ''
          tar -xf ${baseKernel.src}
          kernelSrc="$PWD/linux-${baseKernel.version}"
          buildRoot="$PWD/build"
          mergeRoot="$PWD/merge"
          mkdir -p "$buildRoot" "$mergeRoot"

          install -m 0644 ${kernelConfigSrc}/${configBranch}/config/config.cloud-amd64 "$buildRoot/.config"
          cd "$mergeRoot"
          "$kernelSrc/scripts/kconfig/merge_config.sh" -m -O "$buildRoot" "$buildRoot/.config" ${kernelConfigSrc}/${configBranch}/config/config.cloud
          ${mergeFragmentCommands}

          make -C "$kernelSrc" O="$buildRoot" ARCH=x86 olddefconfig
          cp "$buildRoot/.config" "$out"
        '';

        kernel = pkgs.linuxKernel.manualConfig {
          pname = "initos-kernel-cloud";
          inherit (baseKernel) version src modDirVersion;
          configfile = mergedConfig;
          config = {
            CONFIG_MODULES = "y";
            CONFIG_RUST = "y";
          };
          allowImportFromDerivation = true;
        };
        kernelVmlinuxOutput = if kernel ? dev then kernel.dev else kernel;
        kernelModulesOutput = if kernel ? modules then kernel.modules else kernel;

        kernel-cloud = pkgs.runCommand "initos-kernel-cloud" {
          nativeBuildInputs = [ pkgs.erofs-utils ];
          passthru = {
            inherit kernel mergedConfig;
          };
        } ''
          kernel_dir="$out/opt/ssh-mesh-kernel"
          mkdir -p "$kernel_dir"

          if [ -f ${kernel}/bzImage ]; then
            cp ${kernel}/bzImage "$kernel_dir/bzImage"
          elif [ -f ${kernel}/vmlinuz ]; then
            cp ${kernel}/vmlinuz "$kernel_dir/bzImage"
          else
            echo "ERROR: could not find built x86 kernel image in ${kernel}" >&2
            find ${kernel} -maxdepth 2 -type f >&2
            exit 1
          fi
          ln -s bzImage "$kernel_dir/vmlinux-cloud"

          if [ -f ${kernelVmlinuxOutput}/vmlinux ]; then
            cp ${kernelVmlinuxOutput}/vmlinux "$kernel_dir/vmlinux"
          else
            echo "ERROR: could not find built x86 vmlinux in ${kernelVmlinuxOutput}" >&2
            find ${kernelVmlinuxOutput} -maxdepth 2 -type f >&2
            exit 1
          fi

          if [ -f ${kernel}/System.map ]; then
            cp ${kernel}/System.map "$kernel_dir/System.map"
          fi

          cp ${mergedConfig} "$kernel_dir/config"
          cp ${pkgs.pkgsStatic.busybox}/bin/busybox "$kernel_dir/busybox"
          chmod +x "$kernel_dir/busybox"

          moduleDir=${kernelModulesOutput}/lib/modules/${kernel.modDirVersion}
          if [ -d "$moduleDir" ]; then
            (cd "$moduleDir" && mkfs.erofs -zlz4 "$kernel_dir/modules-${kernel.modDirVersion}.erofs" .)
            ln -s "modules-${kernel.modDirVersion}.erofs" "$kernel_dir/modules-cloud.erofs"
            ln -s modules-cloud.erofs "$kernel_dir/modules-cloudfs.erofs"
          fi

          echo "kernel-cloud:"
          ls -lh "$kernel_dir"
        '';

        # Independent host-side payload for headless KVM guests. Copy only
        # the bootable kernel and matching modules, not vmlinux or vm-tools.
        staticVmm = pkgs.pkgsStatic.cloud-hypervisor.overrideAttrs {
          separateDebugInfo = false;
          doCheck = false; # Guest launch tests run outside the Nix sandbox.
        };
        vm-image = pkgs.runCommand "initos-vm-image" {
          nativeBuildInputs = [ pkgs.binutils pkgs.erofs-utils ];
          allowedReferences = [];
        } ''
          kernelDir=${kernel-cloud}/opt/ssh-mesh-kernel
          install -Dm755 ${staticVmm}/bin/cloud-hypervisor root/bin/cloud-hypervisor
          strip --strip-all root/bin/cloud-hypervisor
          headers=$(readelf -lW -dW root/bin/cloud-hypervisor)
          if grep -Eq 'INTERP|[(]NEEDED[)]' <<< "$headers"; then
            echo "ERROR: cloud-hypervisor must be statically linked" >&2
            exit 1
          fi
          root/bin/cloud-hypervisor --version
          install -Dm644 "$kernelDir/bzImage" root/opt/ssh-mesh-kernel/bzImage
          install -Dm644 "$kernelDir/modules-cloud.erofs" root/opt/ssh-mesh-kernel/modules-cloud.erofs
          mkdir -p "$out"
          mkfs.erofs --all-root -T0 -zlz4 "$out/vm.erofs" root
        '';

        # VM hypervisor toolchain: qemu, cloud-hypervisor, crosvm, virtiofsd, crun
        vm-tools = pkgs.runCommand "initos-vm-tools" { } ''
          mkdir -p "$out/bin"
          ln -s ${pkgs.cloud-hypervisor}/bin/cloud-hypervisor "$out/bin/"
          ln -s ${pkgs.cloud-hypervisor}/bin/ch-remote        "$out/bin/"
          ln -s ${pkgs.virtiofsd}/bin/virtiofsd               "$out/bin/"
          ln -s ${pkgs.qemu_kvm}/bin/qemu-system-x86_64       "$out/bin/"
          ln -s ${pkgs.crosvm}/bin/crosvm                     "$out/bin/"
          ln -s ${pkgs.crun}/bin/crun                         "$out/bin/"
        '';

        # Package the sidecar's VM PID-1 init alongside the VM launch scripts.
        # Syntax-checks each shipped script in its target shell, so a broken
        # edit fails the build (replaces the retired CI syntax-check step).
        vm-scripts = pkgs.runCommand "initos-vm-scripts"
          {
            nativeBuildInputs = with pkgs; [ busybox dash bash ];
          }
          ''
            mkdir -p "$out/opt/initos/bin" "$out/bin"
            install -m 0755 ${../sidecar/bin/initos-init-vm} "$out/opt/initos/bin/initos-init-vm"
            install -m 0755 ${./bin/vrun}           "$out/bin/vrun"
            install -m 0755 ${./bin/run_bwrap.sh}   "$out/bin/run_bwrap.sh"
            ln -s vrun "$out/bin/initos-vrun"

            # BusyBox ash is initos-init-vm's runtime shell; vrun ships as
            # /bin/sh and is checked against dash for stricter POSIX.
            ${pkgs.busybox}/bin/busybox sh -n "$out/opt/initos/bin/initos-init-vm"
            ${pkgs.dash}/bin/dash -n "$out/bin/vrun"
            ${pkgs.bash}/bin/bash -n "$out/bin/run_bwrap.sh"
            ${pkgs.dash}/bin/dash -n ${./tests/vmrun_distro.sh}
            ${pkgs.dash}/bin/dash -n ${./tests/vmrun_mesh_init.sh}
            ${pkgs.bash}/bin/bash -n ${./tests/check_kernel_config.sh}
          '';

        vm-runtime = pkgs.buildEnv {
          name = "initos-vm-runtime";
          paths = [ kernel-cloud vm-tools vm-scripts (pkgs.lib.getBin pkgs.util-linux) ];
        };

        # Docker image: kernel + modules erofs + hypervisors + scripts.
        # Intended for CI publishing and as a distributable VM tool image.
        docker-image = pkgs.dockerTools.buildLayeredImage {
          name = "initos-vm";
          tag = "latest";
          contents = [
            kernel-cloud
            vm-tools
            vm-scripts
            pkgs.pkgsStatic.busybox
            pkgs.iproute2
            pkgs.erofs-utils
          ];
          config = {
            WorkingDir = "/";
            Env = [ "PATH=/bin:/opt/initos/bin" ];
          };
        };

      in
      {
        packages = {
           inherit kernel-cloud vm-image vm-tools vm-scripts vm-runtime docker-image;
          default = kernel-cloud;
        };
      }
    );
}

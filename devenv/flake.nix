{
  description = "Standalone InitOS signing, disk, and QEMU development environment";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
    in
    {
      packages = forAllSystems (system:
        let
          pkgs = import nixpkgs { inherit system; };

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
          cfsMkcomposefs = pkgs.runCommand "cfs-mkcomposefs" { } ''
            mkdir -p "$out/bin"
            ln -s ${cfsctl}/bin/cfsctl "$out/bin/mkcomposefs"
          '';

          ociCrane = pkgs.pkgsStatic.go-containerregistry;
          ociRegctl = pkgs.pkgsStatic.regclient;
          ociUmoci = pkgs.pkgsStatic.umoci;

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

          # Developer & test toolchain (composefs, OCI, signing, disk/QEMU tools).
          # Rust/MUSL/UEFI comes from rust-dev; nix-composefs comes from cfs;
          # BusyBox stays out of bin/ so GNU timeout/find/sed/tar are never shadowed.
          initos-dev = pkgs.symlinkJoin {
            name = "initos-dev";
            paths = [
              (pkgs.lib.hiPrio cfsMkcomposefs)
              (pkgs.lib.lowPrio composefsTools)
              cfsctl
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
              (python3.withPackages (ps: [ ps.pyyaml ]))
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
            postBuild = ''
              mkdir -p "$out/share/initos-dev"
              ln -s ${pkgs.pkgsStatic.busybox}/bin/busybox "$out/share/initos-dev/busybox"
              ln -s ${composefsTools} "$out/share/initos-dev/composefs-tools"
              ln -s ${cfsctl} "$out/share/initos-dev/cfsctl"
              ln -s ${pkgs.pkgsStatic.bubblewrap}/bin/bwrap "$out/share/initos-dev/bwrap"
              cat > "$out/bin/activate" <<'EOF'
# Source this file (do not execute): . <devenv>/bin/activate
if [ -n "''${BASH_SOURCE:-}" ]; then
    _devenv_self="''${BASH_SOURCE[0]}"
elif [ -n "''${ZSH_VERSION:-}" ]; then
    _devenv_self="''${(%):-%x}"
else
    _devenv_self="$0"
fi
_devenv_dir="$(cd "$(dirname "$_devenv_self")" && pwd)"
case "$_devenv_dir" in
    */bin) _devenv_root="''${_devenv_dir%/bin}" ;;
    *) _devenv_root="$_devenv_dir" ;;
esac

if [ -z "''${_DEVENV_OLD_PATH+x}" ]; then
    _DEVENV_OLD_PATH="''${PATH:-}"
fi
_DEVENV_SET_VARS="''${_DEVENV_SET_VARS:-}"

_devenv_set_default() {
    eval "[ -n \"\''${$1+x}\" ]" && return 0
    export "$1=$2"
    _DEVENV_SET_VARS="''${_DEVENV_SET_VARS:+''${_DEVENV_SET_VARS} }$1"
}
_devenv_set() {
    export "$1=$2"
    case " ''${_DEVENV_SET_VARS:-} " in
        *" $1 "*) ;;
        *) _DEVENV_SET_VARS="''${_DEVENV_SET_VARS:+''${_DEVENV_SET_VARS} }$1" ;;
    esac
}
_devenv_path_prepend() {
    [ -d "$1" ] || return 0
    local _old="''${PATH:-}" _new="" _part _ifs="$IFS"
    IFS=:
    for _part in $_old; do
        [ -n "$_part" ] || continue
        [ "$_part" = "$1" ] && continue
        _new="''${_new:+''${_new}:}$_part"
    done
    IFS="$_ifs"
    export PATH="$1''${_new:+:''${_new}}"
}

_devenv_set INITOS_DEV "$_devenv_root"
_devenv_set_default USE_BUSYBOX "$_devenv_root/share/initos-dev/busybox"
_devenv_set_default BUSYBOX "$USE_BUSYBOX"
_devenv_set_default INITOS_TEST_BUSYBOX "$USE_BUSYBOX"
_devenv_set_default COMPOSEFS_TOOLS_PKG "$_devenv_root/share/initos-dev/composefs-tools"
_devenv_set_default CFSCTL_PKG "$_devenv_root/share/initos-dev/cfsctl"
_devenv_set_default BWRAP_BIN "$_devenv_root/share/initos-dev/bwrap"

_devenv_path_prepend "$_devenv_root/bin"

case ":''${DEVENV_ACTIVE:-}:" in
    *:initos-dev:*) ;;
    *) DEVENV_ACTIVE="''${DEVENV_ACTIVE:+''${DEVENV_ACTIVE}:}initos-dev" ;;
esac
export DEVENV_ACTIVE

deactivate() {
    if [ -n "''${_DEVENV_OLD_PATH+x}" ]; then
        export PATH="$_DEVENV_OLD_PATH"
        unset _DEVENV_OLD_PATH
    fi
    local _v
    for _v in ''${_DEVENV_SET_VARS:-} RUST_DEV ANDROID_DEV ESP_DEV WASM_DEV SIM_DEV GPU_DEV INITOS_DEV RADIO_DEV PYTHON_TOOLS_DEV; do
        unset "$_v" 2>/dev/null || true
    done
    unset _DEVENV_SET_VARS DEVENV_ACTIVE
    hash -r 2>/dev/null || true
    unset -f deactivate
}

hash -r 2>/dev/null || true
unset _devenv_self _devenv_dir _devenv_root
unset -f _devenv_set_default _devenv_set _devenv_path_prepend
EOF
              chmod 0644 "$out/bin/activate"
              ln -s bin/activate "$out/activate"
            '';
          };
        in
        {
          default = initos-dev;
          inherit initos-dev cfsctl composefsTools ociCrane ociRegctl ociUmoci;
        }
      );
    };
}

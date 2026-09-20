# Target-side upgrade tool, packaged so configure-nixos transfers it with the
# system closure and always runs the version matching the deployed
# configuration instead of a possibly older installed copy.
{
  lib,
  makeWrapper,
  runCommand,
  nix,
  coreutils,
  gnugrep,
  gnused,
  findutils,
  efibootmgr,
  systemd,
}:

runCommand "initos-upgrade"
  {
    nativeBuildInputs = [ makeWrapper ];
    meta.mainProgram = "initos-upgrade";
  }
  ''
  mkdir -p $out/bin
  install -m0755 ${../sidecar/bin/initos-upgrade} $out/bin/initos-upgrade
  patchShebangs $out/bin/initos-upgrade
  wrapProgram $out/bin/initos-upgrade \
    --prefix PATH : ${lib.makeBinPath [
      nix
      coreutils
      gnugrep
      gnused
      findutils
      efibootmgr
      systemd
    ]}
  ''

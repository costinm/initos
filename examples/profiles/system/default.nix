{ pkgs, initos, sshMesh, dmeshPkg }:
let
  # Expose only the userspace CLI, not login/early-init entry points.
  userspace = pkgs.runCommand "initos-userspace" { } ''
    mkdir -p "$out/bin"
    ln -s ${initos}/bin/initos "$out/bin/initos"
  '';
in
pkgs.buildEnv {
  name = "initos-system-user";
  paths = [ userspace sshMesh dmeshPkg ];
  pathsToLink = [ "/bin" "/etc/schemas" ];
  postBuild = ''
    for tool in initos mesh mesh-init ssh-mesh lmesh mesh-tun; do
      test -x "$out/bin/$tool"
    done
    test ! -e "$out/bin/initos-initrd"
    test ! -e "$out/bin/initos-login"
    test -d "$out/etc/schemas"
  '';
}

{ lib, pkgs, ... }:

{
  users.groups.wayland-apps = { };
  environment.systemPackages = [ pkgs.kanshi ];
  environment.shellInit = ''
    export PATH="/opt/remote-unlock/bin:/opt/ui/bin:$PATH"
  '';

  systemd.units."mesh-init.service".text = lib.mkForce (lib.generators.toINI { } {
    Service.Environment = "MESH_INIT_DIR=/etc/mesh-init";
    Unit.AssertPathExists = "";
  });
  environment.etc = {
    "mesh-init/greeter-console.toml".text = ''
      [Service]
      Type = "exec"
      ExecStart = "/opt/remote-unlock/bin/lock-console lock"
      User = "system"
      SupplementaryGroups = ["video"]
      TTYPath = "/dev/tty7"
      TTYActivateOnInput = true
      Restart = "no"
      NoNewPrivileges = true

      [Environment]
      HOME = "/home/system"
      TERM = "linux"
    '';
    "mesh-init/greeter-drm.toml".text = ''
      [Service]
      Type = "exec"
      ExecStart = "/opt/remote-unlock/bin/lock-greeter lock /dev/dri/card0 /opt/remote-unlock/bin/start-labwc"
      User = "system"
      SupplementaryGroups = ["video", "input", "render", "audio"]
      TTYPath = "/dev/tty8"
      TTYActivateOnInput = true
      Restart = "no"
      NoNewPrivileges = true

      [Environment]
      HOME = "/home/system"
      TERM = "linux"
    '';
    "mesh-init/wayland-broker.toml".text = ''
      [Service]
      ExecStart = "/opt/remote-unlock/bin/wayland-broker"
      User = "system"
      NoNewPrivileges = true

      [Socket]
      Accept = true
      SocketMode = 0o660
      SocketGroup = "wayland-apps"
      ListenStream = "/run/mesh/wayland-broker.sock"

      [Environment]
      WAYLAND_DISPLAY = "wayland-0"
    '';
    "mesh-init/chrome-browser.toml".text = ''
      [Service]
      ExecStart = "${pkgs.runtimeShell} -c 'exec /opt/ui/bin/dbus-run-session --config-file=/opt/ui/share/dbus-1/session.conf -- /opt/remote-unlock/bin/wayland-run /opt/ui/bin/google-chrome --ozone-platform=wayland --no-first-run --no-default-browser-check about:blank </dev/null >>/home/browser/chrome.log 2>&1'"
      User = "browser"
      SupplementaryGroups = ["wayland-apps"]
      WorkingDirectory = "/home/browser"
      NoNewPrivileges = true
      UMask = "0077"
      Restart = "no"

      [Socket]
      Accept = true
      SocketMode = 0o660
      SocketGroup = "ui"
      ListenStream = "/run/mesh/chrome-start.sock"

      [Environment]
      HOME = "/home/browser"
      USER = "browser"
      LOGNAME = "browser"
    '';
  };
}

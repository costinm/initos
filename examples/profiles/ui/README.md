# User UI profile

`hostui` is an opt-in aggregate for a desktop user's (for example `ui` or `system`) Nix
profile, not a NixOS module or a rootfs package group. It uses this flake's
own `flake.lock` and preserves the individual `chrome`, `browser`, `firefox`, and
`way-secure` and `lock-wayland` outputs.

It includes:

- labwc, Google Chrome, Firefox, foot, waybar, wofi, fuzzel, rofi, alttab,
  and d-spy;
- libinput tools, libnotify (`notify-send`), swayidle, wlopm, dunst, mako,
  wayland-utils, wlr-randr, wdisplays, way-secure, and lock-wayland;
- PipeWire, WirePlumber, xdg-desktop-portal and its wlroots backend, D-Bus
  tools/session daemon, and the AT-SPI accessibility bus helper;
- BlueZ clients and Blueman, plus Fontconfig, Liberation fonts and Font Awesome.

Add future apps to `hostui`'s `paths` in `flake.nix`. It installs tools only:
no automatic profile installation, service activation, session configuration,
secrets, or privileged wrappers. It includes neither seatd/seatd-launch nor
swaylock or a PAM configuration.

`lock-wayland` is the standalone unprivileged locker from
[`costinm/remote-unlock`](https://github.com/costinm/remote-unlock/tree/12a0d5030aeb332c597e3ba276b62ec82eb95d8a/crates/lock-wayland),
pinned to that revision with its upstream Nix and Cargo dependencies. It does
not use PAM or install hooks. Upstream describes it as an early milestone,
not a security-audited replacement for a mature locker. Invoke it explicitly
with `lock-wayland lock`; without enrollment, unlock from another authorized
session as the same desktop user using `lock-wayland unlock`. Optional
`lock-wayland init` enrolls a separate desktop-only passphrase. No enrollment
or automatic locker replacement is performed by this profile.

The aggregate includes Liberation Mono, Sans and Serif, Font Awesome and Fontconfig
tools. Its compositor, terminal, launcher, bar, notification, display-tool and Fontconfig wrappers
set `FONTCONFIG_FILE` to the packaged `etc/fonts/fonts.conf` and
`FONTCONFIG_PATH` to this flake's pinned Fontconfig rules. They do not read the
host's `/etc/fonts`; generic monospace/sans-serif/serif prefer Liberation.
Children launched by the wrapped labwc inherit these settings, including
browsers. Individual app outputs remain unchanged.

There is no `start-labwc` in this aggregate. An existing host-local session
wrapper must invoke this aggregate's `bin/labwc` (directly or through the
installed profile's PATH) to inherit its rules; invoking an old immutable
labwc path bypasses them. No session start behavior is changed here.

With this checkout available at `/ws/initos`, log in as the intended desktop
user (`ui`, `system`, or your own account) and install locally in user space:

```sh
nix profile install 'path:/ws/initos/examples/profiles/ui#hostui'
```

Alternatively, an administrator can explicitly run the same install as `system`:

```sh
sudo -iu system nix profile install 'path:/ws/initos/examples/profiles/ui#hostui'
```

Local installation is the intended model; nothing installs this profile during
host setup or boot. For hosts that should not build, optionally build on a build host first:

```sh
nix build 'path:/ws/initos/examples/profiles/ui#hostui' --no-link --print-out-paths
```

Transfer that output's closure using the existing host tooling, then run
`sudo -iu system nix profile install /nix/store/<printed-output>` on the
target. Do not install both the aggregate and its individual `chrome`,
`browser`, `firefox`, `way-secure`, or `lock-wayland` output into the same profile: their
files overlap.

Google Chrome also remains available as an individual user profile:

```sh
nix build 'path:/ws/initos/examples/profiles/ui#chrome' --no-link --print-out-paths
```

Transfer and install its printed output as above. `chrome` uses actual
`google-chrome` with gnome-keyring and upower; `browser` is an alias for the
same build. Install only one of those two aliases in a user profile.

## Host and session responsibilities

Seat/device access still requires the host's authorized seatd/logind or equivalent
setup; this profile neither provides seatd nor grants device permissions.
Graphics drivers and device access remain host responsibilities.
way-secure is a Wayland security-context helper, not a locker.

The user must explicitly arrange a session bus, the Wayland environment
(`WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR`, `XDG_CURRENT_DESKTOP`), portal backend
selection/configuration, and any desired audio, accessibility, notification or
idle processes. Installing their binaries does not start them or register them
with the host's D-Bus/systemd configuration. Choose one notification daemon
(dunst or mako), and do not start duplicate PipeWire/WirePlumber instances.
Idle commands must explicitly select a locker; swaylock is not supplied.
Bluetooth clients require an already configured host bluetoothd/system bus,
hardware access and authorization; including BlueZ does not enable that service.

RTKit, keyd and console kbd tools are intentionally not moved here: scheduling
privileges, system-wide input remapping and console setup are host concerns.
Disk/filesystem, firmware-signing, network and hardware-admin tools from the
old base UI group are not desktop apps and are likewise excluded.
Libraries such as dbus-glib, NSS and ATK are supplied by app dependencies rather
than exposed as standalone profile entries. No host integration is performed
by this flake.

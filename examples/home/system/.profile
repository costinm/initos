# Login shell profile for desktop owner `system` (UID 1000).
export XKB_DEFAULT_OPTIONS=caps:super
export MESH_DESKTOP_COMPARTMENTS=auto
export MESH_DESKTOP_SOCKET=/run/mesh/mesh-init/mesh.sock.fval
export PATH="/opt/remote-unlock/bin:/opt/ui/bin:/run/current-system/sw/bin:$PATH"

if [ -e "$HOME/.nix-profile/etc/profile.d/nix.sh" ]; then
  . "$HOME/.nix-profile/etc/profile.d/nix.sh"
fi

if [ -n "${BASH_VERSION:-}" ] && [ -f "$HOME/.bashrc" ]; then
  . "$HOME/.bashrc"
fi

[ -d "$HOME/bin" ] && PATH="$HOME/bin:$PATH"
[ -d "$HOME/.local/bin" ] && PATH="$HOME/.local/bin:$PATH"

export LANG=C.UTF-8
export LC_ALL=C.UTF-8

if [ "${TERM:-}" = linux ] && [ -x "$HOME/bin/start-labwc" ] && [ "$(tty)" = /dev/tty1 ]; then
  printf 'Console session: [T]erminal or [u]I? '
  read -t 5 -n 1 ans || ans=t
  case "$ans" in [uU]*) exec "$HOME/bin/start-labwc" ;; esac
fi

# For GTK
export NIX_LD=/run/current-system/sw/share/nix-ld/lib/ld.so
export NIX_LD_LIBRARY_PATH=/run/current-system/sw/share/nix-ld/lib
export XDG_DATA_DIRS="${XDG_DATA_DIRS:+$XDG_DATA_DIRS:}/run/current-system/sw/share:/usr/share"
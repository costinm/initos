# Browser profile (user-level; NOT part of any system closure).
# The google-chrome closure is ~1.6 GB and drags its own speech stack as
# a TTS backend, so it never ships in the image; install it per-user:
#
#   nix build ./examples/profiles/ui#chrome      # from the repo root
#   nix profile install ./result              # or: '<store-path>' after setup-nixos push
#
# (allowUnfree = true required in the user's nixpkgs config.)
{ pkgs ? import <nixpkgs> { config = { allowUnfree = true; }; } }:
pkgs.symlinkJoin {
  name = "initos-browser-profile";
  paths = [ pkgs.google-chrome pkgs.gnome-keyring pkgs.upower ];
}

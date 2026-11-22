{ lib, rustPlatform, fetchFromSourcehut }:

# Not packaged in this profile flake's pinned nixpkgs. Keep upstream and Cargo
# dependencies fixed here rather than depending on a workspace checkout.
rustPlatform.buildRustPackage {
  pname = "way-secure";
  version = "0.1.0-unstable-2026-06-19";

  src = fetchFromSourcehut {
    owner = "~whynothugo";
    repo = "way-secure";
    rev = "e22dcbd0a32a3c97687b74488e84107550c8699f";
    hash = "sha256-icdhBa5XpuONSCUcxJOsRdNxYoLWGyw0a42ErQ7hQRA=";
  };
  cargoHash = "sha256-eiaiEqsJfraSCf4E1+bCgDIqymLdNpfQbDZO2RDYxEs=";

  postInstall = ''
    install -Dm644 way-secure.1 "$out/share/man/man1/way-secure.1"
  '';

  meta = {
    description = "Helper to create Wayland security contexts";
    homepage = "https://git.sr.ht/~whynothugo/way-secure";
    license = lib.licenses.isc;
    mainProgram = "way-secure";
    platforms = lib.platforms.linux;
  };
}

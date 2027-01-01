# Built by lib.sh with scout's own nixpkgs, so the harness needs nothing beyond nix.
let
  lock = (builtins.fromJSON (builtins.readFile ../../../flake.lock)).nodes;
  nixpkgs = builtins.fetchTree lock.${lock.root.inputs.nixpkgs}.locked;
  pkgs = import nixpkgs { };
in
pkgs.rustPlatform.buildRustPackage {
  pname = "harness-input";
  version = "0.1.0";
  src = pkgs.lib.fileset.toSource {
    root = ./.;
    fileset = pkgs.lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
    ];
  };
  cargoLock.lockFile = ./Cargo.lock;
}

# bubblewrap from scout's own nixpkgs, for machines without it on PATH.
let
  lock = (builtins.fromJSON (builtins.readFile ../../flake.lock)).nodes;
  nixpkgs = builtins.fetchTree lock.${lock.root.inputs.nixpkgs}.locked;
in
(import nixpkgs { }).bubblewrap

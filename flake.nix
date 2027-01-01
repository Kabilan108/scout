{
  description = "scout: a keyboard-first, ranger-style file manager for Wayland, built on Qt 6";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  # Only the flake checks use it, to evaluate the home-manager module.
  inputs.home-manager = {
    url = "github:nix-community/home-manager";
    inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs =
    {
      self,
      nixpkgs,
      home-manager,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
      commit = self.shortRev or self.dirtyShortRev or "unknown";
    in
    {
      overlays.default = final: prev: {
        scout = final.callPackage ./package.nix { inherit commit; };
        scout-rune = final.callPackage ./package-rune.nix { inherit commit; };
      };

      homeManagerModules.default = import ./nix/hm-module.nix self;
      homeModules.default = self.homeManagerModules.default;

      packages = forAllSystems (pkgs: {
        scout = pkgs.callPackage ./package.nix { inherit commit; };
        scout-rune = pkgs.callPackage ./package-rune.nix { inherit commit; };
        default = self.packages.${pkgs.stdenv.hostPlatform.system}.scout;
      });

      apps = forAllSystems (pkgs: {
        default = {
          type = "app";
          program = "${self.packages.${pkgs.stdenv.hostPlatform.system}.scout}/bin/scout";
        };
      });

      checks = forAllSystems (
        pkgs:
        {
          inherit (self.packages.${pkgs.stdenv.hostPlatform.system}) scout scout-rune;
        }
        // import ./nix/checks.nix { inherit self home-manager pkgs; }
      );

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.scout ];
          # sway, grim, wtype, dbus and the portal run tools/harness; tools/bench also needs the rest.
          packages = with pkgs; [
            clang-tools
            dbus
            gdb
            perf
            (lib.getBin glib)
            grim
            imagemagick
            poppler-utils
            python3
            socat
            sway
            wl-clipboard
            wtype
          ];
          SCOUT_XDP = "${pkgs.xdg-desktop-portal}/libexec/xdg-desktop-portal";
          SCOUT_MIME_DIR = "${pkgs.shared-mime-info}/share";
          # The one font of every benchmark run.
          SCOUT_BENCH_FONTS = pkgs.makeFontsConf { fontDirectories = [ pkgs.dejavu_fonts ]; };
          # The harness hides the user's fontconfig, so it brings the layered theme's fonts.
          SCOUT_FONTS = pkgs.makeFontsConf {
            fontDirectories = [
              pkgs.dejavu_fonts
              pkgs.inter
              (pkgs.ibm-plex.override { families = [ "mono" ]; })
            ];
          };
          shellHook = ''
            export QT_PLUGIN_PATH="${pkgs.qt6.qtbase}/${pkgs.qt6.qtbase.qtPluginPrefix}:${pkgs.qt6.qtwayland}/${pkgs.qt6.qtbase.qtPluginPrefix}:${pkgs.qt6.qtsvg}/${pkgs.qt6.qtbase.qtPluginPrefix}:${pkgs.qt6.qtimageformats}/${pkgs.qt6.qtbase.qtPluginPrefix}:${pkgs.kdePackages.kimageformats}/${pkgs.qt6.qtbase.qtPluginPrefix}"
          '';
        };

        # Builds, lints and tests the Rust version, with what its package sets for the tests.
        rune = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.scout-rune ];
          packages = with pkgs; [
            clippy
            dbus
            just
            poppler-utils
            rustfmt
          ];
          LD_LIBRARY_PATH = self.packages.${pkgs.stdenv.hostPlatform.system}.scout-rune.libraries;
          SCOUT_MIME_DIR = "${pkgs.shared-mime-info}/share";
          XDG_DATA_DIRS = "${pkgs.shared-mime-info}/share";
        };
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt);
    };
}

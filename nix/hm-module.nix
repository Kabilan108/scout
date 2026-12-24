# programs.scout for home-manager. `self` is this flake.
self:
{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.programs.scout;
  generator = import ./config.nix { inherit lib; };
  # nixpkgs has an unrelated `scout`; only take pkgs.scout if this flake's overlay put it there.
  overlayScout = (pkgs.scout or { }).scoutFileManager or false;
  configText = generator.toConfig { 
    inherit (cfg)
      settings
      actions
      menu
      bookmarks
      keybindings
      extraConfig
      ;
  };
  hasConfig =
    cfg.settings != { }
    || cfg.actions != { }
    || cfg.menu != null
    || cfg.bookmarks != { }
    || cfg.keybindings != { }
    || cfg.extraConfig != "";
in
{
  options.programs.scout = {
    enable = lib.mkEnableOption "scout, a keyboard-first file manager";

    package = lib.mkOption {
      type = lib.types.package;
      default = if overlayScout then pkgs.scout else self.packages.${pkgs.stdenv.hostPlatform.system}.scout;
      defaultText = lib.literalExpression "pkgs.scout from scout's overlay, else scout.packages.\${system}.scout";
      description = "The scout package to install.";
    };

    settings = lib.mkOption {
      type =
        with lib.types;
        attrsOf (oneOf [
          bool
          int
          float
          str
        ]);
      default = { };
      example = {
        hidden = true;
        sort = "modified";
        font = "JetBrains Mono";
        font-size = 11;
        editor = "nvim";
      };
      description = "`set` options for scout.conf.";
    };

    actions = lib.mkOption {
      type = lib.types.attrsOf (
        lib.types.submodule {
          options = {
            label = lib.mkOption {
              type = lib.types.str;
              description = "Text in the right-click menu.";
            };
            command = lib.mkOption {
              type = with lib.types; either str (nonEmptyListOf str);
              description = "Program and arguments, as a command line or a list. The selected paths are appended.";
            };
            icon = lib.mkOption {
              type = with lib.types; nullOr (either path str);
              default = null;
              description = "Image shown left of the label, such as an SVG.";
            };
            filesOnly = lib.mkEnableOption "refusing to run when a folder is selected";
            confirm = lib.mkEnableOption "asking before it runs";
            copyOutput = lib.mkEnableOption "copying what it prints to the clipboard";
          };
        }
      );
      default = { };
      example = lib.literalExpression ''
        {
          share = {
            label = "Share on PageBin";
            command = "share-pagebin";
            icon = ./share.svg;
            filesOnly = true;
            confirm = true;
            copyOutput = true;
          };
        }
      '';
      description = "Programs in the right-click menu that run on the selected files.";
    };

    menu = lib.mkOption {
      type = with lib.types; nullOr (nonEmptyListOf str);
      default = null;
      example = [
        "open"
        "open-with"
        "|"
        "actions"
        "|"
        "copy"
        "cut"
        "paste"
      ];
      description = "Right-click menu items in order; anything left out is hidden. null keeps the default menu.";
    };

    bookmarks = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      example = {
        w = "~/work";
        n = "~/notes";
      };
      description = "Each key becomes `g<key>`, going to the folder.";
    };

    keybindings = lib.mkOption {
      type = lib.types.attrsOf (lib.types.nullOr lib.types.str);
      default = { };
      example = {
        "<C-t>" = "terminal";
        q = null;
      };
      description = "Keys mapped to a command line; null removes a default binding.";
    };

    extraConfig = lib.mkOption {
      type = lib.types.lines;
      default = "";
      description = "Lines appended to scout.conf as they are.";
    };
  };

  config = lib.mkIf cfg.enable {
    home.packages = [ cfg.package ];
    # Left alone when nothing is configured, so a hand-written scout.conf survives.
    xdg.configFile."scout/scout.conf" = lib.mkIf hasConfig {
      source = generator.validate {
        inherit pkgs;
        inherit (cfg) package;
        text = configText;
      };
    };
  };
}

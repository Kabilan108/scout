# The Rust and Rune build of scout. It installs the same files as package.nix, so only one of the two can be on PATH.
{
  lib,
  rustPlatform,
  makeWrapper,
  patchelf,
  pkg-config,
  dav1d,
  dbus,
  ffmpegthumbnailer,
  fontconfig,
  libarchive,
  libheif,
  libxkbcommon,
  poppler-utils,
  shared-mime-info,
  vulkan-loader,
  wayland,
  xdg-utils,
  zstd,
  # Shown by `scout --version` and in scout.log; the flake passes its revision.
  commit ? "unknown",
}:

let
  # Rune opens these when it runs.
  libraries = lib.makeLibraryPath [
    dav1d
    fontconfig
    libheif
    libxkbcommon
    vulkan-loader
    wayland
  ];

  common = {
    version = (lib.importTOML ./rust/Cargo.toml).workspace.package.version;
    sourceRoot = "source/rust";
    cargoLock = {
      lockFile = ./rust/Cargo.lock;
      allowBuiltinFetchGit = true;
    };
    buildInputs = [ libarchive ];
    cargoBuildFlags = [
      "--package"
      "scout-app"
      "--bin"
      "scout"
    ];
    # Crash backtraces in scout.log need the function names.
    dontStrip = true;
  };

  # Rune and every other crate, compiled for the program and for its tests around empty crates of scout.
  # Only a change to a Cargo.toml, to Cargo.lock or to rust/vendor builds them again.
  dependencies = rustPlatform.buildRustPackage (
    common
    // {
      pname = "scout-rune-dependencies";
      src = lib.fileset.toSource {
        root = ./.;
        fileset = lib.fileset.unions [
          ./rust/Cargo.lock
          ./rust/Cargo.toml
          (lib.fileset.fileFilter (file: file.name == "Cargo.toml") ./rust/crates)
          ./rust/vendor
        ];
      };
      nativeBuildInputs = [
        pkg-config
        zstd
      ];
      postPatch = ''
        for crate in crates/*; do
          mkdir "$crate/src"
          touch "$crate/src/lib.rs"
          echo 'fn main() {}' | tee "$crate/build.rs" > "$crate/src/main.rs"
        done
      '';
      # An archive, since Cargo goes by the times of files and the store resets them.
      installPhase = ''
        mkdir $out
        find target -name '*scout*' -prune -exec rm -r {} +
        tar --zstd -cf $out/target.tar.zst target
      '';
      dontFixup = true;
    }
  );
in
rustPlatform.buildRustPackage (
  common
  // {
    pname = "scout-rune";

    src = lib.fileset.toSource {
      root = ./.;
      fileset = lib.fileset.unions [
        ./data
        ./rust/Cargo.lock
        ./rust/Cargo.toml
        ./rust/crates
        ./rust/golden
        ./rust/vendor
      ];
    };

    nativeBuildInputs = [
      makeWrapper
      patchelf
      pkg-config
      zstd
    ];
    # The copy of the crates' sources is new, and Cargo would take them for changed.
    preBuild = ''
      find "$NIX_BUILD_TOP/cargo-vendor-dir" -exec touch -h -d @1 {} +
      tar -xf ${dependencies}/target.tar.zst
    '';

    env.SCOUT_COMMIT = commit;
    env.SCOUT_PACKAGED_MIME = "${shared-mime-info}/share";

    cargoTestFlags = [ "--no-fail-fast" ];
    # The sandbox refuses setuid bits, starts everything with other signals and open files, and has no /usr.
    checkFlags = map (test: "--skip=${test}") [
      "a_new_program_has_no_blocked_or_ignored_signals"
      "copies_keep_exact_modes_and_attributes"
      "copies_keep_modes_times_and_symlinks"
      "programs_get_none_of_scouts_open_files"
      "unusual_pastes_match_qt"
    ];
    nativeCheckInputs = [
      dbus
      poppler-utils
    ];
    preCheck = ''
      export HOME=$(mktemp -d) LD_LIBRARY_PATH=${libraries}
      export SCOUT_MIME_DIR=${shared-mime-info}/share XDG_DATA_DIRS=${shared-mime-info}/share
    '';

    postInstall = ''
      install -Dm644 ../data/scout.desktop -t $out/share/applications
      substituteInPlace $out/share/applications/scout.desktop --replace-fail 'Qt;' ""
      install -Dm644 ../data/scout.portal -t $out/share/xdg-desktop-portal/portals
      mkdir -p $out/share/icons $out/share/dbus-1/services
      cp -r ../data/icons/hicolor $out/share/icons
      for service in org.freedesktop.FileManager1 org.freedesktop.impl.portal.desktop.scout; do
        substitute ../data/$service.service.in $out/share/dbus-1/services/$service.service \
          --subst-var-by CMAKE_INSTALL_FULL_BINDIR $out/bin
      done
    '';

    # In the binary itself, since programs started from scout would inherit LD_LIBRARY_PATH.
    postFixup = ''
      patchelf --add-rpath ${libraries} $out/bin/scout
      wrapProgram $out/bin/scout \
        --suffix PATH : ${
          lib.makeBinPath [
            ffmpegthumbnailer
            poppler-utils
            xdg-utils
          ]
        }
    '';

    # The home-manager module takes it for `programs.scout.package`, as it does package.nix.
    passthru = {
      scoutFileManager = true;
      inherit dependencies libraries;
    };

    meta = {
      description = "Keyboard-first, ranger-style file manager for Wayland, built on Rune";
      mainProgram = "scout";
      platforms = lib.platforms.linux;
      license = lib.licenses.mit;
    };
  }
)

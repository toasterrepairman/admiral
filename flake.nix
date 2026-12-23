{
  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    rust-overlay.url = "github:oxalica/rust-overlay";
  };

  outputs = {
    self,
    nixpkgs,
    flake-utils,
    rust-overlay,
  } @ inputs:
    flake-utils.lib.eachDefaultSystem (system: let
      pkgs = import nixpkgs {
        inherit system;
        overlays = [(import rust-overlay)];
      };
      rust = pkgs.rust-bin.stable.latest.default.override {
        extensions = ["rust-src"];
      };
      rustPlatform = pkgs.makeRustPlatform {
        cargo = rust;
        rustc = rust;
      };

      # What admiral links against and needs at runtime: GTK 4 and libadwaita,
      # with the rest of the GTK stack behind them. Animated emotes are decoded
      # in the app itself, so there is no GStreamer, WebKit or video stack here.
      libraries = with pkgs; [
        cairo
        gdk-pixbuf
        graphene
        gtk4
        libadwaita
        pango
      ];

      # The font the chat is read in: Noto Sans, which the desktop's interface
      # font is set to and not every system carries. Without it fontconfig
      # substitutes DejaVu Sans without a word, with which the top of an `@`
      # came out cut off (TODO.md, 16). The whole Noto set is taken because
      # the binary cache serves it as is; a trimmed one has to be built from
      # the upstream source.
      font = pkgs.noto-fonts;
    in {
      packages.default = rustPlatform.buildRustPackage {
        pname = "admiral";
        version = "0.2.0";
        src = ./.;
        cargoLock.lockFile = ./Cargo.lock;

        nativeBuildInputs = with pkgs; [
          pkg-config
          wrapGAppsHook4
        ];
        buildInputs = libraries;

        # The wrapper adds what the app looks up at run time; a font is
        # looked up through the data directories, where fontconfig finds it.
        # The GL renderer is the default rather than Vulkan: with a full
        # VRAM budget the Vulkan path loses its device and then trips a
        # busy-present assert on the way down, where GL degrades to dropped
        # frames instead of an abort.
        preFixup = ''
          gappsWrapperArgs+=(--prefix XDG_DATA_DIRS : ${font}/share)
          gappsWrapperArgs+=(--prefix GSK_RENDERER : gl)
        '';

        # The suite's display tests need a running display server, which the
        # build sandbox has not; they run against Xvfb outside of the build.
        doCheck = false;

        postInstall = ''
          install -Dm644 resources/com.toasterrepair.Admiral.desktop -t $out/share/applications
          install -Dm644 resources/icon-admiral.png $out/share/icons/hicolor/512x512/apps/com.toasterrepair.Admiral.png
        '';

        meta = with pkgs.lib; {
          description = "A native Twitch chat viewer for GNOME";
          homepage = "https://github.com/toasterrepairman/admiral";
          license = licenses.gpl3Plus;
          platforms = platforms.all;
          mainProgram = "admiral";
        };
      };

      devShells.default = pkgs.mkShell {
        # A shell's packages are found by their data directories too.
        packages = [rust] ++ (with pkgs; [pkg-config]) ++ libraries ++ [font];
      };
    });
}

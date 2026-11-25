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

        # The suite's display tests need a running display server, which the
        # build sandbox has not; they run against Xvfb outside of the build.
        doCheck = false;

        postInstall = ''
          install -Dm644 resources/com.toasterrepair.Admiral.desktop -t $out/share/applications
          install -Dm644 resources/icon-admiral.png $out/share/icons/hicolor/1080x1080/apps/com.toasterrepair.Admiral.png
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
        packages = [rust] ++ (with pkgs; [pkg-config]) ++ libraries;
      };
    });
}

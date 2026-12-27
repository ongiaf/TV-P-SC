{
  description = "TV[P]SC — TVPaint and CLIP STUDIO PAINT project converter";

  # Use the channel archive instead of the GitHub API endpoint. This keeps
  # `nix flake lock` and `nix build .` usable in rate-limited environments.
  inputs.nixpkgs.url = "https://channels.nixos.org/nixpkgs-unstable/nixexprs.tar.xz";

  outputs = { self, nixpkgs }:
    let
      app = builtins.fromJSON (builtins.readFile ./nsh.json);
      systems = [ "aarch64-darwin" "x86_64-linux" "aarch64-linux" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system:
        f (import nixpkgs { inherit system; }));
    in {
      packages = forAllSystems (pkgs: {
        default = pkgs.rustPlatform.buildRustPackage {
          pname = "tvpsc";
          version = app.version;
          src = pkgs.lib.fileset.toSource {
            root = ./.;
            fileset = pkgs.lib.fileset.unions [
              ./Cargo.toml ./Cargo.lock ./build.rs ./src ./nsh.json ./icons ./app.tvpsc.desktop
            ];
          };
          cargoLock.lockFile = ./Cargo.lock;
          nativeBuildInputs = pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
            pkgs.pkg-config pkgs.wrapGAppsHook4
          ];
          buildInputs = pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.gtk4 ];
          # Keep csp-format's bundled SQLite with serialization support.
          preBuild = ''
            export LIBSQLITE3_SYS_USE_PKG_CONFIG=0
          '';
          postInstall = pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
            install -Dm644 app.tvpsc.desktop "$out/share/applications/${app.id}.desktop"
            install -Dm644 icons/tvpsc.svg "$out/share/icons/hicolor/scalable/apps/${app.id}.svg"
            install -Dm644 icons/tvpsc.png "$out/share/icons/hicolor/1024x1024/apps/${app.id}.png"
          '';
          # Sign only after stripping and Darwin fixups. The bundle contains
          # the executable itself so Finder copies work outside the Nix store.
          postFixup = pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isDarwin ''
            bundle="$out/Applications/${app.name}.app"
            mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources"
            install -m644 icons/tvpsc.icns "$bundle/Contents/Resources/tvpsc.icns"
            mv "$out/bin/tvpsc" "$bundle/Contents/MacOS/tvpsc"
            # Use the matching macOS system library rather than a store path.
            install_name_tool -change "${pkgs.libiconv}/lib/libiconv.2.dylib" \
              /usr/lib/libiconv.2.dylib "$bundle/Contents/MacOS/tvpsc"
            cp ${pkgs.writeText "Info.plist" (pkgs.lib.generators.toPlist { escape = true; } {
              CFBundleExecutable = "tvpsc";
              CFBundleIconFile = "tvpsc.icns";
              CFBundleIdentifier = app.id;
              CFBundleName = app.name;
              CFBundleDisplayName = app.name;
              CFBundlePackageType = "APPL";
              CFBundleInfoDictionaryVersion = "6.0";
              CFBundleShortVersionString = app.version;
              CFBundleVersion = toString app.build;
              NSHighResolutionCapable = true;
              NSPrincipalClass = "NSApplication";
            })} "$bundle/Contents/Info.plist"
            ${pkgs.rcodesign}/bin/rcodesign sign "$bundle"
            ln -s "../Applications/${app.name}.app/Contents/MacOS/tvpsc" "$out/bin/tvpsc"
          '';
          meta.mainProgram = "tvpsc";
        };
      });
      apps = forAllSystems (pkgs: {
        default = {
          type = "app";
          program = "${self.packages.${pkgs.system}.default}/bin/tvpsc";
        };
      });
    };
}

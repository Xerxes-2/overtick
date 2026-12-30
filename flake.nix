{
  description = "overtick: deterministic Screeps engine, SDK, private server, and compio+Parquet blackbox collector";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    crane.url = "github:ipetkov/crane";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      crane,
      rust-overlay,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      forAllSystems =
        f:
        nixpkgs.lib.genAttrs systems (
          system:
          f (
            import nixpkgs {
              inherit system;
              overlays = [ rust-overlay.overlays.default ];
            }
          )
        );
      mkCrate =
        pkgs: args:
        let
          inherit (pkgs) lib;
          craneLib = (crane.mkLib pkgs).overrideToolchain (
            p: p.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml
          );
          inherit ((lib.importTOML ./Cargo.toml).workspace.package) version;
          sourceWithout =
            isExcluded:
            lib.cleanSourceWith {
              name = "source";
              src = ./.;
              filter =
                path: type:
                !isExcluded (lib.removePrefix (toString ./. + "/") (toString path))
                && lib.cleanSourceFilter path type;
            };
          isUnused =
            rel:
            lib.any (dir: lib.hasPrefix dir rel) [
              "oracle"
              "target"
              ".scratch"
            ];
          ownCrates = lib.filter (p: !(p ? source)) (lib.importTOML ./Cargo.lock).package;
          lockEntry = v: p: "name = \"${p.name}\"\nversion = \"${v}\"\n";
          common = args // {
            strictDeps = true;
            # `scripts/check.sh` runs the tests; here they would compile everything a second time,
            # and the sandbox has no CA certificates for them.
            doCheck = false;
            cargoVendorDir = craneLib.vendorCargoDeps { cargoLock = ./Cargo.lock; };
          };
          # A release changes every version of ours, so the layer of dependencies sees none:
          # Cargo takes a missing one as 0.0.0.
          isOwnVersion =
            path:
            let
              key = lib.concatStringsSep "." path;
            in
            lib.elem key [
              "package.version"
              "workspace.package.version"
            ]
            || (lib.hasPrefix "workspace.dependencies.overtick-" key && lib.hasSuffix ".version" key);
          dependencies = craneLib.buildDepsOnly (
            common
            // {
              version = "0.0.0";
              dummySrc = craneLib.mkDummySrc {
                src = sourceWithout (rel: isUnused rel || rel == "Cargo.lock" || lib.hasSuffix "/fixtures" rel);
                cargoLock = pkgs.writeText "Cargo.lock" (
                  builtins.replaceStrings (map (lockEntry version) ownCrates) (map (lockEntry "0.0.0") ownCrates) (
                    builtins.readFile ./Cargo.lock
                  )
                );
                cleanCargoTomlFilter = path: craneLib.filters.cargoTomlDefault path && !isOwnVersion path;
              };
            }
          );
        in
        craneLib.buildPackage (
          common
          // {
            inherit version;
            src = sourceWithout isUnused;
            cargoArtifacts = dependencies;
          }
        );
      mkBlackbox =
        pkgs: features:
        mkCrate pkgs {
          pname = if features == [ ] then "overtick-blackbox" else "overtick-blackbox-replay";
          cargoExtraArgs =
            "--locked -p overtick-blackbox"
            + pkgs.lib.optionalString (features != [ ]) " --features ${pkgs.lib.concatStringsSep "," features}";
          nativeBuildInputs = [ pkgs.pkg-config ];
          buildInputs = [
            pkgs.zstd
          ]
          ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [
            pkgs.apple-sdk
          ];
          env.ZSTD_SYS_USE_PKG_CONFIG = "1";
          meta = with pkgs.lib; {
            description = "24/7 compio + Parquet Screeps wire blackbox collector";
            license = licenses.mit;
            mainProgram = "overtick-blackbox";
          };
        };
      # The `v8` build script would download this, which the Nix sandbox forbids.
      v8Archive =
        pkgs:
        let
          target = pkgs.stdenv.hostPlatform.rust.rustcTarget;
          lock = pkgs.lib.importTOML ./Cargo.lock;
          version = (pkgs.lib.findFirst (p: p.name == "v8") null lock.package).version;
          # As in `overtick-runtime-v8/Cargo.toml`.
          suffix = if target == "aarch64-unknown-linux-gnu" then "" else "_ptrcomp";
          file = "librusty_v8${suffix}_release_${target}.a.gz";
        in
        pkgs.fetchurl {
          # With the version in its name, a stale hash fails instead of reusing the old file.
          name = "v8-${version}-${file}";
          url = "https://github.com/denoland/rusty_v8/releases/download/v${version}/${file}";
          hash =
            {
              x86_64-unknown-linux-gnu = "sha256-njN4erpj35q+LiWrh5sRCGGrtY39BjIosqvopiGJc3U=";
              aarch64-unknown-linux-gnu = "sha256-y6CEKDhcvNf2Lg69R2RqZWVjctbnYjVvchLLDV36++c=";
              x86_64-apple-darwin = "sha256-J+6JO12ilvlbEVJlYhBaGDYkdqn2/yMweH5ldoEsEVk=";
              aarch64-apple-darwin = "sha256-tBUY3/ls1YpMHkukZxqOBcvfjiNUUY05sLLu8bJzTqs=";
            }
            .${target};
        };
      mkServer =
        pkgs:
        mkCrate pkgs {
          pname = "overtick";
          cargoExtraArgs = "--locked -p overtick";
          env.RUSTY_V8_ARCHIVE = v8Archive pkgs;
          meta = with pkgs.lib; {
            description = "Screeps private server and simulator";
            license = licenses.mit;
            mainProgram = "overtick";
          };
        };
    in
    {
      packages = forAllSystems (pkgs: rec {
        overtick = mkServer pkgs;
        overtick-blackbox = mkBlackbox pkgs [ ];
        overtick-blackbox-replay = mkBlackbox pkgs [ "replay" ];
        default = overtick-blackbox;
      });

      nixosModules = rec {
        overtick = import ./nix/server-module.nix { inherit self; };
        overtick-blackbox = import ./nix/blackbox-module.nix { inherit self; };
        default = overtick-blackbox;
      };
    };
}

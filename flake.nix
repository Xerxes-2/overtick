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
          lockEntry = p: v: "name = \"${p.name}\"\nversion = \"${v}\"\n";
          common = args // {
            strictDeps = true;
            # `scripts/check.sh` runs the tests; here they would compile everything a second time,
            # and the sandbox has no CA certificates for them.
            doCheck = false;
            cargoVendorDir = craneLib.vendorCargoDeps { cargoLock = ./Cargo.lock; };
          };
          # A release changes versions of ours, so the layer of dependencies sees none:
          # Cargo takes a missing one as 0.0.0.
          isOwnVersion =
            path:
            let
              key = lib.concatStringsSep "." path;
            in
            lib.elem key [
              "package.version"
              "workspace.package.version"
              "dependencies.overtick-engine.version"
            ]
            || (lib.hasPrefix "workspace.dependencies.overtick-" key && lib.hasSuffix ".version" key);
          dependencies = craneLib.buildDepsOnly (
            common
            // {
              version = "0.0.0";
              dummySrc = craneLib.mkDummySrc {
                src = sourceWithout (rel: isUnused rel || rel == "Cargo.lock" || lib.hasSuffix "/fixtures" rel);
                cargoLock = pkgs.writeText "Cargo.lock" (
                  builtins.replaceStrings (map (p: lockEntry p p.version) ownCrates) (map (p: lockEntry p "0.0.0") ownCrates) (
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
            src = sourceWithout isUnused;
            cargoArtifacts = dependencies;
          }
        );
      mkBlackbox =
        pkgs: features:
        mkCrate pkgs {
          pname = if features == [ ] then "overtick-blackbox" else "overtick-blackbox-replay";
          inherit ((pkgs.lib.importTOML ./Cargo.toml).workspace.package) version;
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
      # What the `v8` build script would download, which the Nix sandbox forbids. On Linux it is our
      # build of a newer V8 patch release, see its `OVERTICK.md`.
      v8Env =
        pkgs:
        let
          target = pkgs.stdenv.hostPlatform.rust.rustcTarget;
          lock = pkgs.lib.importTOML ./Cargo.lock;
          version = (pkgs.lib.findFirst (p: p.name == "v8") null lock.package).version;
          release =
            if pkgs.stdenv.hostPlatform.isLinux then
              "Xerxes-2/rusty_v8/releases/download/v${version}-overtick.3"
            else
              "denoland/rusty_v8/releases/download/v${version}";
          fetch =
            file: hash:
            pkgs.fetchurl {
              # With the release in its name, a stale hash fails instead of reusing the old file.
              name = "${baseNameOf release}-${file}";
              url = "https://github.com/${release}/${file}";
              inherit hash;
            };
          archive = fetch "librusty_v8_ptrcomp_release_${target}.a.gz";
          # The crate has none for arm64 Linux.
          binding = fetch "src_binding_ptrcomp_release_${target}.rs" "sha256-rL0rjttk2Q6TNHRhwB3c7LJDyiuguBznct7klKceEdE=";
        in
        {
          x86_64-unknown-linux-gnu = {
            RUSTY_V8_ARCHIVE = archive "sha256-C7NJO/QcpGH1PkrBQaW0S/Z0af102ds0xrGCtNSEw9I=";
            RUSTY_V8_SRC_BINDING_PATH = binding;
          };
          aarch64-unknown-linux-gnu = {
            RUSTY_V8_ARCHIVE = archive "sha256-kWChTH/q7p7oXScj/Bh92LjRQMdX+12J7azWBVVAb7c=";
            RUSTY_V8_SRC_BINDING_PATH = binding;
          };
          x86_64-apple-darwin.RUSTY_V8_ARCHIVE = archive "sha256-J+6JO12ilvlbEVJlYhBaGDYkdqn2/yMweH5ldoEsEVk=";
          aarch64-apple-darwin.RUSTY_V8_ARCHIVE = archive "sha256-tBUY3/ls1YpMHkukZxqOBcvfjiNUUY05sLLu8bJzTqs=";
        }
        .${target};
      mkServer =
        pkgs:
        mkCrate pkgs {
          pname = "overtick";
          inherit ((pkgs.lib.importTOML ./overtick/Cargo.toml).package) version;
          cargoExtraArgs = "--locked -p overtick --features pointer-compression";
          env = v8Env pkgs;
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

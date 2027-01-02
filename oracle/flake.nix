{
  description = "overtick oracle: official Screeps engine, driver and storage for differential tests";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs =
    { nixpkgs, ... }:
    let
      forAllSystems = nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" "x86_64-darwin" "aarch64-darwin" ];
      modulesFor =
        pkgs:
        let
          nodejs = pkgs.nodejs_26;
          npm =
            name: version: hash:
            pkgs.fetchurl {
              url = "https://registry.npmjs.org/${name}/-/${baseNameOf name}-${version}.tgz";
              inherit hash;
            };
          lockModules = pkgs.importNpmLock.buildNodeModules {
            npmRoot = ./.;
            inherit nodejs;
          };
          driver = npm "@screeps/driver" "5.3.0" "sha512-rDFIfQuP7djgKZssBrvfaEb1kooOzxJ5GySia7DDA/wpIes6qmlK2rDHmcysM3iC5w1ey3eTK1tCIaVpQ/J5Fg==";
          backend = npm "@screeps/backend" "3.3.3" "sha512-yfkafxZ3wknPVRaBuHI/vH9Jg9DZqahxNL4LFMjRhlIUaB4grJLPBaRTBibqqUAKjq9ANCUSz1ukmIDBPTXkcA==";
          storage = npm "@screeps/storage" "5.1.4" "sha512-I4dYEC4kMid1wpQVlx0iQrY4dYxRU8GAEKfey2/KlSCBZwFDUpWgupp8ePXkABvdq3714rIt4NDwA0PusNEmrA==";
          lokijs = npm "lokijs" "1.5.12" "sha512-Q5ALD6JiS6xAUWCwX3taQmgwxyveCtIIuL08+ml0nHwT3k0S/GIFJN+Hd38b1qYIMaE5X++iqsqWVksz7SYW+Q==";
          nan = npm "nan" "2.30.0" "sha512-P5mokDkSvCGBz6mZDD/2l+w9QoICRXdCyZ9ONGmTePr40oihJg3Kpn0YU3twKd6PJnwSlLBWNQeOT6yWEV2c4A==";
        in
        pkgs.stdenv.mkDerivation {
          name = "overtick-oracle-modules";
          dontUnpack = true;
          nativeBuildInputs = [
            nodejs
            # nixpkgs' node-gyp wrapper pins npm_config_nodedir to its own nodejs.
            (pkgs.node-gyp.override { inherit nodejs; })
            pkgs.python3
          ];
          buildPhase = ''
            export HOME=$TMPDIR
            unpackTo() { mkdir -p "$2" && tar xzf "$1" -C "$2" --strip-components=1; }
            m=$out/node_modules
            mkdir -p $out
            cp -r ${lockModules}/node_modules $m
            chmod -R u+w $m
            unpackTo ${storage} $m/@screeps/storage
            # Only lib/game/api/badge.js is used (it needs just lodash 3, already present).
            unpackTo ${backend} $m/@screeps/backend
            unpackTo ${lokijs} $m/lokijs
            # Only the processor-side pieces of the driver are used: lib/bulk.js,
            # lib/path-finder.js and the native pathfinder (no isolated-vm runtime).
            unpackTo ${driver} $m/@screeps/driver
            unpackTo ${nan} $m/@screeps/driver/node_modules/nan
            (cd $m/@screeps/driver/native && node-gyp rebuild)
            rm -rf $m/@screeps/driver/native/build/Release/obj.target
          '';
          dontInstall = true;
          passthru = { inherit nodejs; };
        };
    in
    {
      packages = forAllSystems (system: {
        default = modulesFor nixpkgs.legacyPackages.${system};
      });
      devShells = forAllSystems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          modules = modulesFor pkgs;
          # Pinned: other releases report different duplicates.
          rustqual = pkgs.rustPlatform.buildRustPackage rec {
            pname = "rustqual";
            version = "1.12.1";
            src = pkgs.fetchCrate {
              inherit pname version;
              hash = "sha256-3Ldw8byUIfr3O16Bb5jqnZxhjwaEyw+b52zHTZBrs6A=";
            };
            cargoHash = "sha256-qb8ezR6unXcp/zE64pCQEtDAilKeBNVxg2xNm6eQp3g=";
            doCheck = false;
          };
          # nixpkgs trails the releases that read the newest rustdoc format.
          semverChecks = pkgs.rustPlatform.buildRustPackage rec {
            pname = "cargo-semver-checks";
            version = "0.52.0";
            src = pkgs.fetchCrate {
              inherit pname version;
              hash = "sha256-oAA9Cgo2OuPu4v4mGYwGpBr0TZm1499jAWoFE78tDXA=";
            };
            cargoHash = "sha256-h8HMTs2OUFQWsA912MXIP1+kaY2Wu2TConcl2S7jOiA=";
            doCheck = false;
          };
        in
        {
          default = pkgs.mkShell {
            packages = [
              modules.nodejs
              pkgs.cargo-nextest
              rustqual
              semverChecks
            ];
            # `node` on PATH is the one the native pathfinder was built against.
            shellHook = ''
              link="$(git rev-parse --show-toplevel)/oracle/node_modules"
              if [ -e "$link" ] && [ ! -L "$link" ]; then
                echo "oracle/node_modules is a real directory; remove it to use the nix-built modules" >&2
              else
                ln -sfn ${modules}/node_modules "$link"
              fi
            '';
          };
        }
      );
    };
}

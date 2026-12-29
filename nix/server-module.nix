{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.overtick;
in
{
  options.services.overtick = {
    enable = lib.mkEnableOption "the overtick Screeps private server";

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.overtick;
      description = "The overtick package to run.";
    };

    address = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1";
      example = "0.0.0.0";
      description = "IP address to listen on; an IPv6 one goes in brackets.";
    };

    port = lib.mkOption {
      type = lib.types.port;
      default = 21025;
      description = "TCP port to listen on.";
    };

    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Open the port on every interface. Anyone who can reach it can register.";
    };

    environmentFile = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      example = "/run/secrets/overtick.env";
      description = "File with a `STEAM_KEY=...` line, needed for Steam sign-in (compatible with sops-nix / agenix).";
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
      default = {
        sector = true;
        director = true;
        tick-ms = 1000;
      };
      example = {
        sectors = "2x2";
        seed = 7;
        director = true;
        tick-ms = 500;
      };
      description = "Flags of `overtick serve`, without the dashes. Setting any replaces all the defaults.";
    };
  };

  config = lib.mkIf cfg.enable {
    # For `overtick admin`.
    environment.systemPackages = [ cfg.package ];

    networking.firewall.allowedTCPPorts = lib.mkIf cfg.openFirewall [ cfg.port ];

    systemd.services.overtick = {
      description = "overtick Screeps private server";
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      wantedBy = [ "multi-user.target" ];
      # A stop and a start would close the port that systemd holds during a restart.
      stopIfChanged = false;

      serviceConfig = {
        DynamicUser = true;
        StateDirectory = "overtick";
        StateDirectoryMode = "0700";
        EnvironmentFile = lib.mkIf (cfg.environmentFile != null) cfg.environmentFile;
        Restart = "on-failure";
        RestartSec = "5s";
        # One per open connection; the usual 1024 is soon reached by clients that never close theirs.
        LimitNOFILE = 65536;
        FileDescriptorStoreMax = 1;
        # Without memory, the system ends the process of a bot first, not a reason to stop them all.
        OOMPolicy = "continue";
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ExecStart = lib.escapeShellArgs (
          [
            (lib.getExe cfg.package)
            "serve"
            "--bind"
            "${cfg.address}:${toString cfg.port}"
            "--db"
            "/var/lib/overtick/world.redb"
          ]
          ++ lib.cli.toCommandLineGNU { } cfg.settings
        );
      };
    };
  };
}

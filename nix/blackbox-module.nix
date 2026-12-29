{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.overtick-blackbox;
  defaultPkg = self.packages.${pkgs.stdenv.hostPlatform.system}.overtick-blackbox;
in
{
  options.services.overtick-blackbox = {
    enable = lib.mkEnableOption "24/7 compio + Parquet Screeps wire blackbox collector";

    package = lib.mkOption {
      type = lib.types.package;
      default = defaultPkg;
      description = "The overtick-blackbox package to run.";
    };

    apiUrl = lib.mkOption {
      type = lib.types.str;
      default = "https://screeps.com/season";
      description = "Screeps HTTP API base URL.";
    };

    shard = lib.mkOption {
      type = lib.types.str;
      default = "shardSeason";
      description = "Target shard name.";
    };

    sinkRoom = lib.mkOption {
      type = lib.types.str;
      description = "Room name used as the RoomVisual telemetry sink (the bot's `BlackboxConfig` names the same).";
    };

    tokenFile = lib.mkOption {
      type = lib.types.path;
      description = "Path to a file containing the Screeps API token (compatible with sops-nix / agenix).";
    };

    dataDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/overtick-blackbox";
      description = "Directory for WAL, Parquet archives, and cached terrains.";
    };

    flushTicks = lib.mkOption {
      type = lib.types.ints.positive;
      default = 1000;
      description = "Number of ticks buffered before flushing a finalized Parquet file.";
    };

    maxDays = lib.mkOption {
      type = lib.types.ints.unsigned;
      default = 7;
      description = "Retention window in days (0 disables age-based pruning).";
    };

    maxBytes = lib.mkOption {
      type = lib.types.ints.unsigned;
      default = 2147483648;
      description = "Maximum total bytes retained for Parquet tick archives (0 disables size pruning).";
    };

    httpListen = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "127.0.0.1:9140";
      description = "Optional read-only HTTP bind address for /health, /index, /slice, and /terrain.";
    };

    triggerKeyframe = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Trigger an on-demand bot keyframe upon WebSocket connect or tick gap.";
    };
  };

  config = lib.mkIf cfg.enable {
    systemd.services.overtick-blackbox = {
      description = "overtick Screeps wire blackbox collector";
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      wantedBy = [ "multi-user.target" ];

      serviceConfig = {
        DynamicUser = true;
        StateDirectory = "overtick-blackbox";
        LoadCredential = "screeps-token:${cfg.tokenFile}";
        Restart = "always";
        RestartSec = "5s";
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
      }
      // lib.optionalAttrs (cfg.dataDir != "/var/lib/overtick-blackbox") {
        ReadWritePaths = [ cfg.dataDir ];
      }
      // {
        ExecStart = lib.escapeShellArgs (
          [
            "${lib.getExe cfg.package}"
            "collect"
            "--api-url"
            cfg.apiUrl
            "--shard"
            cfg.shard
            "--sink-room"
            cfg.sinkRoom
            "--token-file"
            "%d/screeps-token"
            "--data-dir"
            cfg.dataDir
            "--flush-ticks"
            (toString cfg.flushTicks)
            "--max-days"
            (toString cfg.maxDays)
            "--max-bytes"
            (toString cfg.maxBytes)
            "--trigger-keyframe=${lib.boolToString cfg.triggerKeyframe}"
          ]
          ++ lib.optionals (cfg.httpListen != null) [
            "--http-listen"
            cfg.httpListen
          ]
        );
      };
    };
  };
}

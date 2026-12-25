{ config, lib, pkgs, ... }:
let
  cfg = config.services.cheetah-shell;
  activateSession = pkgs.writeShellScript "cheetah-activate-session" ''
    set -eu
    ${pkgs.dbus}/bin/dbus-update-activation-environment --systemd WAYLAND_DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE
    exec ${pkgs.systemd}/bin/systemctl --user start cheetah-session.target
  '';
in {
  options.services.cheetah-shell = {
    enable = lib.mkEnableOption "the Cheetah Wayland session on tty1";
    user = lib.mkOption { type = lib.types.str; description = "Local user that owns the session."; };
    package = lib.mkOption { type = lib.types.package; description = "Cheetah shell package."; };
    appScopes = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Launch applications in per-session user scopes for targeted file cache reclaim and cleanup on logout.";
    };
    restoreTasks = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Keep launchable desktop entry IDs for manual reopening after session restart.";
    };
    locker = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      description = "Trusted ext-session-lock executable for explicit logind Lock requests. Must run in the foreground and handle authentication.";
    };
    pinSocket = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      description = "Socket of the service that checks the PIN of the wake cover (docs/0022-pin.md). Without it there is no PIN.";
    };
    otherSystem = lib.mkOption {
      type = lib.types.nullOr (lib.types.submodule {
        options = {
          name = lib.mkOption { type = lib.types.str; description = "What Settings calls it."; };
          service = lib.mkOption {
            type = lib.types.strMatching ".*\\.service";
            description = "Systemd service that makes it start next and restarts the machine. The user of the session must be allowed to start it (polkit).";
          };
        };
      });
      default = null;
      description = "Another operating system on the same phone, for a page in Settings.";
    };
    fingerSocket = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      description = "Socket of the service that looks for a finger on the lock screen (docs/0028-finger.md). Needs a PIN.";
    };
    layerClients = lib.mkOption {
      type = lib.types.listOf lib.types.path;
      default = [];
      description = "Trusted layer-shell executables to start with a dedicated Wayland connection.";
    };
    startAtBoot = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Start Cheetah with the graphical target. Phosh remains available by starting phosh.service.";
    };
  };
  config = lib.mkIf cfg.enable {
    hardware.graphics.enable = true;
    xdg.portal = {
      enable = true;
      extraPortals = [ pkgs.xdg-desktop-portal-gtk ];
      config.cheetah.default = [ "gtk" ];
    };
    systemd.user.targets.cheetah-session = {
      description = "Cheetah graphical session";
      bindsTo = [ "graphical-session.target" ];
      before = [ "graphical-session.target" ];
    };
    environment.systemPackages = [ cfg.package pkgs.dconf pkgs.squeekboard ];
    systemd.services.phosh.wantedBy = lib.mkIf (cfg.startAtBoot && config.services.desktopManager.phosh.enable) (lib.mkForce []);
    systemd.services.cheetah-shell = {
      description = "Cheetah phone session";
      wantedBy = lib.optional cfg.startAtBoot "graphical.target";
      after = [ "systemd-user-sessions.service" "systemd-logind.service" ];
      conflicts = [ "getty@tty1.service" "phosh.service" ];
      environment = {
        LIBSEAT_BACKEND = "logind";
        CHEETAH_SYSTEMD_RUN = lib.mkIf cfg.appScopes "${pkgs.systemd}/bin/systemd-run";
        CHEETAH_RESTORE_TASKS = if cfg.restoreTasks then "1" else "0";
        CHEETAH_LOCKER = lib.mkIf (cfg.locker != null) (toString cfg.locker);
        CHEETAH_PIN_SOCKET = lib.mkIf (cfg.pinSocket != null) (toString cfg.pinSocket);
        CHEETAH_FINGER_SOCKET = lib.mkIf (cfg.fingerSocket != null) (toString cfg.fingerSocket);
        CHEETAH_OTHER_SYSTEM = lib.mkIf (cfg.otherSystem != null) "${cfg.otherSystem.service} ${cfg.otherSystem.name}";
        CHEETAH_LAYER_CLIENTS = lib.mkIf (cfg.layerClients != []) (lib.concatMapStringsSep ":" toString cfg.layerClients);
        XDG_SESSION_TYPE = "wayland";
        XDG_CURRENT_DESKTOP = "Cheetah";
      };
      serviceConfig = {
        User = cfg.user;
        PAMName = "login";
        TTYPath = "/dev/tty1";
        StandardInput = "tty";
        StandardOutput = "journal";
        StandardError = "journal";
        ExecStart = "${pkgs.bash}/bin/bash -lc 'exec ${lib.getExe cfg.package} --drm -- ${activateSession}'";
        ExecStopPost = "-+${pkgs.systemd}/bin/systemctl --machine=${cfg.user}@.host --user stop cheetah-session.target";
        Restart = "on-failure";
        RestartSec = 2;
      };
    };
  };
}

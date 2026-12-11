{ config, lib, pkgs, ... }:
let
  cfg = config.services.cheetah-shell;
in {
  options.services.cheetah-shell = {
    enable = lib.mkEnableOption "the Cheetah Wayland session on tty1";
    user = lib.mkOption { type = lib.types.str; description = "Local user that owns the session."; };
    package = lib.mkOption { type = lib.types.package; description = "Cheetah shell package."; };
    startAtBoot = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Start Cheetah with the graphical target. Phosh remains available by starting phosh.service.";
    };
  };
  config = lib.mkIf cfg.enable {
    hardware.graphics.enable = true;
    environment.systemPackages = [ cfg.package ];
    systemd.services.phosh.wantedBy = lib.mkIf (cfg.startAtBoot && config.services.desktopManager.phosh.enable) (lib.mkForce []);
    systemd.services.cheetah-shell = {
      description = "Cheetah phone session";
      wantedBy = lib.optional cfg.startAtBoot "graphical.target";
      after = [ "systemd-user-sessions.service" "systemd-logind.service" ];
      conflicts = [ "getty@tty1.service" "phosh.service" ];
      environment = {
        LIBSEAT_BACKEND = "logind";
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
        ExecStart = "${pkgs.bash}/bin/bash -lc 'exec ${lib.getExe cfg.package} --drm'";
        Restart = "on-failure";
        RestartSec = 2;
      };
    };
  };
}

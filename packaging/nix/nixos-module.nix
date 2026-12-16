# NixOS integration for slipstream — the declarative equivalent of everything the RPM/deb do in
# their %install + %post (packaging/rpm/slipstream.spec, packaging/debian/build-deb.sh):
# the systemd *user* service, the uinput/uhid/vhci udev rules, the vhci-hcd autoload, the 32 MB
# UDP socket-buffer sysctls, the firewall openers, the `input`-group membership for virtual
# gamepads, the management web console (`services.slipstream.web`, on by default with the host — the
# RPM/deb Recommends), and the opt-in plugin/script runner (`services.slipstream.scripting`).
#
# Usage (flake):
#   { inputs.slipstream.url = "git+https://github.com/vindeckyy/slipstream";
#     outputs = { slipstream, nixpkgs, ... }: {
#       nixosConfigurations.myhost = nixpkgs.lib.nixosSystem {
#         modules = [ slipstream.nixosModules.default
#                     { services.slipstream.host.enable = true;
#                       services.slipstream.host.users = [ "alice" ]; } ];
#       };
#     };
#   }
#
# The host is fundamentally a per-user, in-graphical-session service (it drives the live
# compositor, PipeWire and the desktop portals), so it ships as a `systemd.user` unit. Enable it
# for a session with `systemctl --user enable --now slipstream-host` (or set `autoStart = true` for a
# headless appliance with `users.users.<u>.linger = true`).
self:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib)
    mkEnableOption
    mkOption
    mkIf
    mkMerge
    mkDefault
    types
    optional
    optionals
    optionalString
    literalExpression
    concatStringsSep
    mapAttrsToList
    genAttrs
    ;

  cfg = config.services.slipstream;
  system = pkgs.stdenv.hostPlatform.system;

  # host.env rendering: booleans → 1/0 (what SLIPSTREAM_* knobs expect), everything else verbatim.
  renderVal = v: if lib.isBool v then (if v then "1" else "0") else toString v;
  renderEnv =
    attrs: concatStringsSep "\n" (mapAttrsToList (k: v: "${k}=${renderVal v}") attrs) + "\n";

  hostSettingsFile = pkgs.writeText "slipstream-host.env" (renderEnv cfg.host.settings);

  # Native slipstream/1 ports (control plane + discovery + mgmt API). The media data plane is an
  # ephemeral per-session UDP port the host hole-punches, so nothing fixed to open (see
  # packaging/linux/slipstream.ufw).
  nativeTCP = [ 47990 ]; # mgmt/library REST API (HTTPS + mTLS)
  nativeUDP = [
    9777
    5353
  ]; # QUIC control plane + mDNS
  # GameStream/Moonlight-compat fixed ports (opt-in with `host.gamestream`).
  gamestreamTCP = [
    47984
    47989
    48010
  ];
  gamestreamUDP = [
    47998
    47999
    48000
  ];
in
{
  options.services.slipstream = {
    host = {
      enable = mkEnableOption "the slipstream streaming host (systemd --user service + system wiring)";

      package = mkOption {
        type = types.package;
        default = self.packages.${system}.slipstream-host;
        defaultText = literalExpression "slipstream.packages.\${system}.slipstream-host";
        description = "The slipstream-host package (bundles slipstream-host + slipstream-tray).";
      };

      gamestream = mkOption {
        type = types.bool;
        default = false;
        description = ''
          Advertise the GameStream/Moonlight-compatible planes (`serve --gamestream`) so a stock
          Moonlight client can pair. This is disabled by default because the compatibility path uses
          weaker legacy pairing. Set to `true` only on a trusted LAN.
        '';
      };

      autoStart = mkOption {
        type = types.bool;
        default = false;
        description = ''
          Start the host automatically in every user's graphical session (adds it to the user
          `default.target`). For a login-less appliance, also enable lingering for the host user
          (`users.users.<name>.linger = true`) so the user service comes up at boot.
        '';
      };

      users = mkOption {
        type = types.listOf types.str;
        default = [ ];
        example = [ "alice" ];
        description = ''
          Users to add to the `input` group — required for the virtual gamepads the host creates
          (`/dev/uinput`, `/dev/uhid`, and the usbip/vhci virtual Steam Deck). The host runs as
          these users' `systemd --user` service.
        '';
      };

      settings = mkOption {
        type = types.attrsOf (
          types.oneOf [
            types.str
            types.int
            types.bool
          ]
        );
        default = { };
        example = literalExpression ''
          {
            SLIPSTREAM_VIDEO_SOURCE = "virtual";
            SLIPSTREAM_COMPOSITOR = "kwin";
            SLIPSTREAM_444 = true;
            RUST_LOG = "info";
          }
        '';
        description = ''
          `host.env` key/value pairs passed to the service via `EnvironmentFile`. See
          `''${package}/share/slipstream-host/host.env.example` for the full surface. Booleans render
          as `1`/`0`. Leave empty to rely on the host's per-connect auto-detection of the
          compositor + input backend. Do NOT put secrets here (world-readable in the store) — use
          `environmentFile` instead.
        '';
      };

      extraArgs = mkOption {
        type = types.listOf types.str;
        default = [ ];
        example = [ "--mgmt-bind" "127.0.0.1:47992" ];
        description = ''
          Extra arguments appended to `serve`, AFTER `--gamestream`. For flags the module does not
          model — chiefly `--mgmt-bind` (the host defaults to `0.0.0.0:47990`; an operator pinning
          the admin API to loopback or another port has no other way to say so). A list, so each
          entry stays one argv element and is shell-escaped. Moving the API off
          `127.0.0.1:47990` also affects `services.slipstream.web` (see `web.enable`).
        '';
      };

      restartSec = mkOption {
        type = types.ints.positive;
        default = 2;
        description = ''
          `RestartSec` for the host unit. Matches the pre-option hardcoded value by default, so
          existing configurations generate a byte-identical unit.
        '';
      };

      extraPath = mkOption {
        type = types.listOf types.package;
        default = [ ];
        example = literalExpression "[ pkgs.kdePackages.libkscreen ]";
        description = ''
          Packages APPENDED to the unit's `path`, after the built-in bash/coreutils/pipewire (and
          the HDR gamescope when `gamescopeHdr`). For helpers the host shells out to but does not
          depend on — e.g. `kscreen-doctor` from `kdePackages.libkscreen`, which the 144 Hz
          custom-mode path falls back to.
        '';
      };

      environmentFile = mkOption {
        # `either` accepts both a store path (`pkgs.writeText`) and a runtime absolute path.
        # The hazard is NOT the type: `types.path` only checks "string-like, starts with /" and
        # copies nothing. The EVALUATOR copies an unquoted path LITERAL into the world-readable
        # store before any module sees it, so quote it: "/run/secrets/x.env", never /run/secrets/x.env.
        type = types.nullOr (types.either types.path types.str);
        default = null;
        example = "/run/secrets/slipstream-host.env";
        description = ''
          Extra `EnvironmentFile` layered AFTER `settings` (its values win). For secrets such as
          `SLIPSTREAM_MGMT_TOKEN`. Loaded optionally (a missing file does not fail the unit).

          Pass a runtime absolute path as a QUOTED STRING so it stays a reference: an unquoted
          path literal is copied into the world-readable store by the evaluator.
        '';
      };

      openFirewall = mkOption {
        type = types.bool;
        default = false;
        description = ''
          Open the host's inbound ports. Native slipstream/1 always: UDP 9777 (QUIC) + 5353 (mDNS),
          TCP 47990 (mgmt API). With `gamestream = true` also TCP 47984/47989/48010 and UDP
          47998/47999/48000. The ephemeral media UDP port is hole-punched, so a default-deny
          firewall still streams (it just adds ~2.5 s at session start).
        '';
      };

      gamescopeHdr = mkOption {
        type = types.bool;
        default = true;
        description = ''
          Put `slipstream-gamescope` — gamescope carrying slipstream's `pipewire-hdr` patches — on
          the host service's PATH, so a 10-bit-capable client can stream true HDR10 (BT.2020 PQ)
          off a gamescope virtual output. HDR is attempted by default once the binary is present
          (`SLIPSTREAM_GAMESCOPE_HDR=0` in `settings`/`environmentFile` forces SDR).

          It does NOT replace the system's `gamescope`: the binary has its own name and the host
          prefers it only for the sessions it spawns itself. Costs a gamescope build from source
          — set `false` to skip that build; the host then stays SDR on the gamescope backend.
        '';
      };

      gamescopePackage = mkOption {
        type = types.package;
        default = self.packages.${system}.slipstream-gamescope;
        defaultText = literalExpression "slipstream.packages.\${system}.slipstream-gamescope";
        description = ''
          The patched gamescope used when `gamescopeHdr = true`. Override to build it from a
          different nixpkgs (the patches apply to whatever gamescope that nixpkgs pins).
        '';
      };
    };

    client = {
      enable = mkEnableOption "the native slipstream Linux client";

      package = mkOption {
        type = types.package;
        default = self.packages.${system}.slipstream-client;
        defaultText = literalExpression "slipstream.packages.\${system}.slipstream-client";
        description = "The slipstream-client package (bundles slipstream-client + slipstream-session).";
      };

      openFirewall = mkOption {
        type = types.bool;
        default = false;
        description = "Open UDP 5353 (mDNS) so the client can auto-discover hosts on the LAN.";
      };
    };

    # The management web console (SPAKE2 PIN pairing + host status) — the browser UI every client
    # needs. Ships by DEFAULT alongside the host (mirrors the RPM's `Recommends: slipstream-web` and
    # the .deb the host package pulls in), auto-wired to the host's mgmt token + identity cert.
    web = {
      enable = mkOption {
        type = types.bool;
        default = cfg.host.enable;
        defaultText = literalExpression "config.services.slipstream.host.enable";
        description = ''
          Run the management web console as a `systemd --user` service on TCP 47992 (HTTPS). Enabled
          by default whenever the host is enabled — set to `false` for a console-less host. It
          auto-wires to `~/.config/slipstream/{mgmt-token,cert.pem,key.pem}` (written by the host's
          `serve`) and generates a login password on first start.

          Two couplings to be aware of before you rely on the default: the console binds TCP 47992
          itself, and it proxies the host's admin API at the hardwired `https://127.0.0.1:47990`.
          If the host is pinned elsewhere (`host.extraArgs = [ "--mgmt-bind" ... ]`), or something
          else already owns 47992, set this to `false` — the module emits a warning to that effect
          when `--mgmt-bind` appears in `host.extraArgs`.
        '';
      };

      package = mkOption {
        type = types.package;
        default = self.packages.${system}.slipstream-web;
        defaultText = literalExpression "slipstream.packages.\${system}.slipstream-web";
        description = "The slipstream-web package (the bun-built Nitro SSR console bundle).";
      };

      openFirewall = mkOption {
        type = types.bool;
        default = cfg.host.openFirewall;
        defaultText = literalExpression "config.services.slipstream.host.openFirewall";
        description = "Open TCP 47992 so the console is reachable from other devices on the LAN.";
      };

      autoStart = mkOption {
        type = types.bool;
        default = cfg.host.autoStart;
        defaultText = literalExpression "config.services.slipstream.host.autoStart";
        description = ''
          Start the console automatically in every user's graphical session (adds it to the user
          `default.target`). Follows the host's `autoStart` by default — for a login-less appliance,
          enable lingering for the user as well.
        '';
      };
    };

    # The plugin/script runner — host automation on bun. Ships with the host (the RPM/deb Recommends
    # it), but running it is OPT-IN: the `systemd --user` unit is defined yet NOT added to
    # `default.target`, because the runner is inert until you add scripts/plugins. Turn it on with
    # `systemctl --user enable --now slipstream-scripting`.
    scripting = {
      enable = mkOption {
        type = types.bool;
        default = cfg.host.enable;
        defaultText = literalExpression "config.services.slipstream.host.enable";
        description = ''
          Install the plugin/script runner and define its `systemd --user` unit
          (`slipstream-scripting`). Enabled by default whenever the host is — but the unit is not
          auto-started (see `autoStart`), since the runner does nothing until you add scripts to
          `~/.config/slipstream/scripts` or install `slipstream-plugin-*` packages under
          `~/.config/slipstream/plugins`. A plugin auto-wires to the host's mgmt token + identity cert.
        '';
      };

      package = mkOption {
        type = types.package;
        default = self.packages.${system}.slipstream-scripting;
        defaultText = literalExpression "slipstream.packages.\${system}.slipstream-scripting";
        description = "The slipstream-scripting package (the bun-bundled Effect SDK runner).";
      };

      autoStart = mkOption {
        type = types.bool;
        default = false;
        description = ''
          Start the runner automatically in every user's graphical session (adds it to the user
          `default.target`). Off by default even when the host auto-starts — running arbitrary
          operator scripts/plugins is a deliberate opt-in; enable it once you have automation to run.
        '';
      };
    };
  };

  config = mkMerge [
    # --- shared: whenever either half is enabled -----------------------------------------------
    (mkIf (cfg.host.enable || cfg.client.enable) {
      assertions = [
        {
          assertion = builtins.elem system [
            "x86_64-linux"
            "aarch64-linux"
          ];
          message = "services.slipstream supports x86_64-linux (NVENC) and aarch64-linux (non-NVENC) only.";
        }
      ];
      # The GPU driver libs the binaries dlopen at runtime (libcuda / libnvidia-encode / libEGL /
      # the Vulkan ICD) live under /run/opengl-driver/lib — provided by hardware.graphics.
      hardware.graphics.enable = mkDefault true;
      # 32 MB UDP socket buffers — without this the kernel clamps the host's SO_SNDBUF / client's
      # SO_RCVBUF and high-bitrate frames overflow (measured: 4 MB cap = 31.6 % loss at 2 Gbps).
      boot.kernel.sysctl = {
        "net.core.wmem_max" = mkDefault 33554432;
        "net.core.rmem_max" = mkDefault 33554432;
      };
    })

    # --- host ----------------------------------------------------------------------------------
    (mkIf cfg.host.enable {
      environment.systemPackages = [ cfg.host.package ];
      # 60-slipstream.rules: /dev/uinput + /dev/uhid group access + the vhci sysfs perms.
      services.udev.packages = [ cfg.host.package ];
      # The vhci attach/detach rule shells out to chgrp/chmod (coreutils) — put them on udev's PATH.
      services.udev.path = [ pkgs.coreutils ];
      # uinput/uhid: the virtual X360 + DualSense nodes. vhci-hcd: the usbip transport that makes
      # the virtual Steam Deck a real USB device (Steam Input only adopts USB pads).
      boot.kernelModules = [
        "uinput"
        "uhid"
        "vhci-hcd"
      ];

      # `input` group membership for the virtual-gamepad nodes (mirrors the RPM's usermod hint).
      users.groups.input = { };
      users.users = genAttrs cfg.host.users (_: {
        extraGroups = [ "input" ];
      });

      # Status-tray autostart entry (self-gating: `--autostart` exits unless this user runs a host).
      environment.etc."xdg/autostart/io.slipstream.Tray.desktop".source =
        "${cfg.host.package}/etc/xdg/autostart/io.slipstream.Tray.desktop";

      networking.firewall = mkIf cfg.host.openFirewall {
        allowedTCPPorts = nativeTCP ++ optionals cfg.host.gamestream gamestreamTCP;
        allowedUDPPorts = nativeUDP ++ optionals cfg.host.gamestream gamestreamUDP;
      };

      systemd.user.services.slipstream-host = {
        description = "slipstream GameStream + slipstream/1 streaming host";
        documentation = [ "https://github.com/vindeckyy/slipstream" ];
        # Soft ordering: the host listens immediately and only touches the compositor per session.
        after = [ "pipewire.service" ];
        wants = [ "pipewire.service" ];
        wantedBy = optional cfg.host.autoStart "default.target";
        # The host may exec external helpers (pw-dump, sh, and — for the gamescope/kwin backends —
        # the compositor). Extend this in your config for a headless gamescope/KWin appliance.
        path = [
          pkgs.bash
          pkgs.coreutils
          pkgs.pipewire
        ]
        # The HDR-capable gamescope, if enabled. On PATH rather than pinned through
        # SLIPSTREAM_GAMESCOPE_BIN so an operator's own override of that env still wins.
        ++ optional cfg.host.gamescopeHdr cfg.host.gamescopePackage
        ++ cfg.host.extraPath;
        serviceConfig = {
          ExecStart =
            "${cfg.host.package}/bin/slipstream-host serve"
            + optionalString cfg.host.gamestream " --gamestream"
            # `extraArgs` last so an operator flag can override a module-implied one.
            + concatStringsSep "" (map (a: " ${lib.escapeShellArg a}") cfg.host.extraArgs);
          Restart = "on-failure";
          RestartSec = cfg.host.restartSec;
          EnvironmentFile =
            (optional (cfg.host.settings != { }) "${hostSettingsFile}")
            ++ (optional (cfg.host.environmentFile != null) "-${toString cfg.host.environmentFile}");
        };
        # No SLIPSTREAM_GAMESCOPE_HDR here: the host defaults it on, and the capability probe on
        # the resolved binary keeps a build-less box SDR. `gamescopeHdr` only controls whether
        # the patched binary is on PATH; `settings`/`environmentFile` can still set =0 to force SDR.
      };
    })

    # --- client --------------------------------------------------------------------------------
    (mkIf cfg.client.enable {
      environment.systemPackages = [ cfg.client.package ];
      # 70-slipstream-client.rules: hidraw access for the seated user's DualSense (SDL HIDAPI). The
      # rule is uaccess-tagged, so the active-seat user gets it with no group membership.
      services.udev.packages = [ cfg.client.package ];

      networking.firewall = mkIf cfg.client.openFirewall {
        allowedUDPPorts = [ 5353 ];
      };
    })

    # --- web console ---------------------------------------------------------------------------
    # The declarative equivalent of the slipstream-web .deb / RPM subpackage: the two systemd --user
    # units (the console + its first-run password generator) plus the firewall opener, all auto-wired
    # to the host's per-user mgmt token + identity cert (no env editing on a packaged install).
    (mkIf cfg.web.enable {
      environment.systemPackages = [ cfg.web.package ];

      # The console proxies a hardwired https://127.0.0.1:47990 and binds 47992 itself; it is ON by
      # default whenever the host is, so a moved admin API gets a warning rather than silence.
      warnings =
        optional
          (lib.any (a: a == "--mgmt-bind" || lib.hasPrefix "--mgmt-bind=" a) cfg.host.extraArgs)
          ''
            services.slipstream: `host.extraArgs` sets --mgmt-bind, but `services.slipstream.web` is
            enabled and its console is hardwired to https://127.0.0.1:47990 on TCP 47992. If the
            host's admin API is no longer on 127.0.0.1:47990, set
            `services.slipstream.web.enable = false;` (or move the API back) — otherwise the
            console will proxy to the wrong address, or collide on 47992.
          '';

      networking.firewall = mkIf cfg.web.openFirewall {
        allowedTCPPorts = [ 47992 ]; # console HTTPS (packaging/linux/slipstream-web.xml)
      };

      # First-run setup: generate the console login password once, in the user's config dir, and
      # surface it to the --user journal. Self-gates via ConditionPathExists (mirrors
      # scripts/slipstream-web-init.service).
      systemd.user.services.slipstream-web-init = {
        description = "slipstream web console first-run setup (login password)";
        documentation = [ "https://github.com/vindeckyy/slipstream" ];
        unitConfig.ConditionPathExists = "!%h/.config/slipstream/web-password";
        path = [ pkgs.coreutils ];
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          ExecStart = "${cfg.web.package}/share/slipstream-web/web-init.sh";
        };
      };

      # The console itself: Nitro SSR on bun, HTTPS on 47992 with the host's identity cert, proxying
      # the host's loopback mgmt API with the bearer token injected server-side. mgmt-token is
      # REQUIRED (the host's `serve` writes it) — if absent the unit fails and Restart retries until
      # the host has created it; web-password is optional ('-'). Mirrors scripts/slipstream-web.service.
      systemd.user.services.slipstream-web = {
        description = "slipstream management web console";
        documentation = [ "https://github.com/vindeckyy/slipstream" ];
        after = [
          "slipstream-web-init.service"
          "slipstream-host.service"
        ];
        wants = [ "slipstream-web-init.service" ];
        wantedBy = optional cfg.web.autoStart "default.target";
        environment = {
          SLIPSTREAM_MGMT_URL = "https://127.0.0.1:47990";
          PORT = "47992";
          HOST = "0.0.0.0";
          # Serve HTTPS with the host's own identity cert (the anchor native clients already pin) and
          # mark the session cookie Secure. The host's `serve` writes these PEMs.
          SLIPSTREAM_UI_TLS_CERT = "%h/.config/slipstream/cert.pem";
          SLIPSTREAM_UI_TLS_KEY = "%h/.config/slipstream/key.pem";
          SLIPSTREAM_UI_SECURE = "1";
        };
        serviceConfig = {
          Type = "simple";
          EnvironmentFile = [
            "%h/.config/slipstream/mgmt-token"
            "-%h/.config/slipstream/web-password"
          ];
          ExecStart = "${cfg.web.package}/bin/slipstream-web-server";
          Restart = "on-failure";
          RestartSec = 2;
        };
      };
    })

    # --- plugin/script runner ------------------------------------------------------------------
    # Installs the runner + defines its opt-in `systemd --user` unit (mirrors the deb/rpm
    # slipstream-scripting subpackage). NOT auto-started unless `scripting.autoStart` is set.
    (mkIf cfg.scripting.enable {
      environment.systemPackages = [ cfg.scripting.package ];

      systemd.user.services.slipstream-scripting = {
        description = "slipstream plugin/script runner";
        documentation = [ "https://github.com/vindeckyy/slipstream" ];
        # Plugins talk to the host's loopback mgmt API; order after it (soft — the runner backs off
        # and retries per unit, so this is ordering only, not a hard requirement).
        after = [ "slipstream-host.service" ];
        wantedBy = optional cfg.scripting.autoStart "default.target";
        serviceConfig = {
          Type = "simple";
          ExecStart = "${cfg.scripting.package}/bin/slipstream-scripting";
          Restart = "on-failure";
          RestartSec = 2;
          # Deliver SIGTERM to the runner (it orchestrates the structural shutdown of its unit
          # fibers) and give it room to run their finalizers before the cgroup is reaped.
          KillMode = "mixed";
          KillSignal = "SIGTERM";
          TimeoutStopSec = 30;
        };
      };
    })
  ];
}

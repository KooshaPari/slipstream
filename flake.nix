{
  description = "slipstream — low-latency desktop/game streaming host + native Linux client";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    crane.url = "github:ipetkov/crane";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # The bun packages' node_modules (slipstream-web, slipstream-scripting): one fetchurl per package,
    # straight out of `bun.lock`'s integrity hashes — no hand-maintained aggregate deps hash to bump.
    # PIN THE TAG. `bun.nix` has no schema stability guarantee across bun2nix versions, so this ref
    # must move together with the `bun2nix` devDependency in web/package.json + sdk/package.json
    # (which regenerates the file on every `bun install`). See packaging/nix/README.md.
    bun2nix = {
      url = "github:nix-community/bun2nix?ref=2.1.2";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      crane,
      rust-overlay,
      bun2nix,
    }:
    let
      # Linux only. x86_64 keeps desktop NVENC; aarch64 builds the default non-NVENC host
      # (NVENC is gated to x86_64 in packages.nix and the module). No aarch64 CI leg yet.
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f system);

      # The workspace version is the single source of truth (crates/*/Cargo.toml inherit it).
      version = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package.version;

      pkgsFor =
        system:
        import nixpkgs {
          inherit system;
          overlays = [ (import rust-overlay) ];
        };

      # Pin cargo/rustc EXACTLY to rust-toolchain.toml (channel 1.96.0 + rustfmt/clippy) so a Nix
      # build, a dev shell and CI all use the identical toolchain — the repo is deliberate about
      # this (see rust-toolchain.toml's header on rustfmt format-drift).
      toolchainFor = pkgs: pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;

      craneLibFor = pkgs: (crane.mkLib pkgs).overrideToolchain toolchainFor;

      packagesFor =
        system:
        let
          pkgs = pkgsFor system;
        in
        pkgs.callPackage ./packaging/nix/packages.nix {
          craneLib = craneLibFor pkgs;
          src = self;
          inherit version;
          # `.hook` + `.fetchBunDeps` (bun2nix v2 API) — see packages.nix.
          bun2nix = bun2nix.packages.${system}.default;
        }
        // {
          # gamescope + our `pipewire-hdr` patches, so the gamescope backend can stream HDR.
          # Kept OUT of packages.nix (a Rust/crane file) — it is a C++ meson override with a
          # disjoint dependency set — and out of `checks` below, because it rebuilds gamescope
          # from source and would make `nix flake check` an hour long.
          slipstream-gamescope = pkgs.callPackage ./packaging/nix/gamescope.nix {
            patchDir = ./packaging/gamescope/patches;
          };
        };
    in
    {
      packages = forAllSystems (
        system:
        let
          pf = packagesFor system;
        in
        {
          inherit (pf)
            slipstream-host
            slipstream-client
            slipstream-web
            slipstream-scripting
            slipstream-tray
            slipstream-gamescope
            ;
          default = pf.slipstream-host;
        }
      );

      # `nix run .#slipstream-host -- serve` / `nix run .#slipstream-client`.
      apps = forAllSystems (
        system:
        let
          pf = packagesFor system;
        in
        {
          slipstream-host = {
            type = "app";
            program = "${pf.slipstream-host}/bin/slipstream-host";
          };
          slipstream-client = {
            type = "app";
            program = "${pf.slipstream-client}/bin/slipstream-client";
          };
          # `nix run .#slipstream-web` — the console (auto-wire the mgmt token / cert via env or the
          # NixOS module; see packaging/nix/README.md).
          slipstream-web = {
            type = "app";
            program = "${pf.slipstream-web}/bin/slipstream-web-server";
          };
          # `nix run .#slipstream-scripting -- --list` — the plugin/script runner.
          slipstream-scripting = {
            type = "app";
            program = "${pf.slipstream-scripting}/bin/slipstream-scripting";
          };
          default = self.apps.${system}.slipstream-host;
        }
      );

      # `nix flake check` builds every package.
      checks = forAllSystems (
        system:
        let
          pf = packagesFor system;
        in
        {
          inherit (pf)
            slipstream-host
            slipstream-client
            slipstream-web
            slipstream-scripting
            ;
        }
      );

      # `nix develop` — the pinned toolchain plus every system lib the workspace links, wired so
      # `cargo build` (all crates, host + client) works out of the box.
      devShells = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          toolchain = toolchainFor pkgs;
          gbm = pkgs.libgbm or pkgs.mesa;
        in
        {
          default = pkgs.mkShell {
            strictDeps = false;
            nativeBuildInputs = [
              toolchain
              pkgs.rust-analyzer
              pkgs.pkg-config
              pkgs.cmake
              pkgs.nasm
              pkgs.perl
              pkgs.rustPlatform.bindgenHook
            ];
            buildInputs = [
              # host
              pkgs.ffmpeg
              pkgs.pipewire
              pkgs.libopus
              pkgs.wayland
              pkgs.libxkbcommon
              pkgs.libGL
              gbm
              pkgs.vulkan-loader
              # client
              pkgs.sdl3
              pkgs.gtk4
              pkgs.libadwaita
              pkgs.glib
              pkgs.librsvg
              pkgs.gsettings-desktop-schemas
              pkgs.adwaita-icon-theme
              pkgs.vulkan-headers
            ];
            # ss-ffvk bindgen (no /usr/include on NixOS); GPU driver libs at runtime for `cargo run`.
            PF_FFVK_VULKAN_INCLUDE = "${pkgs.vulkan-headers}/include";
            # CMake ≥ 4 rejects the pre-3.5 minimums some vendored C libs (libopus) still declare.
            CMAKE_POLICY_VERSION_MINIMUM = "3.5";
            LD_LIBRARY_PATH = "/run/opengl-driver/lib:${
              pkgs.lib.makeLibraryPath [
                pkgs.vulkan-loader
                pkgs.libGL
                gbm
              ]
            }";
          };
        }
      );

      formatter = forAllSystems (system: (pkgsFor system).nixfmt-rfc-style);

      # NixOS integration — see packaging/nix/nixos-module.nix and packaging/nix/README.md.
      #   imports = [ slipstream.nixosModules.default ];
      #   services.slipstream.host.enable = true;
      nixosModules.default = import ./packaging/nix/nixos-module.nix self;
      nixosModules.slipstream = self.nixosModules.default;
    };
}

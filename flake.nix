{
  description = "Cheetah phone shell and Wayland compositor";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  inputs.slint = { url = "github:slint-ui/slint/master"; flake = false; };
  inputs.vulkan-renderer = { url = "github:123llyrr/smithay-renderer-vulkan/23d16928c0c5b80724c97717eb8d6a070c98ea4f"; flake = false; };
  outputs = { self, nixpkgs, slint, vulkan-renderer, ... }: let
    forSystems = nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" ] (system:
      let
        pkgs = nixpkgs.legacyPackages.${system};
        slintSource = pkgs.applyPatches {
          name = "slint-cheetah";
          src = slint;
          patches = [ ./patches/slint-femtovg-framebuffer.patch ];
        };
        smithaySource = pkgs.applyPatches {
          name = "smithay-cheetah";
          src = pkgs.fetchurl {
            name = "smithay-0.7.0.tar.gz";
            url = "https://static.crates.io/crates/smithay/smithay-0.7.0.crate";
            sha256 = "740cea6927892bc182d5bf70c8f79806c8bc9f68f2fb96e55a30be171b63af98";
          };
          patches = [
            ./patches/smithay-winit-keyboard.patch
            ./patches/smithay-winit-touch-coordinates.patch
            ./patches/smithay-session-lock-guard.patch
            ./patches/smithay-build-warnings.patch
          ];
        };
        vulkanSource = pkgs.applyPatches {
          name = "smithay-vulkan-bench";
          src = vulkan-renderer;
          patches = [ ./patches/vulkan-renderer-c-char.patch ./patches/vulkan-renderer-poll.patch ];
        };
        graphics = with pkgs; [ fontconfig wayland libpulseaudio libinput seatd systemd libxkbcommon libglvnd libdrm libgbm vulkan-loader ];
      in {
        package = pkgs.rustPlatform.buildRustPackage {
          pname = "cheetah-shell";
          version = "0.1.0";
          src = self;
          cargoDeps = pkgs.callPackage ./nixos/vendor.nix {};
          postPatch = ''
            mkdir -p .deps
            ln -s ${slintSource} .deps/slint
            ln -s ${smithaySource} .deps/smithay
          '';
          buildFeatures = [ "phone" ];
          buildInputs = graphics;
          nativeBuildInputs = [ pkgs.pkg-config pkgs.makeWrapper ];
          postFixup = ''
            wrapProgram "$out/bin/cheetah-shell" --prefix LD_LIBRARY_PATH : "${pkgs.lib.makeLibraryPath graphics}"
          '';
          meta.mainProgram = "cheetah-shell";
        };
        shell = pkgs.mkShell {
          packages = with pkgs; [ cargo rustc rustfmt clippy pkg-config jq just weston sway grim imagemagick wtype dbus pulseaudio ] ++ graphics;
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath graphics;
          shellHook = ''
            if [ -f Cargo.toml ] && [ -f patches/slint-femtovg-framebuffer.patch ]; then
              mkdir -p .deps
              ln -sfnT "${slintSource}" .deps/slint
              ln -sfnT "${smithaySource}" .deps/smithay
              ln -sfnT "${vulkanSource}" .deps/vulkan-renderer
            fi
          '';
        };
      });
    in {
      packages = builtins.mapAttrs (_: attrs: { default = attrs.package; cheetah-shell = attrs.package; }) forSystems;
      devShells = builtins.mapAttrs (_: attrs: { default = attrs.shell; }) forSystems;
      nixosModules.default = { pkgs, ... }: {
        imports = [ ./nixos/session.nix ];
        services.cheetah-shell.package = nixpkgs.lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      };
    };
}

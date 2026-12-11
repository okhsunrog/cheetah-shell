{
  description = "Desktop development for the Cheetah phone shell";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  inputs.slint = { url = "github:slint-ui/slint/master"; flake = false; };
  inputs.vulkan-renderer = { url = "github:123llyrr/smithay-renderer-vulkan/23d16928c0c5b80724c97717eb8d6a070c98ea4f"; flake = false; };
  outputs = { nixpkgs, slint, vulkan-renderer, ... }: {
    devShells = nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" ] (system:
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
            ./patches/smithay-build-warnings.patch
          ];
        };
        vulkanSource = pkgs.applyPatches {
          name = "smithay-vulkan-bench";
          src = vulkan-renderer;
          patches = [ ./patches/vulkan-renderer-c-char.patch ./patches/vulkan-renderer-poll.patch ];
        };
        graphics = with pkgs; [ fontconfig wayland libinput seatd systemd libxkbcommon libglvnd libdrm libgbm vulkan-loader ];
      in {
        default = pkgs.mkShell {
          packages = with pkgs; [ cargo rustc rustfmt clippy pkg-config jq just weston sway grim imagemagick wtype ] ++ graphics;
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
  };
}

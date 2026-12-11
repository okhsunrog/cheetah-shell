{
  description = "Desktop development for the Cheetah phone shell";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  inputs.slint = { url = "github:slint-ui/slint/master"; flake = false; };
  outputs = { nixpkgs, slint, ... }: {
    devShells = nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" ] (system:
      let
        pkgs = nixpkgs.legacyPackages.${system};
        slintSource = pkgs.applyPatches {
          name = "slint-cheetah";
          src = slint;
          patches = [ ./patches/slint-femtovg-framebuffer.patch ];
        };
        graphics = with pkgs; [ fontconfig wayland libxkbcommon libglvnd ];
      in {
        default = pkgs.mkShell {
          packages = with pkgs; [ cargo rustc rustfmt clippy pkg-config jq just weston sway grim imagemagick ] ++ graphics;
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath graphics;
          shellHook = ''
            if [ -f Cargo.toml ] && [ -f patches/slint-femtovg-framebuffer.patch ]; then
              mkdir -p .deps
              ln -sfnT "${slintSource}" .deps/slint
            fi
          '';
        };
      });
  };
}

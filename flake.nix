{
  description = "Desktop development for the Cheetah phone shell";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  outputs = { nixpkgs, ... }: {
    devShells = nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" ] (system:
      let
        pkgs = nixpkgs.legacyPackages.${system};
        graphics = with pkgs; [ fontconfig wayland libxkbcommon libglvnd ];
      in {
        default = pkgs.mkShell {
          packages = with pkgs; [ cargo rustc rustfmt clippy pkg-config jq just weston sway grim imagemagick ] ++ graphics;
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath graphics;
        };
      });
  };
}

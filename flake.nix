{
  description = "Cheetah phone shell and Wayland compositor";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  inputs.slint = { url = "github:slint-ui/slint/master"; flake = false; };
  inputs.vulkan-renderer = { url = "github:123llyrr/smithay-renderer-vulkan/23d16928c0c5b80724c97717eb8d6a070c98ea4f"; flake = false; };
  outputs = { self, nixpkgs, slint, vulkan-renderer, ... }: let
    native = nixpkgs.legacyPackages;
    forSystems = nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" ] (system: components native.${system} native.${system});
    components = pkgs: toolchain:
      let
        buildPkgs = toolchain.buildPackages;
        slintSource = buildPkgs.applyPatches {
          name = "slint-cheetah";
          src = slint;
          patches = [
            ./patches/slint-femtovg-framebuffer.patch
            ./patches/slint-flick-reversal.patch
            ./patches/slint-skia-colorize.patch
            ./patches/slint-skia-panvk.patch
          ];
        };
        materialSource = buildPkgs.applyPatches {
          name = "cheetah-material";
          src = slint + "/ui-libraries/material/src";
          patches = [ ./patches/material-slider.patch ];
        };
        smithaySource = buildPkgs.applyPatches {
          name = "smithay-cheetah";
          src = buildPkgs.fetchurl {
            name = "smithay-0.7.0.tar.gz";
            url = "https://static.crates.io/crates/smithay/smithay-0.7.0.crate";
            sha256 = "740cea6927892bc182d5bf70c8f79806c8bc9f68f2fb96e55a30be171b63af98";
          };
          patches = [
            ./patches/smithay-winit-keyboard.patch
            ./patches/smithay-winit-touch-coordinates.patch
            ./patches/smithay-winit-exit.patch
            ./patches/smithay-touch-cancel.patch
            ./patches/smithay-session-lock-guard.patch
            ./patches/smithay-xdg-lifecycle.patch
            ./patches/smithay-build-warnings.patch
            ./patches/smithay-texture-fence.patch
            ./patches/smithay-texture-precision.patch
            ./patches/smithay-texture-clamp.patch
          ];
        };
        vulkanSource = buildPkgs.applyPatches {
          name = "smithay-vulkan-bench";
          src = vulkan-renderer;
          patches = [ ./patches/vulkan-renderer-c-char.patch ./patches/vulkan-renderer-poll.patch ];
        };
        # skia-bindings downloads Skia, which the sandbox does not allow. It asks for the
        # archive by name, so another version of it fails here instead of being mixed in.
        skiaVersion = "0.157.0";
        skiaArchives = {
          aarch64-linux = "sha256-l4Z79a68LFGXGZ218TVqdtQguCG+F3aj5ftpUQsWk/c=";
          x86_64-linux = "sha256-bj28Ad1yXTFZhRPySj60zdFh6vdTDTVYOfREfwH5T7w=";
        };
        skia = let
          platform = pkgs.stdenv.hostPlatform;
          name = "skia-binaries-30669978c3f39a73e8a7-${platform.parsed.cpu.name}-unknown-linux-gnu-ganesh-gl-jpegd-jpege-pdf-vulkan.tar.gz";
        in buildPkgs.linkFarm "skia-${skiaVersion}" [{
          inherit name;
          path = buildPkgs.fetchurl {
            url = "https://github.com/rust-skia/skia-binaries/releases/download/${skiaVersion}/${name}";
            hash = skiaArchives.${platform.system};
          };
        }];
        graphics = with pkgs; [ fontconfig wayland libpulseaudio libinput seatd systemd libxkbcommon libglvnd libdrm libgbm vulkan-loader ];
      in {
        package = toolchain.rustPlatform.buildRustPackage {
          pname = "cheetah-shell";
          version = "0.1.0";
          src = nixpkgs.lib.fileset.toSource {
            root = ./.;
            fileset = nixpkgs.lib.fileset.unions [
              ./Cargo.toml ./Cargo.lock ./build.rs ./slint-project.json ./src ./ui ./look ./examples ./translations
            ];
          };
          cargoDeps = buildPkgs.callPackage ./nixos/vendor.nix {};
          postPatch = ''
            mkdir -p .deps
            ln -s ${slintSource} .deps/slint
            ln -s ${materialSource} .deps/material
            ln -s ${smithaySource} .deps/smithay
          '';
          buildFeatures = [ "phone" ];
          SKIA_BINARIES_URL = "file://${skia}/skia-binaries-{key}.tar.gz";
          buildInputs = graphics;
          nativeBuildInputs = [ toolchain.pkg-config toolchain.makeWrapper buildPkgs.glslang ];
          # The in-process fixtures use wayland-client's dlopen backend.
          # The program wrapper is installed only after the check phase.
          preCheck = ''
            export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath [ pkgs.wayland ]}''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
          '';
          postFixup = ''
            wrapProgram "$out/bin/cheetah-shell" --prefix LD_LIBRARY_PATH : "${pkgs.lib.makeLibraryPath graphics}"
          '';
          meta.mainProgram = "cheetah-shell";
        };
        shell = pkgs.mkShell {
          packages = with pkgs; [
            cargo rustc rustfmt clippy pkg-config jq just ripgrep shellcheck-minimal
            glslang weston sway wlcs grim imagemagick wtype dbus pulseaudio squeekboard
          ] ++ graphics;
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath graphics;
          shellHook = ''
            if [ -f Cargo.toml ] && [ -f patches/slint-femtovg-framebuffer.patch ]; then
              mkdir -p .deps
              ln -sfnT "${slintSource}" .deps/slint
              ln -sfnT "${materialSource}" .deps/material
              ln -sfnT "${smithaySource}" .deps/smithay
              ln -sfnT "${vulkanSource}" .deps/vulkan-renderer
            fi
          '';
        };
      };
    in {
      packages = builtins.mapAttrs (system: attrs: {
        default = attrs.package;
        cheetah-shell = attrs.package;
      } // nixpkgs.lib.optionalAttrs (system == "x86_64-linux") {
        # Use the same target libraries as the native derivation on the Pixel;
        # Cargo's host build scripts and the ARM cross compiler run on the laptop.
        phone = (components native.aarch64-linux native.x86_64-linux.pkgsCross.aarch64-multiplatform).package;
        # SSH diagnostics only. This static binary never enters the session
        # and requires no compiler or development headers on the phone.
        sample-kms = let host = native.x86_64-linux; in
          host.pkgsCross.aarch64-multiplatform-musl.pkgsStatic.stdenv.mkDerivation {
            name = "cheetah-sample-kms";
            dontUnpack = true;
            buildPhase = ''
              $CC -static -O2 -Wall -Wextra -Werror -I${host.libdrm.dev}/include/libdrm \
                ${./scripts/sample-kms.c} -o sample-kms
            '';
            installPhase = "install -Dm755 sample-kms $out/bin/sample-kms";
          };
      }) forSystems;
      devShells = builtins.mapAttrs (_: attrs: { default = attrs.shell; }) forSystems;
      nixosModules.default = { pkgs, ... }: {
        imports = [ ./nixos/session.nix ];
        services.cheetah-shell.package = nixpkgs.lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      };
    };
}

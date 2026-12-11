{ lib, rustPlatform, runCommand }:
let
  # The registry and Slint's git fork both contain glutin_wgl_sys 0.6.1.
  # Cargo requires separate directory sources to resolve these identical names.
  lock = builtins.fromTOML (builtins.readFile ../Cargo.lock);
  packages = builtins.partition (p: lib.hasPrefix "git+" (p.source or "")) lock.package;
  lockText = packages: "version = 4\n" + lib.concatMapStrings (p:
    "[[package]]\n" + lib.concatMapStrings (k:
      lib.optionalString (builtins.hasAttr k p) ("${k} = " + builtins.toJSON p.${k} + "\n")
    ) [ "name" "version" "source" "checksum" ]
  ) packages;
  registry = rustPlatform.importCargoLock { lockFileContents = lockText packages.wrong; };
  git = rustPlatform.importCargoLock {
    lockFileContents = lockText packages.right;
    outputHashes."glutin-0.32.3" = "sha256-HRCjGiNSqwxraNVHfsuNYpkf4L4q6OILT2WP2+8GJE0=";
  };
in runCommand "cargo-vendor-dir" {} ''
  mkdir -p $out/.cargo
  ln -s ${../Cargo.lock} $out/Cargo.lock
  cat ${registry}/.cargo/config.toml | sed 's|directory = "cargo-vendor-dir"|directory = "${registry}"|' > $out/.cargo/config.toml
  echo '[source.git-vendor]' >> $out/.cargo/config.toml
  echo 'directory = "${git}"' >> $out/.cargo/config.toml
  sed -n '/^\[source\."git+/,$p' ${git}/.cargo/config.toml | sed 's/vendored-sources/git-vendor/' >> $out/.cargo/config.toml
''

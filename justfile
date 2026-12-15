# Open the compositor and a frame-callback-driven Wayland client on this desktop.
demo:
    cargo build --locked --example frame-client --bin cheetah-shell
    target_dir=$(cargo metadata --no-deps --format-version 1 | jq -r .target_directory); "$target_dir/debug/cheetah-shell" -- "$target_dir/debug/examples/frame-client" --pair

# Run the same renderer under an isolated Weston. Save PNGs and logs.
check-desktop artifacts:
    scripts/check-desktop "{{artifacts}}"

# Drive a virtual pointer in a private Sway and inspect the host screenshots.
check-pointer artifacts:
    scripts/check-pointer "{{artifacts}}"

# Open the home workspace. Swipe up to browse installed applications.
home:
    cargo run --locked --bin cheetah-shell

# Inspect real shell gestures with a virtual finger and a controllable motion clock.
playground:
    cargo build --locked --example frame-client --bin cheetah-shell
    target_dir=$(cargo metadata --no-deps --format-version 1 | jq -r .target_directory); "$target_dir/debug/cheetah-shell" --playground -- "$target_dir/debug/examples/frame-client" --pair

# Standalone virtual Pixel with two live sample windows and local IPC.
test-mode:
    cargo build --locked --example frame-client --bin cheetah-shell --bin cheetahctl
    target_dir=$(cargo metadata --no-deps --format-version 1 | jq -r .target_directory); "$target_dir/debug/cheetah-shell" --test-mode -- "$target_dir/debug/examples/frame-client" --pair

# Local acceptance for the composition, protocol and service layers.
check-host artifacts:
    scripts/check-host "{{artifacts}}"

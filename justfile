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

# Start directly on the home screen with the installed application catalog.
home:
    cargo run --locked --bin cheetah-shell

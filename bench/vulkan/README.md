# Drawing techniques on the phone's GPU

A small program on raw Vulkan (ash). Each case renders one 1440 × 3120 frame
offscreen in a different way. It prints GPU time from timestamps, CPU time to
record and submit, and the time until the fence wakes the caller. It also
prints what Mesa's compiler says about every shader and compares the pictures
of the variants that must look the same. The pictures alternate between two
sets, because the driver can skip writing tiles that did not change.

`cards/stock` and friends run the shader of
[smithay-renderer-vulkan](https://github.com/123llyrr/smithay-renderer-vulkan)
from `.deps`, so enter `nix develop` in the repository root once before
building.

```sh
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-unknown-linux-gnu-gcc
nix shell nixpkgs#glslang -c cargo build --release --target aarch64-unknown-linux-gnu
```

On the phone, as root, with the Vulkan loader in `LD_LIBRARY_PATH`:

```sh
export VK_DRIVER_FILES=/run/opengl-driver/share/vulkan/icd.d/panfrost_icd.aarch64.json
GPU=572000000 MEM=2028000000 ./run.sh ./cheetah-vulkan-bench            # everything
ROUNDS=6 ./run.sh ./cheetah-vulkan-bench overview handle                # by prefix
SHOTS=/tmp/shots ./cheetah-vulkan-bench blur                            # raw RGBA frames
```

`run.sh` holds the GPU and memory clocks and restores them on exit. Results
are in [docs/vulkan-composition.md](../../docs/vulkan-composition.md).

`scanout` drives the panel itself, so stop the shell first. It needs a kernel
whose `gs-decon` reads AFBC.

```sh
systemctl stop cheetah-shell
./scanout check          # the same pictures from linear and compressed buffers
./scanout pace afbc 10   # 120 new frames per second, GPU time and missed frames
systemctl start cheetah-shell
```

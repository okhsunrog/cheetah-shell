// Sample the Pixel 7 Pro's linear primary plane for diagnostic recordings.
// Keep DRM privileges local to the SSH command. Never change the modeset.
#define _POSIX_C_SOURCE 200809L
#include <drm.h>
#include <drm_fourcc.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

#define WIDTH 1440
#define HEIGHT 3120
#define FPS 30
#define CHECK(expr) do { if (!(expr)) { perror(#expr); exit(1); } } while (0)
#define DRM(name, arg) CHECK(ioctl(fd, DRM_IOCTL_##name, &(arg)) == 0)

static int64_t now_ns(void)
{
    struct timespec t;
    CHECK(clock_gettime(CLOCK_MONOTONIC, &t) == 0);
    return (int64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}

static int sample(int fd, uint32_t id, uint32_t *pixels, unsigned step)
{
    struct drm_mode_crtc crtc = { .crtc_id = id };
    DRM(MODE_GETCRTC, crtc);
    if (!crtc.fb_id) {
        fprintf(stderr, "Display inactive\n");
        exit(1);
    }
    struct drm_mode_fb_cmd2 fb = { .fb_id = crtc.fb_id };
    if (ioctl(fd, DRM_IOCTL_MODE_GETFB2, &fb) < 0) {
        if (errno == ENOENT) return 0;
        perror("GETFB2");
        exit(1);
    }
    int ten = fb.pixel_format == DRM_FORMAT_XRGB2101010 ||
              fb.pixel_format == DRM_FORMAT_ARGB2101010;
    if (fb.width != WIDTH || fb.height != HEIGHT || fb.modifier[0] ||
        fb.pitches[0] < WIDTH * 4 || fb.offsets[0] || !fb.handles[0] ||
        (!ten && fb.pixel_format != DRM_FORMAT_XRGB8888 &&
         fb.pixel_format != DRM_FORMAT_ARGB8888)) {
        fprintf(stderr, "Expected linear 1440x3120 XR24, AR24, XR30 or AR30\n");
        exit(1);
    }
    struct drm_mode_map_dumb map = { .handle = fb.handles[0] };
    DRM(MODE_MAP_DUMB, map);
    size_t size = (size_t)HEIGHT * fb.pitches[0];
    const uint8_t *base = mmap(NULL, size, PROT_READ, MAP_SHARED, fd, map.offset);
    CHECK(base != MAP_FAILED);
    // Copy before handing the frame to the encoder. KMS can recycle the
    // old framebuffer almost immediately after a flip at 120 Hz.
    // With a small swapchain the id can change *and change back* during
    // a slow copy. Reject a flip early instead of reading the reused buffer.
    int stable = 1;
    for (unsigned y = step / 2; y < HEIGHT; y += step) {
        if (y != step / 2 && (y / step) % (HEIGHT / step / 4) == 0) {
            DRM(MODE_GETCRTC, crtc);
            if (crtc.fb_id != fb.fb_id) {
                stable = 0;
                break;
            }
        }
        const uint32_t *row = (const uint32_t *)(base + (size_t)y * fb.pitches[0]);
        for (unsigned x = step / 2; x < WIDTH; x += step) {
            uint32_t v = row[x];
            if (ten)
                v = ((v >> 2) & 255) | ((v >> 4) & 0xff00) | ((v >> 6) & 0xff0000);
            *pixels++ = v;
        }
    }
    DRM(MODE_GETCRTC, crtc);
    CHECK(munmap((void *)base, size) == 0);
    struct drm_gem_close close_handle = { .handle = fb.handles[0] };
    DRM(GEM_CLOSE, close_handle);
    return stable && crtc.fb_id == fb.fb_id;
}

int main(int argc, char **argv)
{
    if (argc != 2) return 2;
    unsigned seconds = strtoul(argv[1], NULL, 10);
    if (seconds > 60) return 2;
    unsigned step = seconds ? 3 : 1;
    size_t bytes = (WIDTH / step) * (HEIGHT / step) * 4;
    uint32_t *pixels = malloc(bytes);
    CHECK(pixels);
    int fd = open("/dev/dri/by-path/platform-1c240000.display-controller-card", O_RDWR);
    CHECK(fd >= 0);
    uint32_t id = 0;
    struct drm_mode_card_res res = { .count_crtcs = 1, .crtc_id_ptr = (uintptr_t)&id };
    DRM(MODE_GETRESOURCES, res);
    if (res.count_crtcs != 1 || !id) return 1;

    int64_t start = now_ns();
    unsigned retries = 0;
    for (unsigned i = 0; i < (seconds ? seconds * FPS : 1); ++i) {
        int64_t due = start + (int64_t)i * 1000000000 / FPS;
        struct timespec t = { .tv_sec = due / 1000000000, .tv_nsec = due % 1000000000 };
        while (clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &t, NULL) == EINTR) {}
        int64_t deadline = now_ns() + 250000000;
        while (!sample(fd, id, pixels, step)) {
            ++retries;
            if (now_ns() > deadline) {
                fprintf(stderr, "No stable scanout buffer within 250 ms\n");
                return 1;
            }
        }
        CHECK(fwrite(pixels, 1, bytes, stdout) == bytes);
    }
    CHECK(fflush(stdout) == 0);
    if (seconds)
        fprintf(stderr, "Elapsed %.3f s, retried %u overlapping flips\n",
                (now_ns() - start) / 1e9, retries);
    free(pixels);
    close(fd);
    return 0;
}

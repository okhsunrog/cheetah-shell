// Sample the Pixel 7 Pro's linear primary plane for diagnostic recordings.
// Keep DRM privileges local to the SSH command. Never change the modeset.
// The frame size is the panel mode in use, 1440x3120 or 1080x2340.
#define _POSIX_C_SOURCE 200809L
#include <drm.h>
#include <drm_fourcc.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

#define FPS 30
#define CHECK(expr) do { if (!(expr)) { perror(#expr); exit(1); } } while (0)
#define DRM(name, arg) CHECK(ioctl(fd, DRM_IOCTL_##name, &(arg)) == 0)

static int64_t now_ns(void)
{
    struct timespec t;
    CHECK(clock_gettime(CLOCK_MONOTONIC, &t) == 0);
    return (int64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}

static void current_mode(int fd, struct drm_mode_crtc *crtc)
{
    DRM(MODE_GETCRTC, *crtc);
    if (!crtc->fb_id || !crtc->mode_valid) {
        fprintf(stderr, "Display inactive\n");
        exit(1);
    }
}

static int sample(int fd, uint32_t id, uint32_t *pixels, unsigned step,
                  unsigned width, unsigned height)
{
    struct drm_mode_crtc crtc = { .crtc_id = id };
    current_mode(fd, &crtc);
    // The encoder was started for one frame size. A resolution switch
    // replaces the mode and the framebuffer in the same commit.
    if (crtc.mode.hdisplay != width || crtc.mode.vdisplay != height) {
        fprintf(stderr, "Panel mode changed to %ux%u during the capture\n",
                crtc.mode.hdisplay, crtc.mode.vdisplay);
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
    if (fb.width != width || fb.height != height || fb.modifier[0] ||
        fb.pitches[0] < width * 4 || fb.offsets[0] || !fb.handles[0] ||
        (!ten && fb.pixel_format != DRM_FORMAT_XRGB8888 &&
         fb.pixel_format != DRM_FORMAT_ARGB8888)) {
        fprintf(stderr, "Expected linear %ux%u XR24, AR24, XR30 or AR30\n",
                width, height);
        exit(1);
    }
    struct drm_mode_map_dumb map = { .handle = fb.handles[0] };
    DRM(MODE_MAP_DUMB, map);
    size_t size = (size_t)height * fb.pitches[0];
    const uint8_t *base = mmap(NULL, size, PROT_READ, MAP_SHARED, fd, map.offset);
    CHECK(base != MAP_FAILED);
    // Copy before handing the frame to the encoder. KMS can recycle the
    // old framebuffer almost immediately after a flip at 120 Hz.
    // With a small swapchain the id can change *and change back* during
    // a slow copy. Reject a flip early instead of reading the reused buffer.
    int stable = 1;
    unsigned columns = width / step, rows = height / step;
    unsigned quarter = rows / 4 ? rows / 4 : 1;
    for (unsigned line = 0; line < rows; ++line) {
        if (line && line % quarter == 0) {
            DRM(MODE_GETCRTC, crtc);
            if (crtc.fb_id != fb.fb_id) {
                stable = 0;
                break;
            }
        }
        unsigned y = line * step + step / 2;
        const uint32_t *row = (const uint32_t *)(base + (size_t)y * fb.pitches[0]);
        for (unsigned column = 0; column < columns; ++column) {
            uint32_t v = row[column * step + step / 2];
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

// "sample-kms size" prints the panel mode as WIDTHxHEIGHT. The caller
// starts the encoder for it and passes it back with the duration.
int main(int argc, char **argv)
{
    int query = argc == 2 && !strcmp(argv[1], "size");
    unsigned seconds = 0, width = 0, height = 0;
    char end;
    if (!query && (argc != 3 || sscanf(argv[1], "%u%c", &seconds, &end) != 1 ||
                   seconds > 60 ||
                   sscanf(argv[2], "%ux%u%c", &width, &height, &end) != 2 ||
                   !width || !height || width > 8192 || height > 8192))
        return 2;
    int fd = open("/dev/dri/by-path/platform-1c240000.display-controller-card", O_RDWR);
    CHECK(fd >= 0);
    uint32_t id = 0;
    struct drm_mode_card_res res = { .count_crtcs = 1, .crtc_id_ptr = (uintptr_t)&id };
    DRM(MODE_GETRESOURCES, res);
    if (res.count_crtcs != 1 || !id) return 1;
    if (query) {
        struct drm_mode_crtc crtc = { .crtc_id = id };
        current_mode(fd, &crtc);
        printf("%ux%u\n", crtc.mode.hdisplay, crtc.mode.vdisplay);
        return fflush(stdout) != 0;
    }
    unsigned step = seconds ? 3 : 1;
    size_t bytes = (size_t)(width / step) * (height / step) * 4;
    uint32_t *pixels = malloc(bytes);
    CHECK(pixels);

    int64_t start = now_ns();
    unsigned retries = 0;
    for (unsigned i = 0; i < (seconds ? seconds * FPS : 1); ++i) {
        int64_t due = start + (int64_t)i * 1000000000 / FPS;
        struct timespec t = { .tv_sec = due / 1000000000, .tv_nsec = due % 1000000000 };
        while (clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &t, NULL) == EINTR) {}
        int64_t deadline = now_ns() + 250000000;
        while (!sample(fd, id, pixels, step, width, height)) {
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

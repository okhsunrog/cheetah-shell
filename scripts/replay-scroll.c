// Run as root on the Pixel with Settings at the top, portrait, scale 3.5.
// The virtual touchscreen has its own 1440 x 3120 axis range, which libinput
// turns into fractions of the panel. The gesture covers the same part of
// the glass in either panel mode.
#include <fcntl.h>
#include <linux/uinput.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>
static int fd;
static void ev(int type, int code, int val) {
    struct input_event e = {.type = type, .code = code, .value = val};
    if (write(fd, &e, sizeof e) != sizeof e) {
        perror("write");
        exit(1);
    }
}
static void pos(int x, int y) {
    ev(EV_ABS, ABS_MT_POSITION_X, x);
    ev(EV_ABS, ABS_MT_POSITION_Y, y);
    ev(EV_SYN, SYN_REPORT, 0);
}
static void axis(int code, int limit) {
    ioctl(fd, UI_SET_ABSBIT, code);
    struct uinput_abs_setup a = {.code = code,
                                 .absinfo = {.maximum = limit, .resolution = 10}};
    ioctl(fd, UI_ABS_SETUP, &a);
}
int main(int argc, char **argv) {
    if (argc != 2 || (strcmp(argv[1], "reverse") && strcmp(argv[1], "pan"))) {
        fprintf(stderr, "usage: replay-scroll pan|reverse\n");
        return 2;
    }
    int reverse = !strcmp(argv[1], "reverse");
    fd = open("/dev/uinput", O_WRONLY | O_NONBLOCK);
    if (fd < 0) {
        perror("uinput");
        return 1;
    }
    ioctl(fd, UI_SET_EVBIT, EV_KEY);
    ioctl(fd, UI_SET_KEYBIT, BTN_TOUCH);
    ioctl(fd, UI_SET_EVBIT, EV_ABS);
    ioctl(fd, UI_SET_PROPBIT, INPUT_PROP_DIRECT);
    axis(ABS_MT_SLOT, 4);
    axis(ABS_MT_TRACKING_ID, 65535);
    axis(ABS_MT_POSITION_X, 1439);
    axis(ABS_MT_POSITION_Y, 3119);
    struct uinput_setup setup = {
        .id = {.bustype = BUS_USB, .vendor = 0x1d6b, .product = 0x1000}};
    strcpy(setup.name, "Cheetah gesture test");
    if (ioctl(fd, UI_DEV_SETUP, &setup) < 0 || ioctl(fd, UI_DEV_CREATE) < 0) {
        perror("create");
        return 1;
    }
    usleep(650000);
    int x = reverse ? 709 : 745, y = reverse ? 2230 : 2510;
    ev(EV_KEY, BTN_TOUCH, 1);
    ev(EV_ABS, ABS_MT_SLOT, 0);
    ev(EV_ABS, ABS_MT_TRACKING_ID, 1);
    pos(x, y);
    if (reverse) {
        for (int i = 1; i <= 16; i++) {
            usleep(10000);
            y -= 36;
            pos(x, y);
        }
        const int tail[] = {-35, 14, 14};
        for (int i = 0; i < 3; i++) {
            usleep(10000);
            y += tail[i];
            pos(x, y);
        }
        usleep(3000);
    } else {
        for (int i = 1; i <= 240; i++) {
            usleep(9500);
            double p = (i % 80) / 40.0;
            if (p > 1)
                p = 2 - p;
            double f = p * p * (3 - 2 * p);
            pos(x, y - 1430 * f);
        }
        usleep(25000);
    }
    ev(EV_ABS, ABS_MT_TRACKING_ID, -1);
    ev(EV_KEY, BTN_TOUCH, 0);
    ev(EV_SYN, SYN_REPORT, 0);
    usleep(reverse ? 700000 : 200000);
    ioctl(fd, UI_DEV_DESTROY);
    return 0;
}

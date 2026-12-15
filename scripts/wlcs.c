// WLCS drives the real headless executable. Only use in the isolated
// directory prepared by check-wlcs. No compositor control on the native seat.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>
#include <wlcs/display_server.h>

struct server {
    WlcsDisplayServer api;
    pid_t pid;
    unsigned clients;
};

static void failed(const char *what) {
    fprintf(stderr, "WLCS adapter: %s\n", what);
    exit(2);
}

static int connect_to(const char *name) {
    struct sockaddr_un addr = {.sun_family = AF_UNIX};
    int n = snprintf(addr.sun_path, sizeof addr.sun_path, "%s/%s",
                     getenv("XDG_RUNTIME_DIR"), name);
    if (n < 0 || (size_t)n >= sizeof addr.sun_path)
        failed("runtime path too long");
    int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (fd < 0)
        failed("socket");
    if (connect(fd, (struct sockaddr *)&addr, sizeof addr) == 0)
        return fd;
    close(fd);
    return -1;
}

static void start(WlcsDisplayServer *base) {
    struct server *s = (struct server *)base;
    char *args[] = {getenv("CHEETAH_WLCS_BINARY"), "--test-mode", NULL};
    if (!args[0] || !getenv("XDG_RUNTIME_DIR"))
        failed("run via scripts/check-wlcs");
    posix_spawn_file_actions_t files;
    const char *log = getenv("CHEETAH_WLCS_LOG");
    if (!log || posix_spawn_file_actions_init(&files) != 0 ||
        posix_spawn_file_actions_addopen(&files, STDOUT_FILENO, log,
                                         O_CREAT | O_WRONLY | O_APPEND, 0600) ||
        posix_spawn_file_actions_adddup2(&files, STDOUT_FILENO, STDERR_FILENO) ||
        posix_spawn(&s->pid, args[0], &files, NULL, args, environ) != 0)
        failed("starting compositor");
    posix_spawn_file_actions_destroy(&files);
    for (int i = 0; i < 2000; ++i) {
        if (waitpid(s->pid, NULL, WNOHANG) == s->pid)
            failed("compositor exited before its first frame");
        int fd = connect_to("cheetah-test.sock");
        if (fd >= 0) {
            close(fd);
            return;
        }
        usleep(10000);
    }
    kill(s->pid, SIGKILL);
    waitpid(s->pid, NULL, 0);
    failed("compositor startup timed out");
}

static void control(const char *command) {
    int fd = connect_to("cheetah-test.sock");
    if (fd < 0)
        failed("test socket unavailable");
    struct timeval timeout = {.tv_sec = 10};
    if (setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof timeout) ||
        send(fd, command, strlen(command), MSG_NOSIGNAL) != (ssize_t)strlen(command))
        failed("test command failed");
    char reply[1024];
    ssize_t n = recv(fd, reply, sizeof reply, 0);
    if (n <= 0 || reply[0] != '{')
        failed("expected JSON from test socket");
    close(fd);
}

static void stop(WlcsDisplayServer *base) {
    struct server *s = (struct server *)base;
    if (s->pid <= 0)
        return;
    control("quit\n");
    for (int i = 0; i < 1000; ++i) {
        int status = 0;
        pid_t child = waitpid(s->pid, &status, WNOHANG);
        if (child == s->pid) {
            s->pid = 0;
            if (!WIFEXITED(status) || WEXITSTATUS(status))
                failed("compositor failed");
            return;
        }
        if (child < 0 && errno != EINTR)
            failed("waitpid");
        usleep(10000);
    }
    kill(s->pid, SIGKILL);
    waitpid(s->pid, NULL, 0);
    failed("compositor shutdown timed out");
}

static int client(WlcsDisplayServer *base) {
    struct server *s = (struct server *)base;
    // The frame tests create a second independently visible window.
    // Overview keeps both cards live without forcing hidden app callbacks.
    if (++s->clients == 2) {
        control("scene overview\n");
        control("advance 1000ms\n");
    }
    int fd = connect_to("cheetah-shell-0");
    if (fd < 0)
        failed("could not connect to Wayland socket");
    return fd;
}

// The mobile layout places all toplevels. Only run parent-relative
// tests that are independent of the requested global coordinates.
static void position(WlcsDisplayServer *base, wl_display *client_display,
                     wl_surface *surface, int x, int y) {
    (void)base;
    (void)client_display;
    (void)surface;
    (void)x;
    (void)y;
}

static WlcsPointer *pointer(WlcsDisplayServer *base) {
    stop(base);
    failed("this WLCS subset does not support free-positioned pointer tests");
    return NULL;
}

static WlcsTouch *touch(WlcsDisplayServer *base) {
    stop(base);
    failed("this WLCS subset does not support free-positioned touch tests");
    return NULL;
}

static WlcsDisplayServer *create(int argc, const char **argv) {
    (void)argc;
    (void)argv;
    struct server *s = calloc(1, sizeof *s);
    if (!s)
        failed("allocation");
    s->api = (WlcsDisplayServer){
        .version = 1,
        .start = start,
        .stop = stop,
        .create_client_socket = client,
        .position_window_absolute = position,
        .create_pointer = pointer,
        .create_touch = touch,
    };
    return &s->api;
}

static void destroy(WlcsDisplayServer *base) {
    stop(base);
    free(base);
}

const WlcsServerIntegration wlcs_server_integration = {
    .version = 1, .create_server = create, .destroy_server = destroy,
};

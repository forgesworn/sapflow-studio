// Class-compliant USB rawmidi device I/O helper for Linux.
#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stddef.h>
#include <stdint.h>
#include <sys/stat.h>
#include <unistd.h>

int sf_midi_linux_open(const char *path) {
    if (!path)
        return -1;
    int fd = open(path, O_RDONLY | O_NONBLOCK | O_CLOEXEC | O_NOFOLLOW);
    if (fd < 0)
        return -1;
    struct stat st;
    if (fstat(fd, &st) != 0 || !S_ISCHR(st.st_mode)) {
        close(fd);
        return -1;
    }
    return fd;
}

int sf_midi_linux_read(int fd, uint8_t *buf, size_t cap, int timeout_ms) {
    if (fd < 0 || !buf || cap == 0)
        return -1;
    struct pollfd pfd;
    pfd.fd = fd;
    pfd.events = POLLIN;
    pfd.revents = 0;
    int ready = poll(&pfd, 1, timeout_ms);
    if (ready < 0)
        return errno == EINTR ? 0 : -1;
    if (ready == 0)
        return 0;
    if (pfd.revents & (POLLERR | POLLHUP | POLLNVAL))
        return -2;
    if (!(pfd.revents & POLLIN))
        return 0;
    ssize_t n = read(fd, buf, cap);
    if (n > 0)
        return (int)n;
    if (n == 0)
        return -2;
    if (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR)
        return 0;
    if (errno == ENODEV || errno == EIO || errno == EPIPE || errno == EBADF)
        return -2;
    return -1;
}

void sf_midi_linux_close(int fd) {
    if (fd >= 0)
        close(fd);
}

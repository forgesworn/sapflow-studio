// Small V4L2 adapter. Keep kernel structs and ioctl numbers in the system ABI.
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <time.h>
#include <linux/videodev2.h>
#include <unistd.h>

enum { BUFFERS = 4 };
struct sf_camera {
    int fd, streaming;
    struct { void *data; size_t length; } planes[BUFFERS];
    uint32_t last;
    int received;
};

static int request(int fd, unsigned long cmd, void *arg) {
    int result;
    do { result = ioctl(fd, cmd, arg); } while (result == -1 && errno == EINTR);
    return result;
}

void sf_v4l_close(struct sf_camera *camera) {
    enum v4l2_buf_type type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
    if (camera->streaming) request(camera->fd, VIDIOC_STREAMOFF, &type);
    for (int i = 0; i < BUFFERS; ++i) {
        if (camera->planes[i].length)
            munmap(camera->planes[i].data, camera->planes[i].length);
    }
    close(camera->fd);
    free(camera);
}

struct sf_camera *sf_v4l_open(const char *path) {
    int fd = open(path, O_RDWR | O_NONBLOCK | O_CLOEXEC | O_NOFOLLOW);
    if (fd < 0) return NULL;
    struct sf_camera *camera = calloc(1, sizeof(*camera));
    if (!camera) { close(fd); return NULL; }
    camera->fd = fd;
    struct v4l2_capability cap = {0};
    if (request(fd, VIDIOC_QUERYCAP, &cap) < 0) goto fail;
    uint32_t flags = cap.capabilities & V4L2_CAP_DEVICE_CAPS ? cap.device_caps : cap.capabilities;
    if (!(flags & V4L2_CAP_VIDEO_CAPTURE) || !(flags & V4L2_CAP_STREAMING)) goto fail;

    enum v4l2_buf_type type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
    struct v4l2_format format = { .type = type };
    format.fmt.pix.width = 1280;
    format.fmt.pix.height = 720;
    format.fmt.pix.pixelformat = V4L2_PIX_FMT_MJPEG;
    format.fmt.pix.field = V4L2_FIELD_NONE;
    if (request(fd, VIDIOC_S_FMT, &format) < 0 ||
        format.fmt.pix.pixelformat != V4L2_PIX_FMT_MJPEG ||
        format.fmt.pix.width != 1280 || format.fmt.pix.height != 720) goto fail;
    struct v4l2_streamparm timing = { .type = type };
    timing.parm.capture.timeperframe = (struct v4l2_fract){1, 30};
    request(fd, VIDIOC_S_PARM, &timing); // optional on fixed-rate cameras
    struct v4l2_requestbuffers buffers = {
        .type = type, .memory = V4L2_MEMORY_MMAP, .count = BUFFERS
    };
    if (request(fd, VIDIOC_REQBUFS, &buffers) < 0 ||
        buffers.count < 2 || buffers.count > BUFFERS) goto fail;
    for (unsigned int i = 0; i < buffers.count; ++i) {
        struct v4l2_buffer b = { .index = i, .type = type, .memory = V4L2_MEMORY_MMAP };
        if (request(fd, VIDIOC_QUERYBUF, &b) < 0 || !b.length || b.length > 16*1024*1024) goto fail;
        void *plane = mmap(NULL, b.length, PROT_READ | PROT_WRITE, MAP_SHARED, fd, b.m.offset);
        if (plane == MAP_FAILED) goto fail;
        camera->planes[i].data = plane;
        camera->planes[i].length = b.length;
        if (request(fd, VIDIOC_QBUF, &b) < 0) goto fail;
    }
    if (request(fd, VIDIOC_STREAMON, &type) < 0) goto fail;
    camera->streaming = 1;
    return camera;
fail:
    sf_v4l_close(camera);
    return NULL;
}

int sf_v4l_read(struct sf_camera *camera, uint8_t *bytes, size_t capacity, uint32_t *missed) {
    struct pollfd fd = { .fd = camera->fd, .events = POLLIN };
    int ready = poll(&fd, 1, 100);
    if (!ready || (ready < 0 && errno == EINTR)) return 0;
    if (ready < 0 || !(fd.revents & POLLIN)) return -1;
    struct v4l2_buffer b = { .type = V4L2_BUF_TYPE_VIDEO_CAPTURE, .memory = V4L2_MEMORY_MMAP };
    if (request(fd.fd, VIDIOC_DQBUF, &b) < 0) return errno == EAGAIN ? 0 : -1;
    if (b.index >= BUFFERS || !camera->planes[b.index].length ||
        b.bytesused > camera->planes[b.index].length || b.bytesused > capacity ||
        b.bytesused > INT_MAX) return -1;
    uint32_t distance = b.sequence - camera->last;
    if (camera->received && distance > 1 && distance < INT_MAX) *missed += distance - 1;
    camera->last = b.sequence;
    camera->received = 1;
    if ((b.flags & V4L2_BUF_FLAG_ERROR) || !b.bytesused) {
        *missed += 1;
        b.bytesused = 0;
    }
    int length = (int)b.bytesused;
    if (length) memcpy(bytes, camera->planes[b.index].data, length);
    if (request(fd.fd, VIDIOC_QBUF, &b) < 0) return -1;
    return length;
}

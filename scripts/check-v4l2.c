// Linux-only driver fixture. Real open/poll/mmap, synthetic ioctl responses.
// Run in a disposable directory. Never opens a camera or requires root.
#include <assert.h>
#include <stdio.h>
#include <sys/ioctl.h>
static int fixture_ioctl(int, unsigned long, void *);
#define ioctl fixture_ioctl
#include "../crates/studio-video/native/v4l2.c"
#undef ioctl

enum mode { NORMAL, METADATA, WRONG_SIZE, SHORT_BUFFER, BAD_INDEX, CORRUPT };
static enum mode mode;
static int queued, stopped;
static unsigned sequence;

static int fixture_ioctl(int fd, unsigned long cmd, void *arg) {
    assert(fd >= 0);
    switch (cmd) {
        case VIDIOC_QUERYCAP: {
            struct v4l2_capability *cap = arg;
            cap->capabilities = V4L2_CAP_DEVICE_CAPS;
            cap->device_caps = V4L2_CAP_STREAMING |
                (mode == METADATA ? V4L2_CAP_META_CAPTURE : V4L2_CAP_VIDEO_CAPTURE);
            return 0;
        }
        case VIDIOC_S_FMT: {
            struct v4l2_format *f = arg;
            assert(f->fmt.pix.width == 1280 && f->fmt.pix.height == 720);
            assert(f->fmt.pix.pixelformat == V4L2_PIX_FMT_MJPEG);
            if (mode == WRONG_SIZE) f->fmt.pix.width = 640;
            return 0;
        }
        case VIDIOC_S_PARM: errno = EINVAL; return -1; // fixed frame rate
        case VIDIOC_REQBUFS:
            ((struct v4l2_requestbuffers *)arg)->count = 2;
            return 0;
        case VIDIOC_QUERYBUF:
            ((struct v4l2_buffer *)arg)->length = 4096;
            return 0;
        case VIDIOC_QBUF: ++queued; return 0;
        case VIDIOC_DQBUF: {
            struct v4l2_buffer *b = arg;
            b->bytesused = mode == SHORT_BUFFER ? 4097 : 4;
            b->index = mode == BAD_INDEX ? 16 : 0;
            b->sequence = sequence++;
            if (mode == CORRUPT) b->flags |= V4L2_BUF_FLAG_ERROR;
            return 0;
        }
        case VIDIOC_STREAMON: return 0;
        case VIDIOC_STREAMOFF: ++stopped; return 0;
        default: abort();
    }
}

int main(void) {
    char path[] = "/tmp/studio-camera-XXXXXX";
    int fd = mkstemp(path);
    assert(fd >= 0 && !ftruncate(fd, 4096));
    assert(write(fd, "test", 4) == 4);
    close(fd);
    mode = METADATA;
    assert(!sf_v4l_open(path));
    mode = WRONG_SIZE;
    assert(!sf_v4l_open(path));
    mode = NORMAL;
    struct sf_camera *camera = sf_v4l_open(path);
    unlink(path);
    assert(camera && queued == 2);
    uint32_t lost = 0;
    uint8_t bytes[4] = {0};
    assert(sf_v4l_read(camera, bytes, sizeof(bytes), &lost) == 4);
    assert(!memcmp(bytes, "test", 4) && queued == 3);
    sequence += 2;
    mode = CORRUPT;
    assert(sf_v4l_read(camera, bytes, sizeof(bytes), &lost) == 0);
    assert(lost == 3 && queued == 4);
    mode = SHORT_BUFFER;
    assert(sf_v4l_read(camera, bytes, sizeof(bytes), &lost) == -1);
    mode = BAD_INDEX;
    assert(sf_v4l_read(camera, bytes, sizeof(bytes), &lost) == -1);
    mode = NORMAL;
    assert(sf_v4l_read(camera, bytes, 3, &lost) == -1);
    sf_v4l_close(camera);
    assert(stopped == 1);
    puts("V4L2 fixture passed");
}

// Linux-only driver fixture. Real open/poll/mmap, synthetic ioctl responses.
// Run in a disposable directory. Never opens a camera or requires root.
#include <assert.h>
#include <stdio.h>
#include <sys/ioctl.h>
static int fixture_ioctl(int, unsigned long, void *);
#define ioctl fixture_ioctl
#include "../crates/studio-video/native/v4l2.c"
#undef ioctl

enum mode {
    NORMAL,
    METADATA,
    WRONG_SIZE,
    SHORT_BUFFER,
    BAD_INDEX,
    CORRUPT,
    PROFILE_4K_NV12,
    PROFILE_4K_YUYV,
    PROFILE_4K_P010,
    PROFILE_4K_MJPEG_FALLBACK,
    PROFILE_4K_MPLANE_NV12
};
static enum mode mode;
static int queued, stopped;
static unsigned sequence;

static int fixture_ioctl(int fd, unsigned long cmd, void *arg) {
    assert(fd >= 0);
    switch (cmd) {
        case VIDIOC_QUERYCAP: {
            struct v4l2_capability *cap = arg;
            cap->capabilities = V4L2_CAP_DEVICE_CAPS;
            uint32_t cap_type = (mode == METADATA) ? V4L2_CAP_META_CAPTURE :
                                (mode == PROFILE_4K_MPLANE_NV12) ? V4L2_CAP_VIDEO_CAPTURE_MPLANE :
                                V4L2_CAP_VIDEO_CAPTURE;
            cap->device_caps = V4L2_CAP_STREAMING | cap_type;
            return 0;
        }
        case VIDIOC_S_FMT: {
            struct v4l2_format *f = arg;
            if (mode == PROFILE_4K_MPLANE_NV12) {
                assert(f->type == V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE);
                assert(f->fmt.pix_mp.width == 3840 && f->fmt.pix_mp.height == 2160);
                if (f->fmt.pix_mp.pixelformat != V4L2_PIX_FMT_NV12) {
                    errno = EINVAL;
                    return -1;
                }
                f->fmt.pix_mp.num_planes = 1;
                f->fmt.pix_mp.plane_fmt[0].bytesperline = 3840;
                return 0;
            }
            if (mode == PROFILE_4K_NV12) {
                assert(f->fmt.pix.width == 3840 && f->fmt.pix.height == 2160);
                if (f->fmt.pix.pixelformat != V4L2_PIX_FMT_NV12) {
                    errno = EINVAL;
                    return -1;
                }
                f->fmt.pix.bytesperline = 3968;
                return 0;
            }
            if (mode == PROFILE_4K_YUYV) {
                assert(f->fmt.pix.width == 3840 && f->fmt.pix.height == 2160);
                if (f->fmt.pix.pixelformat != V4L2_PIX_FMT_YUYV) {
                    errno = EINVAL;
                    return -1;
                }
                f->fmt.pix.bytesperline = 7680;
                return 0;
            }
            if (mode == PROFILE_4K_P010) {
                assert(f->fmt.pix.width == 3840 && f->fmt.pix.height == 2160);
                if (f->fmt.pix.pixelformat != V4L2_PIX_FMT_P010) {
                    errno = EINVAL;
                    return -1;
                }
                f->fmt.pix.bytesperline = 7680;
                return 0;
            }
            if (mode == PROFILE_4K_MJPEG_FALLBACK) {
                assert(f->fmt.pix.width == 3840 && f->fmt.pix.height == 2160);
                if (f->fmt.pix.pixelformat != V4L2_PIX_FMT_MJPEG) {
                    errno = EINVAL;
                    return -1;
                }
                f->fmt.pix.bytesperline = 0;
                return 0;
            }
            assert(f->fmt.pix.width == 1280 && f->fmt.pix.height == 720);
            if (mode == WRONG_SIZE) {
                f->fmt.pix.width = 640;
                return 0;
            }
            assert(f->fmt.pix.pixelformat == V4L2_PIX_FMT_MJPEG);
            return 0;
        }
        case VIDIOC_S_PARM: errno = EINVAL; return -1; // fixed frame rate
        case VIDIOC_REQBUFS: {
            struct v4l2_requestbuffers *req = arg;
            req->count = req->count ? 2 : 0;
            return 0;
        }
        case VIDIOC_QUERYBUF: {
            struct v4l2_buffer *b = arg;
            if (b->type == V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE) {
                b->m.planes[0].length = 4096;
            } else {
                b->length = 4096;
            }
            return 0;
        }
        case VIDIOC_QBUF: ++queued; return 0;
        case VIDIOC_DQBUF: {
            struct v4l2_buffer *b = arg;
            uint32_t used = mode == SHORT_BUFFER ? 4097 : 4;
            b->index = mode == BAD_INDEX ? 16 : 0;
            b->sequence = sequence++;
            if (mode == CORRUPT) b->flags |= V4L2_BUF_FLAG_ERROR;
            if (b->type == V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE) {
                b->m.planes[0].bytesused = used;
            } else {
                b->bytesused = used;
            }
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

    uint32_t out_fmt = 99, out_stride = 0;
    mode = PROFILE_4K_NV12;
    camera = sf_v4l_open_profile(path, 3840, 2160, 60, 1, 1, &out_fmt, &out_stride);
    assert(camera && out_fmt == 1 && out_stride == 3968);
    assert(sf_v4l_read(camera, bytes, sizeof(bytes), &lost) == 4);
    sf_v4l_close(camera);

    mode = PROFILE_4K_YUYV;
    camera = sf_v4l_open_profile(path, 3840, 2160, 60, 1, 3, &out_fmt, &out_stride);
    assert(camera && out_fmt == 3 && out_stride == 7680);
    sf_v4l_close(camera);

    mode = PROFILE_4K_P010;
    camera = sf_v4l_open_profile(path, 3840, 2160, 60, 1, 2, &out_fmt, &out_stride);
    assert(camera && out_fmt == 2 && out_stride == 7680);
    sf_v4l_close(camera);

    mode = PROFILE_4K_MJPEG_FALLBACK;
    camera = sf_v4l_open_profile(path, 3840, 2160, 60, 1, 1, &out_fmt, &out_stride);
    assert(camera && out_fmt == 5 && out_stride == 0);
    sf_v4l_close(camera);

    mode = PROFILE_4K_MPLANE_NV12;
    camera = sf_v4l_open_profile(path, 3840, 2160, 60, 1, 1, &out_fmt, &out_stride);
    assert(camera && out_fmt == 1 && out_stride == 3840);
    assert(sf_v4l_read(camera, bytes, sizeof(bytes), &lost) == 4);
    sf_v4l_close(camera);

    unlink(path);
    puts("V4L2 fixture passed");
}

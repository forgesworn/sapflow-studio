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

#ifndef V4L2_PIX_FMT_P010
#define V4L2_PIX_FMT_P010 v4l2_fourcc('P', '0', '1', '0')
#endif

static uint32_t sf_to_v4l_fourcc(uint32_t pixel_format) {
    switch (pixel_format) {
    case 0:
        return V4L2_PIX_FMT_BGR32;
    case 1:
        return V4L2_PIX_FMT_NV12;
    case 2:
        return V4L2_PIX_FMT_P010;
    case 3:
        return V4L2_PIX_FMT_YUYV;
    case 4:
        return V4L2_PIX_FMT_UYVY;
    case 5:
    default:
        return V4L2_PIX_FMT_MJPEG;
    }
}

enum { BUFFERS = 4 };
struct sf_camera {
    int fd, streaming, mplane, requested;
    enum v4l2_buf_type buf_type;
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
    if (!camera) return;
    enum v4l2_buf_type type =
        camera->buf_type ? camera->buf_type : V4L2_BUF_TYPE_VIDEO_CAPTURE;
    if (camera->streaming) request(camera->fd, VIDIOC_STREAMOFF, &type);
    for (int i = 0; i < BUFFERS; ++i) {
        if (camera->planes[i].length)
            munmap(camera->planes[i].data, camera->planes[i].length);
    }
    if (camera->requested && camera->fd >= 0) {
        struct v4l2_requestbuffers release = {
            .type = type, .memory = V4L2_MEMORY_MMAP, .count = 0
        };
        request(camera->fd, VIDIOC_REQBUFS, &release);
    }
    if (camera->fd >= 0) close(camera->fd);
    free(camera);
}

static uint32_t sf_from_v4l_fourcc(uint32_t fourcc, uint32_t fallback) {
    switch (fourcc) {
    case V4L2_PIX_FMT_BGR32:
        return 0;
    case V4L2_PIX_FMT_NV12:
        return 1;
    case V4L2_PIX_FMT_P010:
        return 2;
    case V4L2_PIX_FMT_YUYV:
        return 3;
    case V4L2_PIX_FMT_UYVY:
        return 4;
    case V4L2_PIX_FMT_MJPEG:
        return 5;
    default:
        return fallback;
    }
}

struct sf_camera *sf_v4l_open_profile(const char *path, uint32_t width, uint32_t height,
                                      uint32_t fps_num, uint32_t fps_den, uint32_t pixel_format,
                                      uint32_t *out_pixel_format, uint32_t *out_stride) {
    if (!path || width < 640 || height < 360 || (width & 1) || (height & 1))
        return NULL;
    int fd = open(path, O_RDWR | O_NONBLOCK | O_CLOEXEC | O_NOFOLLOW);
    if (fd < 0) return NULL;
    struct sf_camera *camera = calloc(1, sizeof(*camera));
    if (!camera) { close(fd); return NULL; }
    camera->fd = fd;
    struct v4l2_capability cap = {0};
    if (request(fd, VIDIOC_QUERYCAP, &cap) < 0) goto fail;
    uint32_t flags = cap.capabilities & V4L2_CAP_DEVICE_CAPS ? cap.device_caps : cap.capabilities;
    if (!(flags & V4L2_CAP_STREAMING)) goto fail;
    int has_single = (flags & V4L2_CAP_VIDEO_CAPTURE) != 0;
    int has_mplane = (flags & V4L2_CAP_VIDEO_CAPTURE_MPLANE) != 0;
    if (!has_single && !has_mplane) goto fail;

    uint32_t candidates[6];
    int candidate_count = 0;
    if (pixel_format == 2) {
        candidates[candidate_count++] = V4L2_PIX_FMT_P010;
    } else {
        uint32_t order[5] = {
            V4L2_PIX_FMT_NV12, V4L2_PIX_FMT_YUYV, V4L2_PIX_FMT_UYVY,
            V4L2_PIX_FMT_MJPEG, V4L2_PIX_FMT_BGR32
        };
        candidates[candidate_count++] = sf_to_v4l_fourcc(pixel_format);
        for (int i = 0; i < 5; ++i) {
            if (order[i] != candidates[0])
                candidates[candidate_count++] = order[i];
        }
    }

    enum v4l2_buf_type try_types[2];
    int try_count = 0;
    if (has_single) try_types[try_count++] = V4L2_BUF_TYPE_VIDEO_CAPTURE;
    if (has_mplane) try_types[try_count++] = V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;

    struct v4l2_format format = {0};
    int matched = 0;
    uint32_t chosen_fourcc = 0;
    uint32_t chosen_stride = 0;
    enum v4l2_buf_type type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
    for (int t = 0; t < try_count && !matched; ++t) {
        type = try_types[t];
        int is_mp = (type == V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE);
        for (int i = 0; i < candidate_count; ++i) {
            memset(&format, 0, sizeof(format));
            format.type = type;
            if (is_mp) {
                format.fmt.pix_mp.width = width;
                format.fmt.pix_mp.height = height;
                format.fmt.pix_mp.pixelformat = candidates[i];
                format.fmt.pix_mp.field = V4L2_FIELD_NONE;
                format.fmt.pix_mp.num_planes = 1;
                format.fmt.pix_mp.colorspace =
                    (candidates[i] == V4L2_PIX_FMT_P010) ? V4L2_COLORSPACE_BT2020 : V4L2_COLORSPACE_REC709;
                if (request(fd, VIDIOC_S_FMT, &format) >= 0 &&
                    format.fmt.pix_mp.pixelformat == candidates[i] &&
                    format.fmt.pix_mp.width == width &&
                    format.fmt.pix_mp.height == height &&
                    format.fmt.pix_mp.num_planes == 1) {
                    matched = 1;
                    camera->mplane = 1;
                    chosen_fourcc = format.fmt.pix_mp.pixelformat;
                    chosen_stride = format.fmt.pix_mp.plane_fmt[0].bytesperline;
                    break;
                }
            } else {
                format.fmt.pix.width = width;
                format.fmt.pix.height = height;
                format.fmt.pix.pixelformat = candidates[i];
                format.fmt.pix.field = V4L2_FIELD_NONE;
                format.fmt.pix.colorspace =
                    (candidates[i] == V4L2_PIX_FMT_P010) ? V4L2_COLORSPACE_BT2020 : V4L2_COLORSPACE_REC709;
                if (request(fd, VIDIOC_S_FMT, &format) >= 0 &&
                    format.fmt.pix.pixelformat == candidates[i] &&
                    format.fmt.pix.width == width &&
                    format.fmt.pix.height == height) {
                    matched = 1;
                    camera->mplane = 0;
                    chosen_fourcc = format.fmt.pix.pixelformat;
                    chosen_stride = format.fmt.pix.bytesperline;
                    break;
                }
            }
        }
    }
    if (!matched) goto fail;
    camera->buf_type = type;

    if (out_pixel_format)
        *out_pixel_format = sf_from_v4l_fourcc(chosen_fourcc, pixel_format);
    if (out_stride)
        *out_stride = chosen_stride;

    struct v4l2_streamparm timing = { .type = type };
    timing.parm.capture.timeperframe = (struct v4l2_fract){
        fps_den ? fps_den : 1,
        fps_num ? fps_num : 30
    };
    request(fd, VIDIOC_S_PARM, &timing); // optional on fixed-rate cameras
    struct v4l2_requestbuffers buffers = {
        .type = type, .memory = V4L2_MEMORY_MMAP, .count = BUFFERS
    };
    if (request(fd, VIDIOC_REQBUFS, &buffers) < 0 ||
        buffers.count < 2 || buffers.count > BUFFERS) goto fail;
    camera->requested = 1;
    for (unsigned int i = 0; i < buffers.count; ++i) {
        struct v4l2_plane mp = {0};
        struct v4l2_buffer b = { .index = i, .type = type, .memory = V4L2_MEMORY_MMAP };
        if (camera->mplane) {
            b.m.planes = &mp;
            b.length = 1;
        }
        if (request(fd, VIDIOC_QUERYBUF, &b) < 0) goto fail;
        uint32_t length = camera->mplane ? mp.length : b.length;
        uint32_t offset = camera->mplane ? mp.m.mem_offset : b.m.offset;
        if (!length || length > 64u * 1024u * 1024u) goto fail;
        void *plane = mmap(NULL, length, PROT_READ | PROT_WRITE, MAP_SHARED, fd, offset);
        if (plane == MAP_FAILED) goto fail;
        camera->planes[i].data = plane;
        camera->planes[i].length = length;
        if (request(fd, VIDIOC_QBUF, &b) < 0) goto fail;
    }
    if (request(fd, VIDIOC_STREAMON, &type) < 0) goto fail;
    camera->streaming = 1;
    return camera;
fail:
    sf_v4l_close(camera);
    return NULL;
}

struct sf_camera *sf_v4l_open(const char *path) {
    uint32_t fmt = 0, stride = 0;
    return sf_v4l_open_profile(path, 1280, 720, 30, 1, 5, &fmt, &stride);
}

int sf_v4l_read(struct sf_camera *camera, uint8_t *bytes, size_t capacity, uint32_t *missed) {
    if (!camera || !bytes || !missed) return -1;
    struct pollfd fd = { .fd = camera->fd, .events = POLLIN };
    int ready = poll(&fd, 1, 50);
    if (!ready || (ready < 0 && errno == EINTR)) return 0;
    if (ready < 0 || (fd.revents & (POLLERR | POLLHUP | POLLNVAL)) || !(fd.revents & POLLIN))
        return -1;
    struct v4l2_plane mp = {0};
    struct v4l2_buffer b = {
        .type = camera->buf_type ? camera->buf_type : V4L2_BUF_TYPE_VIDEO_CAPTURE,
        .memory = V4L2_MEMORY_MMAP
    };
    if (camera->mplane) {
        b.m.planes = &mp;
        b.length = 1;
    }
    if (request(fd.fd, VIDIOC_DQBUF, &b) < 0) return errno == EAGAIN ? 0 : -1;
    uint32_t bytesused = camera->mplane ? mp.bytesused : b.bytesused;
    if (b.index >= BUFFERS || !camera->planes[b.index].length ||
        bytesused > camera->planes[b.index].length || bytesused > capacity ||
        bytesused > INT_MAX) return -1;
    uint32_t distance = b.sequence - camera->last;
    if (camera->received && distance > 1 && distance < INT_MAX) *missed += distance - 1;
    camera->last = b.sequence;
    camera->received = 1;
    if ((b.flags & V4L2_BUF_FLAG_ERROR) || !bytesused) {
        *missed += 1;
        bytesused = 0;
    }
    int length = (int)bytesused;
    if (length) memcpy(bytes, camera->planes[b.index].data, length);
    if (request(fd.fd, VIDIOC_QBUF, &b) < 0) return -1;
    return length;
}

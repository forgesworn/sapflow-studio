// Runtime-loaded Linux hardware video encoder (NVENC via libcuda +
// libnvidia-encode, and VA-API via libva + libva-drm). Zero external
// compile-time graphics headers required; returns NULL cleanly on systems
// without a compatible GPU driver so CPU OpenH264 fallback engages seamlessly.
#include <dlfcn.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

enum {
    SF_CODEC_H264 = 0,
    SF_CODEC_HEVC = 1,
    SF_BACKEND_NVENC = 1,
    SF_BACKEND_VAAPI = 2
};

// ---- VA-API 1.x binary ABI constants (LP64 Linux x86_64 & aarch64) ----
typedef void *VADisplay;
typedef int VAStatus;
typedef unsigned int VAGenericID;
typedef VAGenericID VAConfigID;
typedef VAGenericID VAContextID;
typedef VAGenericID VASurfaceID;
typedef VAGenericID VABufferID;
typedef VAGenericID VAImageID;

enum {
    SF_VA_INVALID_ID = 0xffffffffu,
    SF_VA_STATUS_SUCCESS = 0,
    SF_VA_RT_FORMAT_YUV420 = 0x00000001u,
    SF_VA_RT_FORMAT_YUV420_10 = 0x00000100u,
    SF_VA_PROFILE_H264_MAIN = 6,
    SF_VA_PROFILE_H264_HIGH = 7,
    SF_VA_PROFILE_HEVC_MAIN = 17,
    SF_VA_PROFILE_HEVC_MAIN10 = 18,
    SF_VA_ENTRYPOINT_ENC_SLICE = 6,
    SF_VA_ENTRYPOINT_ENC_SLICE_LP = 8,
    SF_VA_ATTRIB_RATE_CONTROL = 1,
    SF_VA_RC_CBR = 0x00000002u,
    SF_VA_CODED_BUF_TYPE = 21,
    SF_VA_ENC_SEQ_BUF_TYPE = 22,
    SF_VA_ENC_PIC_BUF_TYPE = 23,
    SF_VA_ENC_SLICE_BUF_TYPE = 24,
    SF_VA_ENC_MISC_BUF_TYPE = 27,
    SF_VA_MISC_FRAMERATE = 0,
    SF_VA_MISC_RATECONTROL = 1
};

typedef struct {
    int type;
    uint32_t value;
} sf_va_config_attrib;

typedef struct {
    uint32_t fourcc;
    uint32_t byte_order;
    uint32_t bits_per_pixel;
    uint32_t depth;
    uint32_t red_mask;
    uint32_t green_mask;
    uint32_t blue_mask;
    uint32_t alpha_mask;
} sf_va_image_format;

typedef struct {
    VAImageID image_id;
    sf_va_image_format format;
    VABufferID buf;
    uint16_t width;
    uint16_t height;
    uint32_t data_size;
    uint32_t num_planes;
    uint32_t pitches[3];
    uint32_t offsets[3];
    int32_t num_palette_entries;
    int32_t entry_bytes;
    int8_t component_order[4];
} sf_va_image;

typedef struct {
    uint32_t size;
    uint32_t bit_offset;
    uint32_t status;
    uint32_t reserved;
    void *buf;
    void *next;
} sf_va_coded_segment;

// ---- CUDA / NVENC minimal ABI definitions ----
typedef int CUresult;
typedef int CUdevice;
typedef void *CUcontext;

typedef struct {
    uint32_t Data1;
    uint16_t Data2;
    uint16_t Data3;
    uint8_t Data4[8];
} sf_guid;

struct sf_nvenc_fns {
    uint32_t version;
    uint32_t reserved;
    int (*open_encode_session)(void *, uint32_t, void **);
    void *get_encode_guid_count;
    void *get_encode_profile_guid_count;
    void *get_encode_profile_guids;
    void *get_encode_guids;
    void *get_input_fmt_count;
    void *get_input_fmts;
    void *get_encode_caps;
    void *get_preset_count;
    void *get_preset_guids;
    int (*get_preset_config)(void *, sf_guid, sf_guid, void *);
    int (*initialize_encoder)(void *, void *);
    int (*create_input_buffer)(void *, void *);
    int (*destroy_input_buffer)(void *, void *);
    int (*create_bitstream_buffer)(void *, void *);
    int (*destroy_bitstream_buffer)(void *, void *);
    int (*encode_picture)(void *, void *);
    int (*lock_bitstream)(void *, void *);
    int (*unlock_bitstream)(void *, void *);
    int (*lock_input_buffer)(void *, void *);
    int (*unlock_input_buffer)(void *, void *);
    void *get_encode_stats;
    void *register_async_event;
    void *unregister_async_event;
    void *map_input_resource;
    void *unmap_input_resource;
    int (*destroy_encoder)(void *);
    void *invalidate_ref_frames;
    int (*open_encode_session_ex)(void *, void **);
    void *register_resource;
    void *unregister_resource;
    int (*reconfigure_encoder)(void *, void *);
    void *reserved1;
    void *create_mv_buffer;
    void *destroy_mv_buffer;
    void *run_motion_estimation_only;
    void *get_last_error;
    void *set_iocustreams;
    int (*get_preset_config_ex)(void *, sf_guid, sf_guid, uint32_t, void *);
    void *reserved2[277];
};

struct sf_hw_enc {
    uint32_t backend;
    uint32_t width;
    uint32_t height;
    uint32_t fps_num;
    uint32_t fps_den;
    uint32_t bitrate_bps;
    uint32_t codec;
    uint32_t is_10bit;
    uint32_t seq_dirty;
    uint64_t frame_idx;
    uint16_t idr_counter;

    // VA-API handles (when backend == SF_BACKEND_VAAPI)
    void *lib_va;
    void *lib_va_drm;
    int drm_fd;
    VADisplay va_dpy;
    VAConfigID va_cfg;
    VAContextID va_ctx;
    VASurfaceID va_in_surf;
    VASurfaceID va_recon[2];
    VABufferID va_coded;
    VAStatus (*va_terminate)(VADisplay);
    VAStatus (*va_destroy_config)(VADisplay, VAConfigID);
    VAStatus (*va_destroy_context)(VADisplay, VAContextID);
    VAStatus (*va_destroy_surfaces)(VADisplay, VASurfaceID *, int);
    VAStatus (*va_create_buffer)(VADisplay, VAContextID, int, unsigned int, unsigned int, void *, VABufferID *);
    VAStatus (*va_destroy_buffer)(VADisplay, VABufferID);
    VAStatus (*va_derive_image)(VADisplay, VASurfaceID, sf_va_image *);
    VAStatus (*va_destroy_image)(VADisplay, VAImageID);
    VAStatus (*va_map_buffer)(VADisplay, VABufferID, void **);
    VAStatus (*va_unmap_buffer)(VADisplay, VABufferID);
    VAStatus (*va_begin_picture)(VADisplay, VAContextID, VASurfaceID);
    VAStatus (*va_render_picture)(VADisplay, VAContextID, VABufferID *, int);
    VAStatus (*va_end_picture)(VADisplay, VAContextID);
    VAStatus (*va_sync_surface)(VADisplay, VASurfaceID);

    // CUDA + NVENC handles (when backend == SF_BACKEND_NVENC)
    void *lib_cuda;
    void *lib_nvenc;
    CUcontext cu_ctx;
    CUresult (*cu_ctx_destroy)(CUcontext);
    struct sf_nvenc_fns nv_fns;
    void *nv_session;
    void *nv_in_buf;
    void *nv_out_buf;
    uint32_t nv_api_ver;
    uint8_t nv_init_buf[1400];
    uint8_t nv_cfg_buf[1400];
};

static inline void put_u8(uint8_t *dst, size_t off, uint8_t v) { dst[off] = v; }
static inline void put_i8(uint8_t *dst, size_t off, int8_t v) { memcpy(dst + off, &v, 1); }
static inline void put_u16(uint8_t *dst, size_t off, uint16_t v) { memcpy(dst + off, &v, 2); }
static inline void put_u32(uint8_t *dst, size_t off, uint32_t v) { memcpy(dst + off, &v, 4); }

static uint32_t nvenc_struct_ver(uint32_t api_ver, uint32_t struct_ver) {
    uint32_t major = (api_ver >> 4) & 0xffu;
    uint32_t minor = api_ver & 0x0fu;
    return 0x70000000u | (struct_ver << 16) | (minor << 8) | major;
}

static void init_va_pic_h264(uint8_t *dst, uint32_t pic_id, uint32_t frame_idx, uint32_t flags,
                             uint32_t poc) {
    memset(dst, 0, 36);
    put_u32(dst, 0, pic_id);
    put_u32(dst, 4, frame_idx);
    put_u32(dst, 8, flags);
    put_u32(dst, 12, poc);
    put_u32(dst, 16, poc);
}

static void init_va_pic_hevc(uint8_t *dst, uint32_t pic_id, uint32_t poc, uint32_t flags) {
    memset(dst, 0, 28);
    put_u32(dst, 0, pic_id);
    put_u32(dst, 4, poc);
    put_u32(dst, 8, flags);
}

static int try_open_vaapi(struct sf_hw_enc *enc, uint32_t width, uint32_t height,
                          uint32_t bitrate_bps, uint32_t codec, uint32_t is_10bit) {
    void *lib_va = dlopen("libva.so.2", RTLD_NOW | RTLD_LOCAL);
    void *lib_drm = dlopen("libva-drm.so.2", RTLD_NOW | RTLD_LOCAL);
    if (!lib_va || !lib_drm) {
        if (lib_va) dlclose(lib_va);
        if (lib_drm) dlclose(lib_drm);
        return 0;
    }

    typedef VADisplay (*fn_get_dpy)(int);
    typedef VAStatus (*fn_init)(VADisplay, int *, int *);
    typedef VAStatus (*fn_term)(VADisplay);
    typedef VAStatus (*fn_query_ep)(VADisplay, int, int *, int *);
    typedef VAStatus (*fn_create_cfg)(VADisplay, int, int, sf_va_config_attrib *, int, VAConfigID *);
    typedef VAStatus (*fn_destroy_cfg)(VADisplay, VAConfigID);
    typedef VAStatus (*fn_create_surf)(VADisplay, unsigned int, unsigned int, unsigned int, VASurfaceID *, unsigned int, void *, unsigned int);
    typedef VAStatus (*fn_destroy_surf)(VADisplay, VASurfaceID *, int);
    typedef VAStatus (*fn_create_ctx)(VADisplay, VAConfigID, int, int, int, VASurfaceID *, int, VAContextID *);
    typedef VAStatus (*fn_destroy_ctx)(VADisplay, VAContextID);
    typedef VAStatus (*fn_create_buf)(VADisplay, VAContextID, int, unsigned int, unsigned int, void *, VABufferID *);
    typedef VAStatus (*fn_destroy_buf)(VADisplay, VABufferID);

    fn_get_dpy p_get_dpy = (fn_get_dpy)dlsym(lib_drm, "vaGetDisplayDRM");
    fn_init p_init = (fn_init)dlsym(lib_va, "vaInitialize");
    fn_term p_term = (fn_term)dlsym(lib_va, "vaTerminate");
    fn_query_ep p_query_ep = (fn_query_ep)dlsym(lib_va, "vaQueryConfigEntrypoints");
    fn_create_cfg p_create_cfg = (fn_create_cfg)dlsym(lib_va, "vaCreateConfig");
    fn_destroy_cfg p_destroy_cfg = (fn_destroy_cfg)dlsym(lib_va, "vaDestroyConfig");
    fn_create_surf p_create_surf = (fn_create_surf)dlsym(lib_va, "vaCreateSurfaces");
    fn_destroy_surf p_destroy_surf = (fn_destroy_surf)dlsym(lib_va, "vaDestroySurfaces");
    fn_create_ctx p_create_ctx = (fn_create_ctx)dlsym(lib_va, "vaCreateContext");
    fn_destroy_ctx p_destroy_ctx = (fn_destroy_ctx)dlsym(lib_va, "vaDestroyContext");
    fn_create_buf p_create_buf = (fn_create_buf)dlsym(lib_va, "vaCreateBuffer");
    fn_destroy_buf p_destroy_buf = (fn_destroy_buf)dlsym(lib_va, "vaDestroyBuffer");

    if (!p_get_dpy || !p_init || !p_term || !p_query_ep || !p_create_cfg || !p_destroy_cfg ||
        !p_create_surf || !p_destroy_surf || !p_create_ctx || !p_destroy_ctx ||
        !p_create_buf || !p_destroy_buf) {
        dlclose(lib_drm);
        dlclose(lib_va);
        return 0;
    }

    int profile = (codec == SF_CODEC_HEVC)
                      ? (is_10bit ? SF_VA_PROFILE_HEVC_MAIN10 : SF_VA_PROFILE_HEVC_MAIN)
                      : SF_VA_PROFILE_H264_HIGH;
    unsigned int rt_fmt = is_10bit ? SF_VA_RT_FORMAT_YUV420_10 : SF_VA_RT_FORMAT_YUV420;
    uint32_t coded_bytes = width * height * 2u;
    if (coded_bytes < 1024u * 1024u)
        coded_bytes = 1024u * 1024u;

    for (int node = 128; node <= 135; ++node) {
        char path[32];
        snprintf(path, sizeof(path), "/dev/dri/renderD%d", node);
        int fd = open(path, O_RDWR | O_CLOEXEC | O_NOFOLLOW);
        if (fd < 0)
            continue;
        struct stat st;
        if (fstat(fd, &st) != 0 || !S_ISCHR(st.st_mode)) {
            close(fd);
            continue;
        }
        VADisplay dpy = p_get_dpy(fd);
        int major = 0, minor = 0;
        if (!dpy || p_init(dpy, &major, &minor) != SF_VA_STATUS_SUCCESS) {
            close(fd);
            continue;
        }
        int node_profile = profile;
        int eps[16] = {0};
        int num_eps = 0;
        int chosen_ep = 0;
        if (p_query_ep(dpy, node_profile, eps, &num_eps) == SF_VA_STATUS_SUCCESS) {
            for (int i = 0; i < num_eps; ++i) {
                if (eps[i] == SF_VA_ENTRYPOINT_ENC_SLICE || eps[i] == SF_VA_ENTRYPOINT_ENC_SLICE_LP) {
                    chosen_ep = eps[i];
                    break;
                }
            }
        }
        if (!chosen_ep && codec == SF_CODEC_H264 && !is_10bit) {
            node_profile = SF_VA_PROFILE_H264_MAIN;
            num_eps = 0;
            if (p_query_ep(dpy, node_profile, eps, &num_eps) == SF_VA_STATUS_SUCCESS) {
                for (int i = 0; i < num_eps; ++i) {
                    if (eps[i] == SF_VA_ENTRYPOINT_ENC_SLICE || eps[i] == SF_VA_ENTRYPOINT_ENC_SLICE_LP) {
                        chosen_ep = eps[i];
                        break;
                    }
                }
            }
        }
        if (!chosen_ep) {
            p_term(dpy);
            close(fd);
            continue;
        }

        sf_va_config_attrib attrib = { .type = SF_VA_ATTRIB_RATE_CONTROL, .value = SF_VA_RC_CBR };
        VAConfigID cfg = 0;
        if (p_create_cfg(dpy, node_profile, chosen_ep, &attrib, 1, &cfg) != SF_VA_STATUS_SUCCESS) {
            p_term(dpy);
            close(fd);
            continue;
        }
        VASurfaceID surfs[3] = {0, 0, 0};
        if (p_create_surf(dpy, rt_fmt, width, height, surfs, 3, NULL, 0) != SF_VA_STATUS_SUCCESS) {
            p_destroy_cfg(dpy, cfg);
            p_term(dpy);
            close(fd);
            continue;
        }
        VAContextID ctx = 0;
        if (p_create_ctx(dpy, cfg, (int)width, (int)height, 1, surfs, 3, &ctx) != SF_VA_STATUS_SUCCESS) {
            p_destroy_surf(dpy, surfs, 3);
            p_destroy_cfg(dpy, cfg);
            p_term(dpy);
            close(fd);
            continue;
        }
        VABufferID coded = 0;
        if (p_create_buf(dpy, ctx, SF_VA_CODED_BUF_TYPE, coded_bytes, 1, NULL, &coded) !=
            SF_VA_STATUS_SUCCESS) {
            p_destroy_ctx(dpy, ctx);
            p_destroy_surf(dpy, surfs, 3);
            p_destroy_cfg(dpy, cfg);
            p_term(dpy);
            close(fd);
            continue;
        }

        enc->va_derive_image = dlsym(lib_va, "vaDeriveImage");
        enc->va_destroy_image = dlsym(lib_va, "vaDestroyImage");
        enc->va_map_buffer = dlsym(lib_va, "vaMapBuffer");
        enc->va_unmap_buffer = dlsym(lib_va, "vaUnmapBuffer");
        enc->va_begin_picture = dlsym(lib_va, "vaBeginPicture");
        enc->va_render_picture = dlsym(lib_va, "vaRenderPicture");
        enc->va_end_picture = dlsym(lib_va, "vaEndPicture");
        enc->va_sync_surface = dlsym(lib_va, "vaSyncSurface");
        if (!enc->va_derive_image || !enc->va_destroy_image || !enc->va_map_buffer ||
            !enc->va_unmap_buffer || !enc->va_begin_picture || !enc->va_render_picture ||
            !enc->va_end_picture || !enc->va_sync_surface) {
            p_destroy_buf(dpy, coded);
            p_destroy_ctx(dpy, ctx);
            p_destroy_surf(dpy, surfs, 3);
            p_destroy_cfg(dpy, cfg);
            p_term(dpy);
            close(fd);
            continue;
        }

        enc->backend = SF_BACKEND_VAAPI;
        enc->bitrate_bps = bitrate_bps;
        enc->seq_dirty = 1;
        enc->lib_va = lib_va;
        enc->lib_va_drm = lib_drm;
        enc->drm_fd = fd;
        enc->va_dpy = dpy;
        enc->va_cfg = cfg;
        enc->va_ctx = ctx;
        enc->va_in_surf = surfs[0];
        enc->va_recon[0] = surfs[1];
        enc->va_recon[1] = surfs[2];
        enc->va_coded = coded;
        enc->va_terminate = p_term;
        enc->va_destroy_config = p_destroy_cfg;
        enc->va_destroy_context = p_destroy_ctx;
        enc->va_destroy_surfaces = p_destroy_surf;
        enc->va_create_buffer = p_create_buf;
        enc->va_destroy_buffer = p_destroy_buf;
        return 1;
    }

    dlclose(lib_drm);
    dlclose(lib_va);
    return 0;
}

static int try_open_nvenc(struct sf_hw_enc *enc, uint32_t width, uint32_t height,
                          uint32_t fps_num, uint32_t fps_den, uint32_t bitrate_bps,
                          uint32_t codec, uint32_t is_10bit) {
    static const sf_guid NV_CODEC_H264 = {0x6bc82762u, 0x4e63u, 0x4ca4u, {0xaa, 0x85, 0x1e, 0x50, 0xf3, 0x21, 0xf6, 0xbf}};
    static const sf_guid NV_CODEC_HEVC = {0x790cdc88u, 0x4522u, 0x4d7bu, {0x94, 0x25, 0xbd, 0xa9, 0x97, 0x5f, 0x76, 0x03}};
    static const sf_guid NV_PRESET_P4  = {0x90a7b826u, 0xdf06u, 0x4862u, {0xb9, 0xd2, 0xcd, 0x6d, 0x73, 0xa0, 0x86, 0x81}};

    void *lib_cuda = dlopen("libcuda.so.1", RTLD_NOW | RTLD_LOCAL);
    void *lib_nvenc = dlopen("libnvidia-encode.so.1", RTLD_NOW | RTLD_LOCAL);
    if (!lib_cuda || !lib_nvenc) {
        if (lib_cuda) dlclose(lib_cuda);
        if (lib_nvenc) dlclose(lib_nvenc);
        return 0;
    }

    typedef CUresult (*fn_cu_init)(unsigned int);
    typedef CUresult (*fn_cu_count)(int *);
    typedef CUresult (*fn_cu_get)(CUdevice *, int);
    typedef CUresult (*fn_cu_ctx_create)(CUcontext *, unsigned int, CUdevice);
    typedef CUresult (*fn_cu_ctx_destroy)(CUcontext);
    typedef int (*fn_nv_max_ver)(uint32_t *);
    typedef int (*fn_nv_create_inst)(struct sf_nvenc_fns *);

    fn_cu_init p_init = (fn_cu_init)dlsym(lib_cuda, "cuInit");
    fn_cu_count p_count = (fn_cu_count)dlsym(lib_cuda, "cuDeviceGetCount");
    fn_cu_get p_get = (fn_cu_get)dlsym(lib_cuda, "cuDeviceGet");
    fn_cu_ctx_create p_ctx_create = (fn_cu_ctx_create)dlsym(lib_cuda, "cuCtxCreate_v2");
    fn_cu_ctx_destroy p_ctx_destroy = (fn_cu_ctx_destroy)dlsym(lib_cuda, "cuCtxDestroy_v2");
    fn_nv_max_ver p_max_ver = (fn_nv_max_ver)dlsym(lib_nvenc, "NvEncodeAPIGetMaxSupportedVersion");
    fn_nv_create_inst p_create_inst = (fn_nv_create_inst)dlsym(lib_nvenc, "NvEncodeAPICreateInstance");

    if (!p_init || !p_count || !p_get || !p_ctx_create || !p_ctx_destroy || !p_max_ver ||
        !p_create_inst || p_init(0) != 0) {
        dlclose(lib_nvenc);
        dlclose(lib_cuda);
        return 0;
    }
    int dev_count = 0;
    CUdevice dev = 0;
    CUcontext cu_ctx = NULL;
    uint32_t max_ver = 0;
    if (p_count(&dev_count) != 0 || dev_count <= 0 || p_get(&dev, 0) != 0 ||
        p_ctx_create(&cu_ctx, 0, dev) != 0 || !cu_ctx || p_max_ver(&max_ver) != 0) {
        if (cu_ctx) p_ctx_destroy(cu_ctx);
        dlclose(lib_nvenc);
        dlclose(lib_cuda);
        return 0;
    }

    uint32_t api_ver = (max_ver > ((12u << 4) | 2u)) ? ((12u << 4) | 2u) : max_ver;
    memset(&enc->nv_fns, 0, sizeof(enc->nv_fns));
    enc->nv_fns.version = nvenc_struct_ver(api_ver, 2);
    if (p_create_inst(&enc->nv_fns) != 0 || !enc->nv_fns.open_encode_session_ex ||
        !enc->nv_fns.initialize_encoder || !enc->nv_fns.create_input_buffer ||
        !enc->nv_fns.create_bitstream_buffer || !enc->nv_fns.encode_picture ||
        !enc->nv_fns.lock_bitstream || !enc->nv_fns.unlock_bitstream ||
        !enc->nv_fns.lock_input_buffer || !enc->nv_fns.unlock_input_buffer ||
        !enc->nv_fns.destroy_encoder) {
        p_ctx_destroy(cu_ctx);
        dlclose(lib_nvenc);
        dlclose(lib_cuda);
        return 0;
    }

    struct {
        uint32_t version;
        uint32_t device_type;
        void *device;
        void *reserved;
        uint32_t api_version;
        uint32_t reserved1[253];
        void *reserved2[64];
    } sess_params;
    memset(&sess_params, 0, sizeof(sess_params));
    sess_params.version = nvenc_struct_ver(api_ver, 1);
    sess_params.device_type = 1; // NV_ENC_DEVICE_TYPE_CUDA
    sess_params.device = cu_ctx;
    sess_params.api_version = api_ver;

    void *nv_sess = NULL;
    if (enc->nv_fns.open_encode_session_ex(&sess_params, &nv_sess) != 0 || !nv_sess) {
        p_ctx_destroy(cu_ctx);
        dlclose(lib_nvenc);
        dlclose(lib_cuda);
        return 0;
    }

    sf_guid encode_guid = (codec == SF_CODEC_HEVC) ? NV_CODEC_HEVC : NV_CODEC_H264;
    struct {
        uint32_t version;
        sf_guid profile_guid;
        uint32_t gop_length;
        uint32_t frame_interval_p;
        uint32_t mono_chrome_encoding;
        uint32_t frame_field_mode;
        uint32_t mv_precision;
        struct {
            uint32_t rate_control_mode;
            uint8_t qp[12];
            uint32_t average_bit_rate;
            uint32_t max_bit_rate;
            uint32_t vbv_buffer_size;
            uint32_t vbv_initial_delay;
            uint32_t rest[64];
        } rc_params;
        uint8_t rest_cfg[1000];
    } preset_cfg;
    memset(&preset_cfg, 0, sizeof(preset_cfg));
    preset_cfg.version = nvenc_struct_ver(api_ver, 5);
    int cfg_ok = 0;
    if (enc->nv_fns.get_preset_config_ex) {
        cfg_ok = (enc->nv_fns.get_preset_config_ex(nv_sess, encode_guid, NV_PRESET_P4, 2, &preset_cfg) == 0);
    }
    if (!cfg_ok && enc->nv_fns.get_preset_config) {
        cfg_ok = (enc->nv_fns.get_preset_config(nv_sess, encode_guid, NV_PRESET_P4, &preset_cfg) == 0);
    }
    if (!cfg_ok) {
        enc->nv_fns.destroy_encoder(nv_sess);
        p_ctx_destroy(cu_ctx);
        dlclose(lib_nvenc);
        dlclose(lib_cuda);
        return 0;
    }

    // Extract inner NV_ENC_CONFIG at offset 8 inside NV_ENC_PRESET_CONFIG and patch GOP/CBR.
    memset(enc->nv_cfg_buf, 0, sizeof(enc->nv_cfg_buf));
    memcpy(enc->nv_cfg_buf, ((uint8_t *)&preset_cfg) + 8, 1200);
    uint32_t cfg_ver = nvenc_struct_ver(api_ver, 8);
    put_u32(enc->nv_cfg_buf, 0, cfg_ver);
    uint32_t gop = (fps_num + fps_den - 1) / (fps_den ? fps_den : 1);
    put_u32(enc->nv_cfg_buf, 20, gop);          // gopLength
    put_u32(enc->nv_cfg_buf, 24, 1);            // frameIntervalP (no B-frames)
    put_u32(enc->nv_cfg_buf, 40, 2);            // rcParams.rateControlMode = CBR
    put_u32(enc->nv_cfg_buf, 56, bitrate_bps);  // rcParams.averageBitRate
    put_u32(enc->nv_cfg_buf, 60, bitrate_bps);  // rcParams.maxBitRate

    memset(enc->nv_init_buf, 0, sizeof(enc->nv_init_buf));
    put_u32(enc->nv_init_buf, 0, nvenc_struct_ver(api_ver, 7));
    memcpy(enc->nv_init_buf + 4, &encode_guid, sizeof(sf_guid));
    memcpy(enc->nv_init_buf + 20, &NV_PRESET_P4, sizeof(sf_guid));
    put_u32(enc->nv_init_buf, 36, width);
    put_u32(enc->nv_init_buf, 40, height);
    put_u32(enc->nv_init_buf, 44, width);
    put_u32(enc->nv_init_buf, 48, height);
    put_u32(enc->nv_init_buf, 52, fps_num);
    put_u32(enc->nv_init_buf, 56, fps_den);
    put_u32(enc->nv_init_buf, 60, 0);          // enableEncodeAsync = 0 (sync)
    put_u32(enc->nv_init_buf, 64, 1);          // enablePTD = 1
    void *cfg_ptr = enc->nv_cfg_buf;
    memcpy(enc->nv_init_buf + 88, &cfg_ptr, sizeof(cfg_ptr));
    put_u32(enc->nv_init_buf, 108, 2);         // tuningInfo = LOW_LATENCY

    if (enc->nv_fns.initialize_encoder(nv_sess, enc->nv_init_buf) != 0) {
        enc->nv_fns.destroy_encoder(nv_sess);
        p_ctx_destroy(cu_ctx);
        dlclose(lib_nvenc);
        dlclose(lib_cuda);
        return 0;
    }

    struct {
        uint32_t version;
        uint32_t width;
        uint32_t height;
        uint32_t memory_heap;
        uint32_t buffer_fmt;
        uint32_t reserved;
        void *input_buffer;
        void *reserved1;
        uint32_t reserved2[254];
        void *reserved3[64];
    } in_params;
    memset(&in_params, 0, sizeof(in_params));
    in_params.version = nvenc_struct_ver(api_ver, 1);
    in_params.width = width;
    in_params.height = height;
    in_params.memory_heap = 2; // SYSMEM_CACHED
    in_params.buffer_fmt = is_10bit ? 0x20 : 0x01; // NV_ENC_BUFFER_FORMAT_YUV420_10BIT / NV12
    if (enc->nv_fns.create_input_buffer(nv_sess, &in_params) != 0 || !in_params.input_buffer) {
        enc->nv_fns.destroy_encoder(nv_sess);
        p_ctx_destroy(cu_ctx);
        dlclose(lib_nvenc);
        dlclose(lib_cuda);
        return 0;
    }

    struct {
        uint32_t version;
        uint32_t size;
        uint32_t memory_heap;
        uint32_t reserved;
        void *bitstream_buffer;
        void *bitstream_buffer_ptr;
        uint32_t reserved1[253];
        void *reserved2[64];
    } out_params;
    memset(&out_params, 0, sizeof(out_params));
    out_params.version = nvenc_struct_ver(api_ver, 1);
    out_params.size = 4u * 1024u * 1024u;
    out_params.memory_heap = 2;
    if (enc->nv_fns.create_bitstream_buffer(nv_sess, &out_params) != 0 ||
        !out_params.bitstream_buffer) {
        enc->nv_fns.destroy_input_buffer(nv_sess, in_params.input_buffer);
        enc->nv_fns.destroy_encoder(nv_sess);
        p_ctx_destroy(cu_ctx);
        dlclose(lib_nvenc);
        dlclose(lib_cuda);
        return 0;
    }

    enc->backend = SF_BACKEND_NVENC;
    enc->bitrate_bps = bitrate_bps;
    enc->lib_cuda = lib_cuda;
    enc->lib_nvenc = lib_nvenc;
    enc->cu_ctx = cu_ctx;
    enc->cu_ctx_destroy = p_ctx_destroy;
    enc->nv_session = nv_sess;
    enc->nv_in_buf = in_params.input_buffer;
    enc->nv_out_buf = out_params.bitstream_buffer;
    enc->nv_api_ver = api_ver;
    return 1;
}

static int encode_nvenc(struct sf_hw_enc *enc, const uint8_t *plane_data, uint64_t pts_ms,
                        uint32_t force_keyframe, uint32_t new_bitrate_bps, uint8_t *out_buf,
                        size_t out_cap) {
    if (new_bitrate_bps > 0 && new_bitrate_bps != enc->bitrate_bps &&
        enc->nv_fns.reconfigure_encoder) {
        enc->bitrate_bps = new_bitrate_bps;
        put_u32(enc->nv_cfg_buf, 56, new_bitrate_bps);
        put_u32(enc->nv_cfg_buf, 60, new_bitrate_bps);
        struct {
            uint32_t version;
            uint32_t reserved0;
            uint8_t init_copy[1400];
            uint32_t flags;
        } recfg;
        memset(&recfg, 0, sizeof(recfg));
        recfg.version = nvenc_struct_ver(enc->nv_api_ver, 1);
        memcpy(recfg.init_copy, enc->nv_init_buf, sizeof(enc->nv_init_buf));
        recfg.flags = 1; // forceIDROnReconfigure
        enc->nv_fns.reconfigure_encoder(enc->nv_session, &recfg);
    }

    struct {
        uint32_t version;
        uint32_t lock_discard;
        uint32_t reserved;
        void *input_buffer;
        void *buffer_data_ptr;
        uint32_t pitch;
        uint32_t reserved1[251];
        void *reserved2[64];
    } lock_in;
    memset(&lock_in, 0, sizeof(lock_in));
    lock_in.version = nvenc_struct_ver(enc->nv_api_ver, 1);
    lock_in.input_buffer = enc->nv_in_buf;
    if (enc->nv_fns.lock_input_buffer(enc->nv_session, &lock_in) != 0 || !lock_in.buffer_data_ptr) {
        return -1;
    }

    size_t row_bytes = (size_t)enc->width * (enc->is_10bit ? 2u : 1u);
    size_t y_bytes = row_bytes * (size_t)enc->height;
    const uint8_t *src_y = plane_data;
    const uint8_t *src_uv = plane_data + y_bytes;
    uint8_t *dst_y = (uint8_t *)lock_in.buffer_data_ptr;
    for (uint32_t r = 0; r < enc->height; ++r) {
        memcpy(dst_y + (size_t)r * lock_in.pitch, src_y + (size_t)r * row_bytes, row_bytes);
    }
    uint8_t *dst_uv = dst_y + (size_t)enc->height * lock_in.pitch;
    for (uint32_t r = 0; r < enc->height / 2u; ++r) {
        memcpy(dst_uv + (size_t)r * lock_in.pitch, src_uv + (size_t)r * row_bytes, row_bytes);
    }
    if (enc->nv_fns.unlock_input_buffer(enc->nv_session, enc->nv_in_buf) != 0) {
        return -1;
    }

    struct {
        uint32_t version;
        uint32_t encode_pic_flags;
        uint32_t frame_idx;
        uint32_t reserved;
        void *input_buffer;
        void *output_bitstream;
        void *completion_event;
        uint32_t input_width;
        uint32_t input_height;
        uint32_t input_pitch;
        uint32_t input_time_stamp_lo;
        uint32_t input_time_stamp_hi;
        uint64_t input_duration;
        uint32_t buffer_fmt;
        uint32_t picture_struct;
        uint32_t picture_type;
        uint32_t reserved1[256];
        void *reserved2[64];
    } pic_params;
    memset(&pic_params, 0, sizeof(pic_params));
    pic_params.version = nvenc_struct_ver(enc->nv_api_ver, 1);
    pic_params.encode_pic_flags = force_keyframe ? (0x01u | 0x02u) : 0u; // FORCEIDR | OUTPUT_SPSPPS
    pic_params.frame_idx = (uint32_t)enc->frame_idx;
    pic_params.input_buffer = enc->nv_in_buf;
    pic_params.output_bitstream = enc->nv_out_buf;
    pic_params.input_width = enc->width;
    pic_params.input_height = enc->height;
    pic_params.input_pitch = lock_in.pitch;
    pic_params.input_time_stamp_lo = (uint32_t)(pts_ms & 0xffffffffu);
    pic_params.input_time_stamp_hi = (uint32_t)(pts_ms >> 32);
    pic_params.buffer_fmt = enc->is_10bit ? 0x20 : 0x01;
    pic_params.picture_struct = 1; // FRAME
    if (enc->nv_fns.encode_picture(enc->nv_session, &pic_params) != 0) {
        return -1;
    }

    struct {
        uint32_t version;
        uint32_t do_not_wait : 1;
        uint32_t reserved_bitfields : 31;
        void *output_bitstream;
        void *bitstream_buffer_ptr;
        uint32_t bitstream_size_in_bytes;
        uint32_t output_time_stamp;
        uint64_t output_duration;
        uint32_t frame_idx;
        uint32_t picture_type;
        uint32_t picture_qp;
        uint32_t reserved[256];
    } lock_out;
    memset(&lock_out, 0, sizeof(lock_out));
    lock_out.version = nvenc_struct_ver(enc->nv_api_ver, 2);
    lock_out.output_bitstream = enc->nv_out_buf;
    if (enc->nv_fns.lock_bitstream(enc->nv_session, &lock_out) != 0) {
        return -1;
    }
    int32_t copied = -1;
    if (lock_out.bitstream_buffer_ptr && lock_out.bitstream_size_in_bytes <= out_cap) {
        memcpy(out_buf, lock_out.bitstream_buffer_ptr, lock_out.bitstream_size_in_bytes);
        copied = (int32_t)lock_out.bitstream_size_in_bytes;
    }
    enc->nv_fns.unlock_bitstream(enc->nv_session, enc->nv_out_buf);
    enc->frame_idx += 1;
    return copied;
}

static int encode_vaapi(struct sf_hw_enc *enc, const uint8_t *plane_data, uint32_t force_keyframe,
                        uint32_t new_bitrate_bps, uint8_t *out_buf, size_t out_cap) {
    if (new_bitrate_bps > 0 && new_bitrate_bps != enc->bitrate_bps) {
        enc->bitrate_bps = new_bitrate_bps;
        enc->seq_dirty = 1;
    }

    sf_va_image img = {0};
    if (enc->va_derive_image(enc->va_dpy, enc->va_in_surf, &img) != SF_VA_STATUS_SUCCESS) {
        return -1;
    }
    void *mapped = NULL;
    if (enc->va_map_buffer(enc->va_dpy, img.buf, &mapped) != SF_VA_STATUS_SUCCESS || !mapped) {
        enc->va_destroy_image(enc->va_dpy, img.image_id);
        return -1;
    }
    size_t row_bytes = (size_t)enc->width * (enc->is_10bit ? 2u : 1u);
    size_t y_bytes = row_bytes * (size_t)enc->height;
    const uint8_t *src_y = plane_data;
    const uint8_t *src_uv = plane_data + y_bytes;
    uint8_t *dst_y = (uint8_t *)mapped + img.offsets[0];
    for (uint32_t r = 0; r < enc->height; ++r) {
        memcpy(dst_y + (size_t)r * img.pitches[0], src_y + (size_t)r * row_bytes, row_bytes);
    }
    if (img.num_planes >= 2) {
        uint8_t *dst_uv = (uint8_t *)mapped + img.offsets[1];
        for (uint32_t r = 0; r < enc->height / 2u; ++r) {
            memcpy(dst_uv + (size_t)r * img.pitches[1], src_uv + (size_t)r * row_bytes, row_bytes);
        }
    }
    enc->va_unmap_buffer(enc->va_dpy, img.buf);
    enc->va_destroy_image(enc->va_dpy, img.image_id);

    uint32_t fps = (enc->fps_num + enc->fps_den - 1u) / (enc->fps_den ? enc->fps_den : 1u);
    if (!fps) fps = 30;
    int is_key = force_keyframe || (enc->frame_idx % fps == 0);
    VASurfaceID curr_recon = enc->va_recon[enc->frame_idx & 1u];
    VASurfaceID prev_recon = enc->va_recon[(enc->frame_idx ^ 1u) & 1u];

    VABufferID bufs[6];
    int nbufs = 0;

    if (enc->codec == SF_CODEC_H264) {
        if (is_key || enc->seq_dirty) {
            uint8_t seq[1132];
            memset(seq, 0, sizeof(seq));
            put_u8(seq, 1, 51); // level_idc = 5.1
            put_u32(seq, 4, fps);
            put_u32(seq, 8, fps);
            put_u32(seq, 12, 1);
            put_u32(seq, 16, enc->bitrate_bps);
            put_u32(seq, 20, 1);
            put_u16(seq, 24, (uint16_t)((enc->width + 15u) / 16u));
            put_u16(seq, 26, (uint16_t)((enc->height + 15u) / 16u));
            put_u32(seq, 28, 0x25u); // 4:2:0, frame_mbs_only, direct_8x8
            if ((enc->width & 15u) || (enc->height & 15u)) {
                put_u8(seq, 1068, 1);
                put_u32(seq, 1076, ((16u - (enc->width & 15u)) & 15u) / 2u);
                put_u32(seq, 1084, ((16u - (enc->height & 15u)) & 15u) / 2u);
            }
            put_u8(seq, 1088, 1);
            put_u32(seq, 1092, 0x2u); // timing_info_present_flag
            put_u32(seq, 1108, enc->fps_den ? enc->fps_den : 1u);
            put_u32(seq, 1112, enc->fps_num * 2u);
            if (enc->va_create_buffer(enc->va_dpy, enc->va_ctx, SF_VA_ENC_SEQ_BUF_TYPE,
                                      sizeof(seq), 1, seq, &bufs[nbufs]) == SF_VA_STATUS_SUCCESS) {
                nbufs++;
            }
        }

        uint8_t pic[648];
        memset(pic, 0, sizeof(pic));
        uint32_t frame_num = (uint32_t)(enc->frame_idx % fps);
        uint32_t poc = (frame_num * 2u) & 0xffffu;
        init_va_pic_h264(pic, curr_recon, frame_num, 0x08u, poc);
        for (int i = 0; i < 16; ++i) {
            init_va_pic_h264(pic + 36 + i * 36, SF_VA_INVALID_ID, 0, 1u, 0);
        }
        if (!is_key && enc->frame_idx > 0) {
            uint32_t prev_fn = (uint32_t)((enc->frame_idx - 1u) % fps);
            init_va_pic_h264(pic + 36, prev_recon, prev_fn, 0x08u, (prev_fn * 2u) & 0xffffu);
        }
        put_u32(pic, 612, enc->va_coded);
        put_u16(pic, 620, (uint16_t)frame_num);
        put_u8(pic, 622, 26); // pic_init_qp
        uint32_t pfields = (is_key ? 1u : 0u) | (1u << 1) | (1u << 2) | (1u << 5);
        put_u32(pic, 628, pfields);
        if (enc->va_create_buffer(enc->va_dpy, enc->va_ctx, SF_VA_ENC_PIC_BUF_TYPE,
                                  sizeof(pic), 1, pic, &bufs[nbufs]) == SF_VA_STATUS_SUCCESS) {
            nbufs++;
        }

        uint8_t slc[3140];
        memset(slc, 0, sizeof(slc));
        uint32_t mbs = ((enc->width + 15u) / 16u) * ((enc->height + 15u) / 16u);
        put_u32(slc, 4, mbs);
        put_u32(slc, 8, SF_VA_INVALID_ID);
        put_u8(slc, 12, is_key ? 2u : 0u); // 2=I, 0=P
        if (is_key) enc->idr_counter += 1;
        put_u16(slc, 14, enc->idr_counter);
        put_u16(slc, 16, (uint16_t)poc);
        for (int i = 0; i < 64; ++i) {
            init_va_pic_h264(slc + 36 + i * 36, SF_VA_INVALID_ID, 0, 1u, 0);
        }
        if (!is_key && enc->frame_idx > 0) {
            uint32_t prev_fn = (uint32_t)((enc->frame_idx - 1u) % fps);
            init_va_pic_h264(slc + 36, prev_recon, prev_fn, 0x08u, (prev_fn * 2u) & 0xffffu);
        }
        put_i8(slc, 3119, 0);
        if (enc->va_create_buffer(enc->va_dpy, enc->va_ctx, SF_VA_ENC_SLICE_BUF_TYPE,
                                  sizeof(slc), 1, slc, &bufs[nbufs]) == SF_VA_STATUS_SUCCESS) {
            nbufs++;
        }
    } else {
        if (is_key || enc->seq_dirty) {
            uint8_t seq[116];
            memset(seq, 0, sizeof(seq));
            put_u8(seq, 1, 153); // level 5.1
            put_u32(seq, 4, fps);
            put_u32(seq, 8, fps);
            put_u32(seq, 12, 1);
            put_u32(seq, 16, enc->bitrate_bps);
            put_u16(seq, 20, (uint16_t)enc->width);
            put_u16(seq, 22, (uint16_t)enc->height);
            uint32_t sfields = 1u | (enc->is_10bit ? ((2u << 3) | (2u << 6)) : 0u);
            put_u32(seq, 24, sfields);
            if (enc->va_create_buffer(enc->va_dpy, enc->va_ctx, SF_VA_ENC_SEQ_BUF_TYPE,
                                      sizeof(seq), 1, seq, &bufs[nbufs]) == SF_VA_STATUS_SUCCESS) {
                nbufs++;
            }
        }

        uint8_t pic[576];
        memset(pic, 0, sizeof(pic));
        uint32_t poc = (uint32_t)(enc->frame_idx % fps);
        init_va_pic_hevc(pic, curr_recon, poc, 0);
        for (int i = 0; i < 15; ++i) {
            init_va_pic_hevc(pic + 28 + i * 28, SF_VA_INVALID_ID, 0, 1u);
        }
        if (!is_key && enc->frame_idx > 0) {
            init_va_pic_hevc(pic + 28, prev_recon, (uint32_t)((enc->frame_idx - 1u) % fps), 0x80u);
        }
        put_u32(pic, 448, enc->va_coded);
        put_u8(pic, 454, 26); // pic_init_qp
        put_u8(pic, 505, is_key ? 19u : 1u); // IDR_W_RADL : TRAIL_R
        uint32_t pfields = (is_key ? 1u : 0u) | (1u << 2); // idr_pic_flag | coding_type/ref
        put_u32(pic, 508, pfields);
        if (enc->va_create_buffer(enc->va_dpy, enc->va_ctx, SF_VA_ENC_PIC_BUF_TYPE,
                                  sizeof(pic), 1, pic, &bufs[nbufs]) == SF_VA_STATUS_SUCCESS) {
            nbufs++;
        }

        uint8_t slc[1076];
        memset(slc, 0, sizeof(slc));
        uint32_t ctus = ((enc->width + 31u) / 32u) * ((enc->height + 31u) / 32u);
        put_u32(slc, 4, ctus);
        for (int i = 0; i < 30; ++i) {
            init_va_pic_hevc(slc + 12 + i * 28, SF_VA_INVALID_ID, 0, 1u);
        }
        if (!is_key && enc->frame_idx > 0) {
            init_va_pic_hevc(slc + 12, prev_recon, (uint32_t)((enc->frame_idx - 1u) % fps), 0x80u);
        }
        put_u8(slc, 8, is_key ? 2u : 1u); // 2=I, 1=P
        put_i8(slc, 1035, 0);
        put_u32(slc, 1040, 1u); // last_slice_of_pic_flag
        if (enc->va_create_buffer(enc->va_dpy, enc->va_ctx, SF_VA_ENC_SLICE_BUF_TYPE,
                                  sizeof(slc), 1, slc, &bufs[nbufs]) == SF_VA_STATUS_SUCCESS) {
            nbufs++;
        }
    }

    if (enc->seq_dirty) {
        uint8_t rc_misc[64];
        memset(rc_misc, 0, sizeof(rc_misc));
        put_u32(rc_misc, 0, SF_VA_MISC_RATECONTROL);
        put_u32(rc_misc, 4, enc->bitrate_bps);
        put_u32(rc_misc, 8, 100u);
        if (enc->va_create_buffer(enc->va_dpy, enc->va_ctx, SF_VA_ENC_MISC_BUF_TYPE,
                                  sizeof(rc_misc), 1, rc_misc, &bufs[nbufs]) == SF_VA_STATUS_SUCCESS) {
            nbufs++;
        }

        uint8_t fr_misc[28];
        memset(fr_misc, 0, sizeof(fr_misc));
        put_u32(fr_misc, 0, SF_VA_MISC_FRAMERATE);
        uint32_t packed_fr = enc->fps_num | ((enc->fps_den > 1u ? enc->fps_den : 0u) << 16);
        put_u32(fr_misc, 4, packed_fr);
        if (enc->va_create_buffer(enc->va_dpy, enc->va_ctx, SF_VA_ENC_MISC_BUF_TYPE,
                                  sizeof(fr_misc), 1, fr_misc, &bufs[nbufs]) == SF_VA_STATUS_SUCCESS) {
            nbufs++;
        }
        enc->seq_dirty = 0;
    }

    VAStatus st = enc->va_begin_picture(enc->va_dpy, enc->va_ctx, enc->va_in_surf);
    if (st == SF_VA_STATUS_SUCCESS && nbufs > 0) {
        st = enc->va_render_picture(enc->va_dpy, enc->va_ctx, bufs, nbufs);
    }
    if (st == SF_VA_STATUS_SUCCESS) {
        st = enc->va_end_picture(enc->va_dpy, enc->va_ctx);
    }
    if (st == SF_VA_STATUS_SUCCESS) {
        st = enc->va_sync_surface(enc->va_dpy, enc->va_in_surf);
    }
    for (int i = 0; i < nbufs; ++i) {
        enc->va_destroy_buffer(enc->va_dpy, bufs[i]);
    }
    if (st != SF_VA_STATUS_SUCCESS) {
        return -1;
    }

    void *seg_ptr = NULL;
    if (enc->va_map_buffer(enc->va_dpy, enc->va_coded, &seg_ptr) != SF_VA_STATUS_SUCCESS ||
        !seg_ptr) {
        return -1;
    }
    size_t total = 0;
    for (sf_va_coded_segment *seg = (sf_va_coded_segment *)seg_ptr; seg != NULL;
         seg = (sf_va_coded_segment *)seg->next) {
        if (!seg->buf || !seg->size) continue;
        if (total + seg->size > out_cap) {
            enc->va_unmap_buffer(enc->va_dpy, enc->va_coded);
            return -1;
        }
        memcpy(out_buf + total, seg->buf, seg->size);
        total += seg->size;
    }
    enc->va_unmap_buffer(enc->va_dpy, enc->va_coded);
    enc->frame_idx += 1;
    return (int32_t)total;
}

struct sf_hw_enc *sf_linux_hw_open(uint32_t width, uint32_t height, uint32_t fps_num,
                                    uint32_t fps_den, uint32_t bitrate_bps, uint32_t codec,
                                    uint32_t is_10bit, uint32_t *out_backend) {
    if (width < 240 || height < 136 || (width & 1) || (height & 1) || !fps_num || !fps_den ||
        codec > SF_CODEC_HEVC) {
        return NULL;
    }
    struct sf_hw_enc *enc = calloc(1, sizeof(*enc));
    if (!enc) return NULL;
    enc->drm_fd = -1;
    enc->width = width;
    enc->height = height;
    enc->fps_num = fps_num;
    enc->fps_den = fps_den;
    enc->bitrate_bps = bitrate_bps;
    enc->codec = codec;
    enc->is_10bit = is_10bit ? 1u : 0u;

    if (try_open_nvenc(enc, width, height, fps_num, fps_den, bitrate_bps, codec, enc->is_10bit) ||
        try_open_vaapi(enc, width, height, bitrate_bps, codec, enc->is_10bit)) {
        if (out_backend) *out_backend = enc->backend;
        return enc;
    }
    free(enc);
    return NULL;
}

int32_t sf_linux_hw_encode(struct sf_hw_enc *enc, const uint8_t *plane_data, size_t plane_len,
                           uint64_t pts_ms, uint32_t force_keyframe, uint32_t new_bitrate_bps,
                           uint8_t *out_buf, size_t out_cap) {
    if (!enc || !plane_data || !out_buf || !out_cap) return -1;
    size_t y_bytes = (size_t)enc->width * (size_t)enc->height * (enc->is_10bit ? 2u : 1u);
    size_t uv_bytes = y_bytes / 2u;
    if (plane_len < y_bytes + uv_bytes) return -1;

    if (enc->backend == SF_BACKEND_NVENC) {
        return encode_nvenc(enc, plane_data, pts_ms, force_keyframe, new_bitrate_bps, out_buf, out_cap);
    }
    if (enc->backend == SF_BACKEND_VAAPI) {
        return encode_vaapi(enc, plane_data, force_keyframe, new_bitrate_bps, out_buf, out_cap);
    }
    return -1;
}

void sf_linux_hw_close(struct sf_hw_enc *enc) {
    if (!enc) return;
    if (enc->backend == SF_BACKEND_VAAPI && enc->va_dpy) {
        VASurfaceID surfs[3] = { enc->va_in_surf, enc->va_recon[0], enc->va_recon[1] };
        if (enc->va_coded) enc->va_destroy_buffer(enc->va_dpy, enc->va_coded);
        if (enc->va_ctx) enc->va_destroy_context(enc->va_dpy, enc->va_ctx);
        if (surfs[0] || surfs[1] || surfs[2]) enc->va_destroy_surfaces(enc->va_dpy, surfs, 3);
        if (enc->va_cfg) enc->va_destroy_config(enc->va_dpy, enc->va_cfg);
        if (enc->va_terminate) enc->va_terminate(enc->va_dpy);
    }
    if (enc->drm_fd >= 0) close(enc->drm_fd);
    if (enc->lib_va_drm) dlclose(enc->lib_va_drm);
    if (enc->lib_va) dlclose(enc->lib_va);
    if (enc->nv_session) {
        if (enc->nv_in_buf && enc->nv_fns.destroy_input_buffer)
            enc->nv_fns.destroy_input_buffer(enc->nv_session, enc->nv_in_buf);
        if (enc->nv_out_buf && enc->nv_fns.destroy_bitstream_buffer)
            enc->nv_fns.destroy_bitstream_buffer(enc->nv_session, enc->nv_out_buf);
        if (enc->nv_fns.destroy_encoder)
            enc->nv_fns.destroy_encoder(enc->nv_session);
    }
    if (enc->cu_ctx && enc->cu_ctx_destroy) enc->cu_ctx_destroy(enc->cu_ctx);
    if (enc->lib_nvenc) dlclose(enc->lib_nvenc);
    if (enc->lib_cuda) dlclose(enc->lib_cuda);
    free(enc);
}

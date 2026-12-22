#import <AVFoundation/AVFoundation.h>
#import <VideoToolbox/VideoToolbox.h>

enum {
    SFWidth = 1280,
    SFHeight = 720,
    SFDefaultWidth = 1280,
    SFDefaultHeight = 720,
    SFPreviewWidth = 640,
    SFPreviewHeight = 360,
    SFPreviewBytes = 640 * 360 * 4
};

typedef NS_ENUM(uint32_t, SFPixelFormat) {
    SFPixelBGRA = 0,
    SFPixelNV12 = 1,
    SFPixelP010 = 2,
    SFPixelYUYV = 3,
    SFPixelUYVY = 4,
    SFPixelMJPEG = 5,
};

typedef NS_ENUM(uint32_t, SFColourSpace) {
    SFColourRec709 = 0,
    SFColourRec2020HLG = 1,
    SFColourRec2020PQ = 2,
};

typedef struct {
    uint32_t width;
    uint32_t height;
    uint32_t fpsNum;
    uint32_t fpsDen;
    uint32_t pixelFormat;
    uint32_t colourSpace;
} SFVideoProfile;
_Static_assert(sizeof(SFVideoProfile) == 24, "Rust video profile size");

typedef NS_ENUM(uint32_t, SFArchiveCodec) {
    SFArchiveH264 = 0,
    SFArchiveHEVC = 1,
    SFArchiveHEVC10 = 2,
    SFArchiveProRes422Proxy = 3,
    SFArchiveProRes422LT = 4,
    SFArchiveProRes422 = 5,
};

typedef NS_ENUM(uint32_t, SFStreamPreset) {
    SFStreamPub4G = 0,
    SFStreamVenueFibre = 1,
    SFStreamStadiumMaster = 2,
};

typedef NS_ENUM(uint32_t, SFStreamCodec) {
    SFStreamH264 = 0,
    SFStreamHEVC = 1,
};

typedef struct {
    uint32_t codec;
    uint32_t bitrateBps;
    uint64_t partMaxBytes;
    SFVideoProfile streamProfile;
    uint32_t streamPreset;
    uint32_t streamCodec;
    uint32_t streamAudioBitrateBps;
    int32_t avSyncOffsetMs;
} SFRecordConfig;
_Static_assert(sizeof(SFRecordConfig) == 56, "Rust record config size");

typedef NS_ENUM(int64_t, SFProblem) {
    SFOK,
    SFPermission,
    SFUnavailable,
    SFFormat,
    SFHardware,
    SFWrite,
    SFOverrun,
    SFInterrupted,
    SFNoMedia,
    SFBundle,
    SFTiming
};

// Native state is owned by one dispatch queue. Only a snapshot crosses the ABI.
typedef struct {
    uint64_t frames;
    int64_t peaks[2];
    double energy[3];
    uint64_t inWindow;
    uint32_t history[4];
    double sums[2];
    uint32_t activeChannels, dcHistory;
} SFSoundcheck;
_Static_assert(sizeof(SFSoundcheck) == 96, "Rust soundcheck snapshot size");
extern bool studio_measure(SFSoundcheck *check, const uint8_t *data, size_t bytes, int64_t *peaks);

typedef struct {
    int64_t problem, done, preview, recording, frames, milliseconds, dropped, hardware, audio, peak,
        audioBuffers, peakRight, clips;
    SFSoundcheck soundcheck;
    int64_t movieIssue;
    uint64_t movieSkipped, streamSkipped;
    int64_t cameraAbsent;
    uint64_t cameraLosses, holdingFrames;
    int64_t masterFrame, videoPending;
} SFStatus;
_Static_assert(sizeof(SFStatus) == 264, "Rust camera snapshot size");

enum { SFMusicRate = 320000, SFVideoRate = 4000000 };
enum { SFRehearsalGrace = 500 * NSEC_PER_MSEC };
typedef NS_ENUM(uint8_t, SFPCMResult) { SFPCMFailed, SFPCMOK, SFPCMSlow, SFPCMLow };
// Borrowed stereo floats are valid until the next serial mix or release.
extern const float *studio_mix(void *bus, void *master, bool recording, const void *data,
                               uint32_t channels, size_t frames, bool *reset, int64_t deliveryUs);
extern void studio_mix_end(void *bus);
extern SFPCMResult studio_pcm(void *input, int64_t pts, const void *data, size_t bytes);
extern void studio_pcm_end(void *input, bool clean);

SFVideoProfile SFDefaultProfile(void);
SFVideoProfile SFDefaultBGRAProfile(void);
BOOL SFProfileValid(SFVideoProfile profile);
uint32_t SFDefaultBitrateForProfile(SFVideoProfile profile);
OSType SFCVPixelFormat(uint32_t pixelFormat);
BOOL SFIsSupportedCVPixelFormat(OSType cvFormat);
void SFApplyColourAttachments(CVBufferRef buffer, uint32_t colourSpace);
uint32_t SFDetectColourSpace(CVBufferRef buffer);
BOOL SFConvertPixelBufferInto(VTPixelTransferSessionRef *sessionRef, CVPixelBufferRef src,
                              CVPixelBufferRef dst, uint32_t colourSpace);
CVPixelBufferRef SFConvertPixelBuffer(VTPixelTransferSessionRef *sessionRef, CVPixelBufferRef src,
                                      size_t dstWidth, size_t dstHeight, OSType dstFormat,
                                      uint32_t colourSpace) CF_RETURNS_RETAINED;
BOOL SFScalePixelBufferToPreviewRGBA(VTPixelTransferSessionRef *sessionRef,
                                     CVPixelBufferRef *scratchBgra, CVPixelBufferRef src,
                                     uint8_t *dstRgba);

VTCompressionSessionRef SFEncoder(void) CF_RETURNS_RETAINED;
VTCompressionSessionRef SFEncoderForProfile(SFVideoProfile profile, uint32_t bitrate,
                                            BOOL allowHevc) CF_RETURNS_RETAINED;
VTCompressionSessionRef SFEncoderForArchive(SFVideoProfile profile, uint32_t codec,
                                            uint32_t bitrate) CF_RETURNS_RETAINED;
SFRecordConfig SFDefaultRecordConfig(SFVideoProfile profile);
// Take sole ownership after the last submission. Never call on a borrowed session.
void SFRetireEncoder(VTCompressionSessionRef encoder, BOOL drained);

// Round on the unshifted programme clock both before and after encoding.
// The first three distinct pictures may land on 0, 0 and 1 ms. Preserve
// each, but never turn an actual duplicate into a new picture.
static inline int64_t SFRelayPictureSlot(int64_t elapsed, BOOL audio, BOOL newer, int64_t previous) {
    if (audio && newer && elapsed <= 1 && elapsed <= previous && previous < 2)
        return previous + 1;
    return elapsed;
}

// Optional stream tap. Its worker owns the Rust sender until finish or deallocation.
@interface SFRelay : NSObject
@property(nonatomic) BOOL adaptive;
@property(nonatomic) BOOL hasAudio;
@property(nonatomic) BOOL simulateBusy;
@property(nonatomic) BOOL preferHevc;
@property(nonatomic) uint32_t audioBitrate;
@property(nonatomic) uint32_t initialBitrate;
@property(nonatomic) SFVideoProfile profile;
@property(readonly) uint64_t skipped;
- (instancetype)initWithOwner:(void *)owner;
- (instancetype)initWithOwner:(void *)owner profile:(SFVideoProfile)profile;
// Camera queue only. Take ownership of the prepared encoder on success.
- (BOOL)adoptOpeningEncoder:(VTCompressionSessionRef)encoder;
- (void)skipOpeningPictures:(NSUInteger)count;
- (void)video:(CVPixelBufferRef)pixel time:(CMTime)pts duration:(CMTime)duration origin:(CMTime)origin;
- (void)offer:(CMSampleBufferRef)sample audio:(BOOL)audio origin:(CMTime)origin;
- (void)beginPictureTail;
- (void)finish:(BOOL)clean;
- (void)finishForLowSpace;
@end

// A per-title status word only. It never retains a camera, movie or frame.
typedef NS_ENUM(uint8_t, SFTitleState) {
    SFTitleQueued, SFTitleFading, SFTitleApplied, SFTitleBypassed, SFTitleEnded
};
@interface SFTitleTally : NSObject
- (void)update:(SFTitleState)state;
- (uint64_t)snapshot;
@end

// Optional programme lower-third compositor. Pre-renders text off-frame and
// blends onto bounded reusable surfaces, passing through untouched under
// memory pressure or when cleared. Never retains raw camera pixel buffers.
@interface SFLowerThird : NSObject
@property(nonatomic) BOOL simulateMemoryPressure;
@property(nonatomic) NSUInteger maxSurfaces;
@property(readonly) BOOL active, fading;
@property(readonly) size_t overlayX, overlayY, overlayWidth, overlayHeight;
- (instancetype)initWithQueue:(dispatch_queue_t)queue;
- (void)setTitle:(NSString *)title detail:(NSString *)detail;
- (void)setTitle:(NSString *)title detail:(NSString *)detail fade:(BOOL)fade;
- (void)clear;
- (void)invalidate;
- (CVPixelBufferRef)composite:(CVPixelBufferRef)pixel CF_RETURNS_RETAINED;
- (CVPixelBufferRef)composite:(CVPixelBufferRef)pixel at:(CMTime)pts CF_RETURNS_RETAINED;
@end

int sf_lower_third_selftest(void);
int sf_lower_third_multires_selftest(void);
int sf_dynamic_video_selftest(void);

// Only the generated pattern can inject a blocked writer.
typedef NS_ENUM(uint8_t, SFWriterStall) {
    SFWriterNormal, SFWriterStart, SFWriterAudio, SFWriterVideo, SFWriterFinish
};

@interface SFMovie : NSObject
@property(nonatomic, strong) SFRelay *relay;
@property(nonatomic) void *master;
- (void)finishMaster:(BOOL)clean;
- (void)setSceneCard:(id)card;
@property(readonly) SFProblem problem;
@property(readonly) int64_t movieIssue;
@property(nonatomic) BOOL simulateMovieFailure;
@property(nonatomic) SFWriterStall simulateWriterStall;
@property(nonatomic) BOOL simulateEncoderFailure;
@property(nonatomic) BOOL simulateEncoderStall;
@property(nonatomic) BOOL simulateLowSpace;
@property(nonatomic) BOOL simulateBusy;
@property(readonly) uint64_t skipped;
@property(readonly) int64_t frames, milliseconds, audioBuffers, masterFrame, videoPending;
@property(readonly) CMTime origin;
@property(readonly) BOOL hardware;
- (instancetype)initAt:(NSURL *)url audio:(BOOL)audio queue:(dispatch_queue_t)queue
         openingFault:(SFProblem)fault relay:(SFRelay *)relay;
- (instancetype)initAt:(NSURL *)url audio:(BOOL)audio queue:(dispatch_queue_t)queue
         openingFault:(SFProblem)fault relay:(SFRelay *)relay profile:(SFVideoProfile)profile;
- (instancetype)initAt:(NSURL *)url
                 audio:(BOOL)audio
                 queue:(dispatch_queue_t)queue
          openingFault:(SFProblem)fault
                 relay:(SFRelay *)relay
               profile:(SFVideoProfile)profile
                config:(SFRecordConfig)config
             mirrorDir:(NSURL *)mirrorDir;
- (void)setTitle:(NSString *)title detail:(NSString *)detail fade:(BOOL)fade
           tally:(SFTitleTally *)tally;
- (void)video:(CVPixelBufferRef)pixel time:(CMTime)pts duration:(CMTime)duration;
- (void)audio:(CMSampleBufferRef)sample sourceTime:(CMTime)sourcePts;
- (void)finishClean:(BOOL)clean completion:(void (^)(void))done;
@end

// The synthetic source is local and never opens a capture device.
CVPixelBufferRef SFPattern(int64_t frame) CF_RETURNS_RETAINED;
CVPixelBufferRef SFPatternForProfile(int64_t frame, SFVideoProfile profile) CF_RETURNS_RETAINED;
CVPixelBufferRef SFHoldingPicture(void) CF_RETURNS_RETAINED;
CVPixelBufferRef SFHoldingPictureForProfile(SFVideoProfile profile) CF_RETURNS_RETAINED;
CMSampleBufferRef SFPulse(int64_t frame) CF_RETURNS_RETAINED;
CMSampleBufferRef SFPulseForProfile(int64_t frame, SFVideoProfile profile) CF_RETURNS_RETAINED;
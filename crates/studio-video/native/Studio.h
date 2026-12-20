#import <AVFoundation/AVFoundation.h>
#import <VideoToolbox/VideoToolbox.h>

enum { SFWidth = 1280, SFHeight = 720, SFPreviewBytes = 640 * 360 * 4 };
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
VTCompressionSessionRef SFEncoder(void) CF_RETURNS_RETAINED;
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
@property(readonly) uint64_t skipped;
- (instancetype)initWithOwner:(void *)owner;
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
// blends onto bounded reusable BGRA surfaces, passing through untouched under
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
- (void)setTitle:(NSString *)title detail:(NSString *)detail fade:(BOOL)fade
           tally:(SFTitleTally *)tally;
- (void)video:(CVPixelBufferRef)pixel time:(CMTime)pts duration:(CMTime)duration;
- (void)audio:(CMSampleBufferRef)sample sourceTime:(CMTime)sourcePts;
- (void)finishClean:(BOOL)clean completion:(void (^)(void))done;
@end

// The synthetic source is local and never opens a capture device.
CVPixelBufferRef SFPattern(int64_t frame) CF_RETURNS_RETAINED;
CVPixelBufferRef SFHoldingPicture(void) CF_RETURNS_RETAINED;
CMSampleBufferRef SFPulse(int64_t frame) CF_RETURNS_RETAINED;

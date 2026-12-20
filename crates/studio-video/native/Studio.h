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
    uint64_t inWindow, history[4], activeChannels;
} SFSoundcheck;
extern bool studio_measure(SFSoundcheck *check, const uint8_t *data, size_t bytes, int64_t *peaks);

typedef struct {
    int64_t problem, done, preview, recording, frames, milliseconds, dropped, hardware, audio, peak,
        audioBuffers, peakRight, clips;
    SFSoundcheck soundcheck;
    int64_t movieIssue;
    uint64_t movieSkipped, streamSkipped;
    int64_t cameraAbsent;
    uint64_t cameraLosses, holdingFrames;
} SFStatus;
_Static_assert(sizeof(SFStatus) == 248, "Rust camera snapshot size");

enum { SFMusicRate = 320000, SFVideoRate = 4000000 };
typedef NS_ENUM(uint8_t, SFPCMResult) { SFPCMFailed, SFPCMOK, SFPCMSlow, SFPCMLow };
extern SFPCMResult studio_pcm(void *input, int64_t pts, const void *data, size_t bytes);
extern void studio_pcm_end(void *input, bool clean);
VTCompressionSessionRef SFEncoder(void) CF_RETURNS_RETAINED;

// Optional stream tap. Its worker owns the Rust sender until finish or deallocation.
@interface SFRelay : NSObject
@property(nonatomic) BOOL adaptive;
@property(nonatomic) BOOL hasAudio;
@property(nonatomic) BOOL simulateBusy;
@property(readonly) uint64_t skipped;
- (instancetype)initWithOwner:(void *)owner;
- (void)video:(CVPixelBufferRef)pixel time:(CMTime)pts duration:(CMTime)duration origin:(CMTime)origin;
- (void)offer:(CMSampleBufferRef)sample audio:(BOOL)audio origin:(CMTime)origin;
- (void)finish:(BOOL)clean;
@end

// Optional programme lower-third compositor. Pre-renders text off-frame and
// blends onto bounded reusable BGRA surfaces, passing through untouched under
// memory pressure or when cleared. Never retains raw camera pixel buffers.
@interface SFLowerThird : NSObject
@property(nonatomic) BOOL simulateMemoryPressure;
@property(nonatomic) NSUInteger maxSurfaces;
@property(readonly) BOOL active;
@property(readonly) size_t overlayX, overlayY, overlayWidth, overlayHeight;
- (instancetype)initWithQueue:(dispatch_queue_t)queue;
- (void)setTitle:(NSString *)title detail:(NSString *)detail;
- (void)clear;
- (void)invalidate;
- (CVPixelBufferRef)composite:(CVPixelBufferRef)pixel CF_RETURNS_RETAINED;
@end

int sf_lower_third_selftest(void);

@interface SFMovie : NSObject
@property(nonatomic, strong) SFRelay *relay;
@property(nonatomic) void *master;
- (void)finishMaster:(BOOL)clean;
@property(readonly) SFProblem problem;
@property(readonly) int64_t movieIssue;
@property(nonatomic) BOOL simulateMovieFailure;
@property(nonatomic) BOOL simulateBusy;
@property(readonly) uint64_t skipped;
@property(readonly) int64_t frames, milliseconds, audioBuffers;
@property(readonly) CMTime origin;
@property(readonly) BOOL hardware;
- (instancetype)initAt:(NSURL *)url audio:(BOOL)audio queue:(dispatch_queue_t)queue;
- (void)setTitle:(NSString *)title detail:(NSString *)detail;
- (void)video:(CVPixelBufferRef)pixel time:(CMTime)pts duration:(CMTime)duration;
- (void)audio:(CMSampleBufferRef)sample;
- (void)finishClean:(BOOL)clean completion:(void (^)(void))done;
@end

// The synthetic source is local and never opens a capture device.
CVPixelBufferRef SFPattern(int64_t frame) CF_RETURNS_RETAINED;
CVPixelBufferRef SFHoldingPicture(void) CF_RETURNS_RETAINED;
CMSampleBufferRef SFPulse(int64_t frame) CF_RETURNS_RETAINED;

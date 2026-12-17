#import "Studio.h"
#import <Accelerate/Accelerate.h>
#import <AudioToolbox/AudioToolbox.h>
#import <stdatomic.h>

// All calls originate on one serial queue. The Rust callback copies the bytes
// before returning and never waits for the socket.
extern uint32_t studio_offer(void *owner, bool audio, int64_t ms, const void *data, size_t size,
                             const void *config, size_t configSize);
extern bool studio_request_keyframe(const void *owner);
extern void studio_end(void *owner, bool complete);

typedef struct {
    const uint8_t *input;
    UInt32 frames;
    bool finish;
    // AudioConverter may use the most recently returned bytes until the next pull.
    uint8_t buffer[8 * 1024];
} SFSource;

enum { SFNeedMore = 'need' };
static OSStatus pull(AudioConverterRef converter, UInt32 *count, AudioBufferList *data,
                     AudioStreamPacketDescription **packets, void *context) {
    (void)converter;
    (void)packets;
    SFSource *source = context;
    UInt32 frames = MIN(*count, MIN(source->frames, 1024));
    *count = frames;
    if (!frames)
        return source->finish ? noErr : SFNeedMore;
    memcpy(source->buffer, source->input, frames * 8);
    source->input += frames * 8;
    source->frames -= frames;
    data->mNumberBuffers = 1;
    data->mBuffers[0] = (AudioBuffer){2, frames * 8, source->buffer};
    return noErr;
}

// Keep one complete AAC access unit for the decoder's overlap window.
enum { SFOverlap = 1024, SFOverlapMs = (SFOverlap + 24) / 48 };

@implementation SFRelay {
    void *_owner;
    dispatch_queue_t _queue;
    dispatch_semaphore_t _slots;
    atomic_bool _failed;
    VTCompressionSessionRef _video;
    atomic_uint _requested;
    atomic_bool _keyframe;
    uint32_t _applied;
    NSMutableData *_scratch;
    CVPixelBufferPoolRef _pool;
    atomic_uint _inFlight;
    AudioConverterRef _aac;
    SFSource _source;
    int64_t _first, _packetOrigin, _inputFrames, _outputFrames;
}

- (instancetype)initWithOwner:(void *)owner {
    if (!(self = [super init]))
        return nil;
    _owner = owner;
    _requested = SFVideoRate;
    _queue = dispatch_queue_create("studio.stream", DISPATCH_QUEUE_SERIAL_WITH_AUTORELEASE_POOL);
    _slots = dispatch_semaphore_create(16);
    return self;
}

- (void)dealloc {
    [self endVideo];
    if (_pool)
        CVPixelBufferPoolRelease(_pool);
    if (_aac)
        AudioConverterDispose(_aac);
    if (_owner)
        studio_end(_owner, false);
}

- (BOOL)beginAudio:(int64_t)pts {
    AudioStreamBasicDescription pcm = {.mSampleRate = 48000,
                                       .mFormatID = kAudioFormatLinearPCM,
                                       .mFormatFlags =
                                           kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
                                       .mBytesPerPacket = 8,
                                       .mFramesPerPacket = 1,
                                       .mBytesPerFrame = 8,
                                       .mChannelsPerFrame = 2,
                                       .mBitsPerChannel = 32};
    AudioStreamBasicDescription aac = {.mSampleRate = 48000,
                                       .mFormatID = kAudioFormatMPEG4AAC,
                                       .mFramesPerPacket = 1024,
                                       .mChannelsPerFrame = 2};
    UInt32 rate = SFMusicRate, quality = kAudioConverterQuality_Max;
    AudioConverterPrimeInfo prime = {0};
    UInt32 size = sizeof(rate);
    if (AudioConverterNew(&pcm, &aac, &_aac) ||
        AudioConverterSetProperty(_aac, kAudioConverterEncodeBitRate, sizeof(rate), &rate) ||
        AudioConverterSetProperty(_aac, kAudioConverterCodecQuality, sizeof(quality), &quality) ||
        AudioConverterGetProperty(_aac, kAudioConverterEncodeBitRate, &size, &rate) ||
        rate != SFMusicRate)
        return NO;
    size = sizeof(prime);
    if (AudioConverterGetProperty(_aac, kAudioConverterPrimeInfo, &size, &prime))
        return NO;
    _first = pts;
    // The packet before the first music packet supplies its transform
    // overlap. Move the whole audio clock forward to fit it before the attack.
    _packetOrigin = SFOverlap + MAX(pts, (int64_t)(prime.leadingFrames % 1024));
    _outputFrames = -(int64_t)prime.leadingFrames;
    return YES;
}

// AAC timestamps use the input sample clock, including encoder priming. Reject
// discontinuities instead of silently closing up a missing piece of sound.
- (BOOL)encode:(const void *)pcm frames:(UInt32)frames time:(int64_t)pts {
    if (pcm && !_aac && ![self beginAudio:pts])
        return NO;
    if (pcm && llabs(pts - _first - _inputFrames) > 960)
        return NO;
    _source.input = pcm;
    _source.frames = frames;
    _source.finish = !pcm;
    _inputFrames += frames;
    for (int n = 0; n < 128; n++) {
        uint8_t packet[8192];
        AudioBufferList out = {1, {{2, sizeof(packet), packet}}};
        AudioStreamPacketDescription desc = {0};
        UInt32 count = 1;
        OSStatus status = AudioConverterFillComplexBuffer(_aac, pull, &_source, &count, &out, &desc);
        if (status && status != SFNeedMore)
            return NO;
        if (count) {
            if (count != 1 || desc.mStartOffset || !desc.mDataByteSize ||
                desc.mDataByteSize > sizeof(packet))
                return NO;
            if (_outputFrames + 1024 > -SFOverlap && _outputFrames < _inputFrames) {
                int64_t start = _packetOrigin + _outputFrames;
                if (!studio_offer(_owner, true, (start + 24) / 48, packet, desc.mDataByteSize, NULL, 0))
                    return NO;
            }
            _outputFrames += 1024;
        }
        if (!count || status == SFNeedMore)
            return !_source.frames && (pcm || _outputFrames >= _inputFrames);
    }
    return NO;
}

- (BOOL)forward:(CMSampleBufferRef)sample audio:(BOOL)audio origin:(CMTime)origin {
    CMTime elapsed = CMTimeSubtract(CMSampleBufferGetPresentationTimeStamp(sample), origin);
    if (!CMTIME_IS_NUMERIC(elapsed) || elapsed.value < 0)
        return NO;
    CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sample);
    size_t length = block ? CMBlockBufferGetDataLength(block) : 0;
    if (!length || length > (audio ? 384000 : 1048576))
        return NO;
    char *bytes = NULL;
    size_t contiguous = 0;
    __attribute__((objc_precise_lifetime)) NSMutableData *copy = nil;
    if (CMBlockBufferGetDataPointer(block, 0, &contiguous, NULL, &bytes) || contiguous < length) {
        copy = [NSMutableData dataWithLength:length];
        if (CMBlockBufferCopyDataBytes(block, 0, length, copy.mutableBytes))
            return NO;
        bytes = copy.mutableBytes;
    }
    if (audio) {
        if (length % 8 || length / 8 != CMSampleBufferGetNumSamples(sample))
            return NO;
        int64_t pts = CMTimeConvertScale(elapsed, 48000, kCMTimeRoundingMethod_Default).value;
        return [self encode:bytes frames:(UInt32)(length / 8) time:pts];
    }
    NSArray *attachments = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, false);
    NSData *config = nil;
    if (![attachments.firstObject[(__bridge NSString *)kCMSampleAttachmentKey_NotSync] boolValue]) {
        CMFormatDescriptionRef format = CMSampleBufferGetFormatDescription(sample);
        NSDictionary *atoms = (__bridge NSDictionary *)CMFormatDescriptionGetExtension(
            format, kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms);
        config = atoms[@"avcC"];
        if (![config isKindOfClass:NSData.class] || !config.length)
            return NO;
    }
    int64_t ms = CMTimeConvertScale(elapsed, 1000, kCMTimeRoundingMethod_Default).value;
    // Open the stream at zero. Hold only the opening picture through
    // priming, keeping subsequent pictures in sync with the audio clock.
    if (_hasAudio && ms > 0)
        ms += SFOverlapMs;
    uint32_t target = studio_offer(_owner, false, ms, bytes, length, config.bytes, config.length);
    if (target)
        atomic_store(&_requested, target);
    return target != 0;
}

// Only external streams get a second encoder. Its target follows network
// pressure, while the primary movie and both audio encoders stay independent.
- (void)endVideo {
    if (_video) {
        if (VTCompressionSessionCompleteFrames(_video, kCMTimeInvalid))
            atomic_store(&_failed, true);
        VTCompressionSessionInvalidate(_video);
        CFRelease(_video);
        _video = NULL;
    }
}

- (void)failVideo {
    if (!atomic_exchange(&_failed, true))
        dispatch_async(_queue, ^{
            [self close:NO];
        });
}

// Noisy footage can overshoot even the hardware rate limits. Reduce the
// spatial detail of only the uplink picture. Preserve the coded dimensions,
// cadence, SPS/PPS and timestamps throughout the same live connection.
- (CVPixelBufferRef)streamPicture:(CVPixelBufferRef)pixel CF_RETURNS_RETAINED {
    if (_applied >= SFVideoRate)
        return CVPixelBufferRetain(pixel);
    size_t width = _applied >= 3000000   ? 960
                   : _applied >= 2000000 ? 800
                   : _applied >= 1250000 ? 640
                                         : 480;
    size_t height = width * 9 / 16;
    if (!_pool) {
        NSDictionary *attributes = @{
            (NSString *)kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_32BGRA),
            (NSString *)kCVPixelBufferWidthKey : @(SFWidth),
            (NSString *)kCVPixelBufferHeightKey : @(SFHeight),
            (NSString *)kCVPixelBufferIOSurfacePropertiesKey : @{}
        };
        if (CVPixelBufferPoolCreate(NULL, NULL, (__bridge CFDictionaryRef)attributes, &_pool))
            return NULL;
        _scratch = [NSMutableData dataWithLength:960 * 540 * 4];
    }
    CVPixelBufferRef out = NULL;
    if (CVPixelBufferPoolCreatePixelBuffer(NULL, _pool, &out))
        return NULL;
    BOOL ok = NO;
    if (!CVPixelBufferLockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly)) {
        if (!CVPixelBufferLockBaseAddress(out, 0)) {
            vImage_Buffer src = {CVPixelBufferGetBaseAddress(pixel), SFHeight, SFWidth,
                                 CVPixelBufferGetBytesPerRow(pixel)};
            vImage_Buffer small = {_scratch.mutableBytes, height, width, width * 4};
            vImage_Buffer dst = {CVPixelBufferGetBaseAddress(out), SFHeight, SFWidth,
                                 CVPixelBufferGetBytesPerRow(out)};
            ok = !vImageScale_ARGB8888(&src, &small, NULL, kvImageNoFlags) &&
                 !vImageScale_ARGB8888(&small, &dst, NULL, kvImageNoFlags);
            CVPixelBufferUnlockBaseAddress(out, 0);
        }
        CVPixelBufferUnlockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly);
    }
    if (!ok) {
        CVPixelBufferRelease(out);
        return NULL;
    }
    return out;
}

- (void)video:(CVPixelBufferRef)pixel time:(CMTime)pts duration:(CMTime)duration origin:(CMTime)origin {
    if (atomic_load(&_failed))
        return;
    // Only skip raw pictures. Discarding an encoded reference frame
    // could leave viewers unable to decode the pictures that follow it.
    if (atomic_load(&_inFlight) >= 8 || _simulateBusy) {
        _skipped++;
        return;
    }
    if (!_video)
        _video = SFEncoder();
    if (!_video) {
        [self failVideo];
        return;
    }
    uint32_t requested = atomic_load(&_requested);
    if (_applied != requested) {
        // Request a one-second limit with headroom for keyframes.
        NSDictionary *settings = @{
            (__bridge NSString *)kVTCompressionPropertyKey_AverageBitRate : @(requested),
            (__bridge NSString *)
            kVTCompressionPropertyKey_DataRateLimits : @[ @(requested * 3 / 16), @1 ]
        };
        if (VTSessionSetProperties(_video, (__bridge CFDictionaryRef)settings)) {
            [self failVideo];
            return;
        }
        _applied = requested;
    }
    CVPixelBufferRef source = [self streamPicture:pixel];
    if (!source) {
        [self failVideo];
        return;
    }
    NSDictionary *options = atomic_exchange(&_keyframe, false)
                                ? @{(__bridge NSString *)kVTEncodeFrameOptionKey_ForceKeyFrame : @YES}
                                : nil;
    atomic_fetch_add(&_inFlight, 1);
    OSStatus result = VTCompressionSessionEncodeFrameWithOutputHandler(
        _video, source, pts, duration, (__bridge CFDictionaryRef)options, NULL,
        ^(OSStatus code, VTEncodeInfoFlags flags, CMSampleBufferRef sample) {
            atomic_fetch_sub(&self->_inFlight, 1);
            if (code || !sample || (flags & kVTEncodeInfo_FrameDropped))
                [self failVideo];
            else
                [self offer:sample audio:NO origin:origin];
        });
    CVPixelBufferRelease(source);
    if (result)
        [self failVideo];
}

- (void)offer:(CMSampleBufferRef)sample audio:(BOOL)audio origin:(CMTime)origin {
    if (atomic_load(&_failed))
        return;
    if (dispatch_semaphore_wait(_slots, DISPATCH_TIME_NOW)) {
        atomic_store(&_failed, true);
        dispatch_async(_queue, ^{
            [self close:NO];
        });
        return;
    }
    CFRetain(sample);
    dispatch_async(_queue, ^{
        if (!atomic_load(&self->_failed) && ![self forward:sample audio:audio origin:origin]) {
            atomic_store(&self->_failed, true);
            [self close:NO];
        }
        if (self->_owner && studio_request_keyframe(self->_owner))
            atomic_store(&self->_keyframe, true);
        CFRelease(sample);
        dispatch_semaphore_signal(self->_slots);
    });
}

- (void)close:(BOOL)complete {
    if (_owner) {
        studio_end(_owner, complete);
        _owner = NULL;
    }
}

- (void)finish:(BOOL)clean {
    [self endVideo];
    dispatch_async(_queue, ^{
        if (self->_owner) {
            BOOL ok = clean && !atomic_load(&self->_failed) &&
                      (!self->_aac || [self encode:NULL frames:0 time:0]);
            [self close:ok];
        }
    });
}
@end

#import "Studio.h"
#import <Accelerate/Accelerate.h>
#import <AudioToolbox/AudioToolbox.h>
#import <math.h>
#import <stdatomic.h>
#import <stdlib.h>
#import <string.h>
#import <unistd.h>
#import <CommonCrypto/CommonDigest.h>

// All calls originate on one serial queue. The Rust callback copies the bytes
// before returning and never waits for the socket.
extern uint32_t studio_offer(void *owner, bool audio, int64_t ms, const void *data, size_t size,
                             const void *config, size_t configSize);
extern uint32_t studio_offer_ex(void *owner, bool audio, bool isHevc, int64_t ms, const void *data,
                                size_t size, const void *config, size_t configSize);
extern bool studio_request_keyframe(const void *owner);
extern bool studio_stream_wants_h264(const void *owner);
extern void studio_end(void *owner, bool complete, bool audioOverflow);
extern void studio_encoded_audio(void *owner, const uint8_t *digest, uint64_t packets,
                                 int64_t first, int64_t frames, int64_t leading, int64_t trailing);

typedef struct {
    uint32_t (*offer)(void *owner, bool audio, int64_t ms, const void *data, size_t size,
                      const void *config, size_t configSize);
    bool (*requestKeyframe)(const void *owner);
    void (*end)(void *owner, bool complete, bool audioOverflow);
} SFRelaySink;

static const SFRelaySink SFDefaultSink = {
    .offer = studio_offer,
    .requestKeyframe = studio_request_keyframe,
    .end = studio_end,
};

typedef struct {
    VTCompressionSessionRef (*create)(void *ctx);
    OSStatus (*setProperties)(void *ctx, VTCompressionSessionRef session, CFDictionaryRef props);
    OSStatus (*encode)(void *ctx, VTCompressionSessionRef session, CVPixelBufferRef image,
                       CMTime pts, CMTime duration, CFDictionaryRef options,
                       VTCompressionOutputHandler handler);
    OSStatus (*complete)(void *ctx, VTCompressionSessionRef session);
    void (*invalidate)(void *ctx, VTCompressionSessionRef session);
    void (*release)(void *ctx, VTCompressionSessionRef session);
} SFVideoOps;

static VTCompressionSessionRef SFDefaultVideoCreate(void *ctx) {
    (void)ctx;
    return SFEncoder();
}

static OSStatus SFDefaultVideoSetProperties(void *ctx, VTCompressionSessionRef session,
                                            CFDictionaryRef props) {
    (void)ctx;
    return VTSessionSetProperties(session, props);
}

static OSStatus SFDefaultVideoEncode(void *ctx, VTCompressionSessionRef session,
                                     CVPixelBufferRef image, CMTime pts, CMTime duration,
                                     CFDictionaryRef options, VTCompressionOutputHandler handler) {
    (void)ctx;
    return VTCompressionSessionEncodeFrameWithOutputHandler(session, image, pts, duration, options,
                                                            NULL, handler);
}

static const SFVideoOps SFDefaultVideoOps = {
    .create = SFDefaultVideoCreate,
    .setProperties = SFDefaultVideoSetProperties,
    .encode = SFDefaultVideoEncode,
};

static void retireVideo(const SFVideoOps *ops, void *ctx, VTCompressionSessionRef session, BOOL drained) {
    if (ops == &SFDefaultVideoOps) {
        SFRetireEncoder(session, drained);
        return;
    }
    // Test drivers record teardown calls synchronously, after the sender ended.
    if (drained)
        ops->complete(ctx, session);
    ops->invalidate(ctx, session);
    ops->release(ctx, session);
}

@interface SFFlightToken : NSObject {
@public
    atomic_bool _done;
}
@end

@implementation SFFlightToken
- (instancetype)init {
    if (!(self = [super init]))
        return nil;
    atomic_init(&_done, false);
    return self;
}
@end

// Retained by the callbacks of one encoder only. A late callback from a
// retired encoder must never release space in its replacement.
@interface SFFlightGroup : NSObject {
@public
    atomic_uint _pending;
    atomic_bool _retiring;
}
@end

@implementation SFFlightGroup
- (instancetype)init {
    if ((self = [super init])) {
        atomic_init(&_pending, 0);
        atomic_init(&_retiring, false);
    }
    return self;
}
@end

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
    if (packets)
        *packets = NULL;
    SFSource *source = context;
    if (!*count)
        return noErr;
    UInt32 frames = MIN(*count, MIN(source->frames, 1024));
    *count = frames;
    if (!frames) {
        data->mNumberBuffers = 1;
        data->mBuffers[0] = (AudioBuffer){2, 0, NULL};
        return source->finish ? noErr : SFNeedMore;
    }
    memcpy(source->buffer, source->input, frames * 8);
    source->input += frames * 8;
    source->frames -= frames;
    data->mNumberBuffers = 1;
    data->mBuffers[0] = (AudioBuffer){2, frames * 8, source->buffer};
    return noErr;
}

// Keep one complete AAC access unit for the decoder's overlap window.
enum {
    SFOverlap = 1024,
    // Until the converter opens use the measured Apple AAC-LC lead.
    SFOverlapMs = (SFOverlap + 2112 % 1024 + 24) / 48,
    SFMaxAudioBlockBytes = 384000,
    // Two seconds or 1,024 callbacks can arrive together from SFMovie.
    // Allow live input behind that burst, bounding payload and objects.
    SFMaxQueuedAudioFrames = 3 * 48000,
    SFMaxQueuedAudioBlocks = 1536,
    // Matches studio-stream's Ordered::push limit ((1 << 20) - 5).
    SFMaxVideoPacketBytes = (1024 * 1024) - 5,
    SFMaxConfigBytes = 65536
};

// A stuck VideoToolbox service must not retain a take, a camera surface
// or a microphone buffer. Only test encoders have an Objective-C context.
@interface SFRelayRetry : NSObject {
@public
    const SFVideoOps *ops;
    id context;
    VTCompressionSessionRef encoder;
    dispatch_group_t work;
}
@end

@implementation SFRelayRetry
- (void)dealloc {
    if (encoder)
        retireVideo(ops, (__bridge void *)context, encoder, NO);
}
@end

@interface SFRelay ()
- (instancetype)initWithOwner:(void *)owner
                         sink:(const SFRelaySink *)sink
                     videoOps:(const SFVideoOps *)videoOps
                     videoCtx:(void *)videoCtx;
- (SFVideoProfile)effectiveEncoderProfile;
- (void)offer:(CMSampleBufferRef)sample
        audio:(BOOL)audio
       origin:(CMTime)origin
   videoState:(uint64_t)videoState;
- (void)failVideoForState:(uint64_t)expected;
- (void)seal;
- (void)drainQueueForTest;
- (void)pauseQueueForTest:(BOOL)paused;
- (unsigned int)queuedAudioFramesForTest;
- (int64_t)acceptedAudioFramesForTest;
- (unsigned int)inFlightForTest;
- (BOOL)hasAudioConverterForTest;
- (BOOL)hasOwnerForTest;
- (BOOL)hasDanglingSourceForTest;
- (int64_t)lastEmittedAudioEndForTest;
- (BOOL)videoInterruptedForTest;
- (uint32_t)appliedBitrateForTest;
- (void)setTestAudioBitrate:(UInt32)rate;
- (void)failVideoForTest;
- (BOOL)waitForRetryForTest;
@end

@implementation SFRelay {
    void *_owner;
    const SFRelaySink *_sink;
    const SFVideoOps *_videoOps;
    void *_videoCtx;
    dispatch_queue_t _queue;
    dispatch_semaphore_t _videoSlots, _audioSlots;
    atomic_uint _queuedAudioFrames;
    atomic_bool _audioOverflow;
    // Even values are active video generations; odd values mark an interrupted GOP.
    atomic_uint_fast64_t _videoState;
    CMTime _retryVideo;
    SFRelayRetry *_retryJob;
    BOOL _injected;
    atomic_bool _failed;
    atomic_bool _finishing;
    atomic_bool _finished;
    atomic_bool _protectTail, _brokenTail;
    BOOL _discardTail, _flushDrained;
    dispatch_group_t _testDrain;
    VTCompressionSessionRef _video;
    atomic_uint _requested;
    atomic_bool _keyframe;
    uint32_t _applied;
    NSMutableData *_scratch;
    CVPixelBufferPoolRef _pool;
    size_t _poolWidth, _poolHeight;
    VTPixelTransferSessionRef _scaler;
    SFFlightGroup *_flights;
    BOOL _hasSubmittedVideo;
    CMTime _lastVideoInputPts;
    int64_t _lastVideoInputMs;
    BOOL _sentVideo;
    int64_t _lastVideoMs, _pictureLeadMs;
    CMTime _lastVideoPts;
    AudioConverterRef _aac;
    SFSource _source;
    BOOL _audioFinished;
    BOOL _hasAudioMs;
    int64_t _lastAudioMs;
    UInt32 _testAudioBitrate;
    CC_SHA256_CTX _packetHashes;
    uint64_t _packetCount;
    int64_t _leading;
    BOOL _hashing;
    int64_t _first, _packetOrigin, _inputFrames, _outputFrames, _lastEmittedAudioEnd;
}

- (instancetype)initWithOwner:(void *)owner
                         sink:(const SFRelaySink *)sink
                     videoOps:(const SFVideoOps *)videoOps
                     videoCtx:(void *)videoCtx {
    const SFRelaySink *activeSink = sink ? sink : &SFDefaultSink;
    if (!(self = [super init])) {
        if (owner)
            activeSink->end(owner, false, false);
        return nil;
    }
    _owner = owner;
    _sink = activeSink;
    _videoOps = videoOps ? videoOps : &SFDefaultVideoOps;
    _videoCtx = videoCtx;
    atomic_init(&_videoState, 0);
    atomic_init(&_queuedAudioFrames, 0);
    atomic_init(&_audioOverflow, false);
    atomic_init(&_failed, false);
    atomic_init(&_finishing, false);
    atomic_init(&_finished, false);
    atomic_init(&_protectTail, false);
    atomic_init(&_brokenTail, false);
    if (sink)
        _testDrain = dispatch_group_create();
    atomic_init(&_requested, SFVideoRate);
    atomic_init(&_keyframe, false);
    _profile = SFDefaultBGRAProfile();
    _retryVideo = kCMTimeInvalid;
    _lastVideoInputPts = kCMTimeInvalid;
    _queue = dispatch_queue_create("studio.stream", DISPATCH_QUEUE_SERIAL_WITH_AUTORELEASE_POOL);
    // A full video queue cannot consume the PCM budget.
    _videoSlots = dispatch_semaphore_create(16);
    _audioSlots = dispatch_semaphore_create(SFMaxQueuedAudioBlocks);
    if (!_queue || !_videoSlots || !_audioSlots)
        return nil;
    return self;
}

- (instancetype)initWithOwner:(void *)owner {
    return [self initWithOwner:owner sink:NULL videoOps:NULL videoCtx:NULL];
}

- (instancetype)initWithOwner:(void *)owner profile:(SFVideoProfile)profile {
    if ((self = [self initWithOwner:owner])) {
        if (SFProfileValid(profile))
            _profile = profile;
    }
    return self;
}

- (void)setInitialBitrate:(uint32_t)initialBitrate {
    _initialBitrate = initialBitrate;
    if (initialBitrate > 0)
        atomic_store(&_requested, initialBitrate);
}

- (SFVideoProfile)effectiveEncoderProfile {
    SFVideoProfile p = SFProfileValid(_profile) ? _profile : SFDefaultBGRAProfile();
    if (p.pixelFormat == SFPixelP010 || p.colourSpace != SFColourRec709) {
        p.pixelFormat = SFPixelNV12;
        p.colourSpace = SFColourRec709;
    }
    return p;
}

- (void)dealloc {
    [self endVideo:NO];
    if (_scaler) {
        VTPixelTransferSessionInvalidate(_scaler);
        CFRelease(_scaler);
        _scaler = NULL;
    }
    if (_pool)
        CVPixelBufferPoolRelease(_pool);
    [self close:NO];
}

- (BOOL)beginAudio:(int64_t)pts {
    if (pts < 0 || pts > INT64_MAX / 2)
        return NO;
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
    UInt32 expectedRate = (_audioBitrate == 192000) ? 192000 : SFMusicRate;
    UInt32 rate = _testAudioBitrate ? _testAudioBitrate : expectedRate;
    UInt32 quality = kAudioConverterQuality_Max;
    AudioConverterPrimeInfo prime = {0};
    UInt32 size = sizeof(rate);
    AudioConverterRef converter = NULL;
    if (AudioConverterNew(&pcm, &aac, &converter) ||
        AudioConverterSetProperty(converter, kAudioConverterEncodeBitRate, sizeof(rate), &rate) ||
        AudioConverterSetProperty(converter, kAudioConverterCodecQuality, sizeof(quality),
                                  &quality) ||
        AudioConverterGetProperty(converter, kAudioConverterEncodeBitRate, &size, &rate) ||
        rate != expectedRate) {
        if (converter)
            AudioConverterDispose(converter);
        return NO;
    }
    size = sizeof(prime);
    if (AudioConverterGetProperty(converter, kAudioConverterPrimeInfo, &size, &prime) ||
        size != sizeof(prime)) {
        AudioConverterDispose(converter);
        return NO;
    }
#ifdef SF_AUDIT_ENCODER
    if (getenv("STUDIO_AUDIT_AAC") && getenv("STUDIO_STRESS_PATTERN"))
        fprintf(stderr, "SFPrime %u\n", (unsigned)prime.leadingFrames);
#endif
    _hashing = _sink == &SFDefaultSink && CC_SHA256_Init(&_packetHashes);
    _aac = converter;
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
    if (_audioFinished || !_owner)
        return NO;
    if (pcm) {
        if (!frames || pts < 0 || pts > INT64_MAX / 2)
            return NO;
        if (!_aac && ![self beginAudio:pts])
            return NO;
        if (llabs(pts - _first - _inputFrames) > 960)
            return NO;
    } else if (frames || !_aac) {
        return !frames && !_aac;
    }
    _source.input = pcm;
    _source.frames = frames;
    _source.finish = !pcm;
    _inputFrames += frames;
    BOOL ok = NO;
    for (int n = 0; n < 128; n++) {
        uint8_t packet[8192];
        AudioBufferList out = {1, {{2, sizeof(packet), packet}}};
        AudioStreamPacketDescription desc = {0};
        UInt32 count = 1;
        OSStatus status = AudioConverterFillComplexBuffer(_aac, pull, &_source, &count, &out, &desc);
        if (status && status != SFNeedMore)
            break;
        if (count) {
            if (count != 1 || desc.mStartOffset || !desc.mDataByteSize ||
                desc.mDataByteSize > out.mBuffers[0].mDataByteSize ||
                out.mBuffers[0].mDataByteSize > sizeof(packet))
                break;
            if (_outputFrames + 1024 > -SFOverlap && _outputFrames < _inputFrames) {
                int64_t start = _packetOrigin + _outputFrames;
                if (start < 0)
                    break;
                // Hash the sequence of binary access-unit digests. The
                // receipt is constant size and independent of timestamps,
                // retransmissions and how the receiver split its files.
                unsigned char digest[CC_SHA256_DIGEST_LENGTH];
                CC_SHA256(packet, desc.mDataByteSize, digest);
                if (_hashing && !CC_SHA256_Update(&_packetHashes, digest, sizeof digest))
                    _hashing = NO;
                if (!_packetCount++)
                    _leading = -_outputFrames;
#ifdef SF_AUDIT_ENCODER
                if (getenv("STUDIO_AUDIT_AAC") && getenv("STUDIO_STRESS_PATTERN")) {
                    char hex[CC_SHA256_DIGEST_LENGTH * 2 + 1];
                    for (size_t i = 0; i < sizeof digest; ++i)
                        snprintf(hex + i * 2, 3, "%02x", digest[i]);
                    fprintf(stderr, "SFAAC %lld %s\n", (long long)_outputFrames, hex);
                }
#endif
                int64_t ms = (start + 24) / 48;
                if (_hasAudioMs && ms <= _lastAudioMs)
                    break;
                if (!_sink->offer(_owner, true, ms, packet, desc.mDataByteSize, NULL, 0))
                    break;
                _hasAudioMs = YES;
                _lastAudioMs = ms;
                _lastEmittedAudioEnd = _outputFrames + 1024;
            }
            _outputFrames += 1024;
        }
        if (!count || status == SFNeedMore) {
            ok = !_source.frames && (pcm || _outputFrames >= _inputFrames);
            break;
        }
    }
    _source.input = NULL;
    _source.frames = 0;
    if (!pcm)
        _audioFinished = YES;
    return ok;
}

- (BOOL)forward:(CMSampleBufferRef)sample audio:(BOOL)audio origin:(CMTime)origin
        reported:(BOOL *)reported {
    if (!_owner)
        return NO;
    CMTime elapsed = CMTimeSubtract(CMSampleBufferGetPresentationTimeStamp(sample), origin);
    if (!CMTIME_IS_NUMERIC(elapsed) || CMTimeCompare(elapsed, kCMTimeZero) < 0)
        return NO;
    CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sample);
    size_t length = block ? CMBlockBufferGetDataLength(block) : 0;
    if (!audio && length > SFMaxVideoPacketBytes) {
        // Report only lengths. The publisher can shed this GOP before the
        // next AAC, without mapping or copying a rejected video buffer.
        *reported = YES;
        _sink->offer(_owner, false, 0, NULL, length, NULL, 0);
        return NO;
    }
    if (!length || (audio && length > SFMaxAudioBlockBytes))
        return NO;
    // Some CMBlockBuffers are fragmented. Reject unusable keyframes before
    // mapping or copying any of the compressed picture.
    NSData *config = nil;
    BOOL isHevc = NO;
    if (!audio) {
        CMFormatDescriptionRef format = CMSampleBufferGetFormatDescription(sample);
        isHevc = format && CMFormatDescriptionGetMediaSubType(format) == kCMVideoCodecType_HEVC;
        NSArray *attachments = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, false);
        if (![attachments.firstObject[(__bridge NSString *)kCMSampleAttachmentKey_NotSync] boolValue]) {
            if (!format)
                return NO;
            NSDictionary *atoms = (__bridge NSDictionary *)CMFormatDescriptionGetExtension(
                format, kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms);
            if (![atoms isKindOfClass:NSDictionary.class])
                return NO;
            config = atoms[isHevc ? @"hvcC" : @"avcC"];
            if (![config isKindOfClass:NSData.class] || !config.length)
                return NO;
            if (config.length > SFMaxConfigBytes) {
                *reported = YES;
                _sink->offer(_owner, false, 0, NULL, length, NULL, config.length);
                return NO;
            }
            size_t count = 0;
            if (isHevc) {
                if (CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(format, 0, NULL, NULL,
                                                                         &count, NULL) || count < 3)
                    return NO;
            } else {
                // Ask CoreMedia for the encoder's parameter sets only after
                // bounding the avcC. An IDR without its SPS and PPS cannot open.
                if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format, 0, NULL, NULL,
                                                                        &count, NULL) || count < 2)
                    return NO;
            }
        }
        if (!_sentVideo && !config)
            return NO;
    }
    char *bytes = NULL;
    size_t contiguous = 0;
    __attribute__((objc_precise_lifetime)) NSMutableData *copy = nil;
    if (CMBlockBufferGetDataPointer(block, 0, &contiguous, NULL, &bytes) || contiguous < length) {
        copy = [NSMutableData dataWithLength:length];
        if (!copy || CMBlockBufferCopyDataBytes(block, 0, length, copy.mutableBytes))
            return NO;
        bytes = copy.mutableBytes;
    }
    if (audio) {
        if (!_hasAudio)
            return NO;
        CMFormatDescriptionRef format = CMSampleBufferGetFormatDescription(sample);
        const AudioStreamBasicDescription *desc =
            format ? CMAudioFormatDescriptionGetStreamBasicDescription(format) : NULL;
        if (!desc || desc->mFormatID != kAudioFormatLinearPCM || desc->mSampleRate != 48000 ||
            desc->mChannelsPerFrame != 2 || desc->mBitsPerChannel != 32 ||
            desc->mBytesPerFrame != 8 || !(desc->mFormatFlags & kAudioFormatFlagIsFloat) ||
            (desc->mFormatFlags & (kAudioFormatFlagIsBigEndian | kAudioFormatFlagIsNonInterleaved)))
            return NO;
        CMItemCount samples = CMSampleBufferGetNumSamples(sample);
        if (length % 8 || samples <= 0 || length / 8 != (size_t)samples)
            return NO;
        CMTime scaled = CMTimeConvertScale(elapsed, 48000, kCMTimeRoundingMethod_Default);
        if (!CMTIME_IS_NUMERIC(scaled) || scaled.value < 0)
            return NO;
        return [self encode:bytes frames:(UInt32)(length / 8) time:scaled.value];
    }
    CMTime scaled = CMTimeConvertScale(elapsed, 1000, kCMTimeRoundingMethod_Default);
    if (!CMTIME_IS_NUMERIC(scaled) || scaled.value < 0)
        return NO;
    // Pass presentation time to the publisher even for the opening IDR.
    // Its decode time can be earlier to accommodate unmodified leading AAC.
    // Both tracks run on the serial relay queue. The sample position
    // of PCM zero includes the retained converter priming remainder.
    // Latch this offset at the first picture. An AAC converter which
    // opens later cannot move a previously accepted video clock back.
    if (!_sentVideo && _hasAudio)
        _pictureLeadMs = _aac ? (_packetOrigin - _first + 24) / 48 : SFOverlapMs;
    BOOL newer = _sentVideo && CMTimeCompare(elapsed, _lastVideoPts) > 0;
    int64_t ms = SFRelayPictureSlot(scaled.value, _hasAudio, newer, _lastVideoMs);
    if ((_sentVideo && (!newer || ms <= _lastVideoMs)) || ms > INT64_MAX - _pictureLeadMs)
        return NO;
    uint32_t target = (isHevc && _sink == &SFDefaultSink)
                          ? studio_offer_ex(_owner, false, true, ms + _pictureLeadMs, bytes, length,
                                            config.bytes, config.length)
                          : _sink->offer(_owner, false, ms + _pictureLeadMs, bytes, length,
                                         config.bytes, config.length);
    if (target) {
        _sentVideo = YES;
        _lastVideoMs = ms;
        _lastVideoPts = elapsed;
        atomic_store(&_requested, target);
    }
    return target != 0;
}

// Only external streams get a second encoder. Its target follows network
// pressure, while the primary movie and both audio encoders stay independent.
- (void)endVideo:(BOOL)flush {
    if (_video) {
        // Never wait for missing callbacks from a retired generation
        // on the queue that also carries the live PCM.
        retireVideo(_videoOps, _videoCtx, _video, flush);
        _video = NULL;
    }
    _applied = 0;
    _flights = nil;
}

- (void)beginPictureTail {
    if (_hasAudio)
        atomic_store(&_protectTail, true);
}

// Return true once per interrupted live encoder generation. Only the
// serial relay queue may use the Rust owner, including for loss reports.
- (BOOL)interruptVideoForState:(uint64_t)expected {
    if (atomic_load(&_protectTail)) {
        // Preserve every preceding reference already queued, and stop
        // accepting pictures dependent on a broken one. Keep all AAC.
        if (expected == atomic_load(&_videoState))
            atomic_store(&_brokenTail, true);
        return NO;
    }
    if (_adaptive && _hasAudio)
        return !(expected & 1) &&
               atomic_compare_exchange_strong(&_videoState, &expected, expected + 1);
    if (!atomic_exchange(&_failed, true))
        dispatch_async(_queue, ^{
            [self close:NO];
        });
    return NO;
}

- (void)reportVideoLoss:(uint64_t)expected {
    if (_owner && !atomic_load(&_failed) && atomic_load(&_videoState) == expected + 1)
        _sink->offer(_owner, false, 0, NULL, 0, NULL, 0);
}

- (void)failVideoForState:(uint64_t)expected {
    if ([self interruptVideoForState:expected])
        dispatch_async(_queue, ^{
            [self reportVideoLoss:expected];
        });
}

- (void)failVideo {
    [self failVideoForState:atomic_load(&_videoState)];
}

- (BOOL)adoptOpeningEncoder:(VTCompressionSessionRef)encoder {
    if (_video || atomic_load(&_finishing) || atomic_load(&_failed))
        return NO;
    if (!encoder || !(_flights = [SFFlightGroup new])) {
        [self failVideo];
        return NO;
    }
    _video = encoder;
    return YES;
}

- (void)skipOpeningPictures:(NSUInteger)count {
    _skipped += count;
}

static void SFRungForBitrate(uint32_t bps, size_t *outW, size_t *outH, uint32_t *outFps) {
    if (bps >= 25000000) {
        *outW = 3840; *outH = 2160; *outFps = 60;
    } else if (bps >= 16000000) {
        *outW = 3840; *outH = 2160; *outFps = 30;
    } else if (bps >= 10000000) {
        *outW = 1920; *outH = 1080; *outFps = 60;
    } else if (bps >= 6000000) {
        *outW = 1920; *outH = 1080; *outFps = 30;
    } else if (bps >= 4000000) {
        *outW = 1280; *outH = 720; *outFps = 30;
    } else if (bps >= 3000000) {
        *outW = 960; *outH = 540; *outFps = 30;
    } else if (bps >= 2000000) {
        *outW = 800; *outH = 450; *outFps = 30;
    } else if (bps >= 1250000) {
        *outW = 854; *outH = 480; *outFps = 30;
    } else if (bps >= 800000) {
        *outW = 640; *outH = 360; *outFps = 30;
    } else {
        *outW = 640; *outH = 360; *outFps = 15;
    }
}

// Noisy footage can overshoot even the hardware rate limits. Reduce the
// spatial detail of only the uplink picture. Preserve the coded dimensions,
// cadence, SPS/PPS and timestamps throughout the same live connection.
- (CVPixelBufferRef)streamPicture:(CVPixelBufferRef)pixel CF_RETURNS_RETAINED {
    if (!pixel)
        return NULL;
    SFVideoProfile target = [self effectiveEncoderProfile];
    size_t dstW = target.width;
    size_t dstH = target.height;
    size_t srcW = CVPixelBufferGetWidth(pixel);
    size_t srcH = CVPixelBufferGetHeight(pixel);
    OSType srcFmt = CVPixelBufferGetPixelFormatType(pixel);
    uint32_t srcColour = SFDetectColourSpace(pixel);

    size_t rungW = dstW, rungH = dstH;
    uint32_t rungFps = 30;
    SFRungForBitrate(_applied, &rungW, &rungH, &rungFps);
    BOOL fullRes = (_applied >= SFDefaultBitrateForProfile(target) && rungW >= dstW &&
                    rungH >= dstH);

    if (fullRes && srcW == dstW && srcH == dstH && srcColour == SFColourRec709 &&
        (srcFmt == kCVPixelFormatType_32BGRA ||
         srcFmt == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange ||
         srcFmt == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange))
        return CVPixelBufferRetain(pixel);

    if (fullRes)
        return SFConvertPixelBuffer(&_scaler, pixel, dstW, dstH,
                                    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                                    SFColourRec709);

    size_t ratioW = _applied >= 3000000   ? ((dstW * 3 / 4) & ~(size_t)1)
                    : _applied >= 2000000 ? ((dstW * 5 / 8) & ~(size_t)1)
                    : _applied >= 1250000 ? ((dstW / 2) & ~(size_t)1)
                                          : ((dstW * 3 / 8) & ~(size_t)1);
    size_t smallW = MAX((size_t)240, MIN(ratioW, rungW));
    size_t smallH = MAX((size_t)136, MIN((smallW * dstH / dstW) & ~(size_t)1, rungH));

    if (!CVPixelBufferIsPlanar(pixel) && srcW == dstW && srcH == dstH &&
        srcFmt == kCVPixelFormatType_32BGRA && srcColour == SFColourRec709) {
        size_t needScratch = dstW * dstH * 4;
        if (!_pool || _poolWidth != dstW || _poolHeight != dstH) {
            if (_pool) {
                CVPixelBufferPoolRelease(_pool);
                _pool = NULL;
            }
            NSDictionary *attributes = @{
                (NSString *)kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_32BGRA),
                (NSString *)kCVPixelBufferWidthKey : @(dstW),
                (NSString *)kCVPixelBufferHeightKey : @(dstH),
                (NSString *)kCVPixelBufferIOSurfacePropertiesKey : @{}
            };
            if (CVPixelBufferPoolCreate(NULL, NULL, (__bridge CFDictionaryRef)attributes, &_pool))
                return NULL;
            _poolWidth = dstW;
            _poolHeight = dstH;
        }
        if (!_scratch || _scratch.length < needScratch)
            _scratch = [NSMutableData dataWithLength:needScratch];
        CVPixelBufferRef out = NULL;
        if (!_scratch || CVPixelBufferPoolCreatePixelBuffer(NULL, _pool, &out))
            return NULL;
        BOOL ok = NO;
        if (!CVPixelBufferLockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly)) {
            if (!CVPixelBufferLockBaseAddress(out, 0)) {
                void *srcBase = CVPixelBufferGetBaseAddress(pixel);
                void *dstBase = CVPixelBufferGetBaseAddress(out);
                size_t srcStride = CVPixelBufferGetBytesPerRow(pixel);
                size_t dstStride = CVPixelBufferGetBytesPerRow(out);
                const size_t rowBytes = dstW * 4;
                if (srcBase && dstBase && srcStride >= rowBytes && dstStride >= rowBytes &&
                    _scratch.mutableBytes) {
                    vImage_Buffer src = {srcBase, (vImagePixelCount)dstH, (vImagePixelCount)dstW,
                                         srcStride};
                    vImage_Buffer small = {_scratch.mutableBytes, (vImagePixelCount)smallH,
                                           (vImagePixelCount)smallW, smallW * 4};
                    vImage_Buffer dst = {dstBase, (vImagePixelCount)dstH, (vImagePixelCount)dstW,
                                         dstStride};
                    ok = !vImageScale_ARGB8888(&src, &small, NULL, kvImageNoFlags) &&
                         !vImageScale_ARGB8888(&small, &dst, NULL, kvImageNoFlags);
                }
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

    CVPixelBufferRef smallBuf = SFConvertPixelBuffer(&_scaler, pixel, smallW, smallH,
                                                     kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                                                     SFColourRec709);
    if (!smallBuf)
        return NULL;
    CVPixelBufferRef outBuf = SFConvertPixelBuffer(&_scaler, smallBuf, dstW, dstH,
                                                   kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                                                   SFColourRec709);
    CVPixelBufferRelease(smallBuf);
    return outBuf;
}

// Only the capture queue adopts a generation. It never waits for creation.
// Even if a take ends with a hung job, cap outstanding retries process-wide.
- (BOOL)retryReady {
    SFRelayRetry *job = _retryJob;
    if (!job) {
        static dispatch_semaphore_t slots;
        static dispatch_once_t once;
        dispatch_once(&once, ^{ slots = dispatch_semaphore_create(2); });
        if (dispatch_semaphore_wait(slots, DISPATCH_TIME_NOW))
            return NO;
        job = _retryJob = [SFRelayRetry new];
        job->ops = _videoOps;
        job->context = (__bridge id)_videoCtx;
        job->work = dispatch_group_create();
        SFVideoProfile retryProfile = [self effectiveEncoderProfile];
        uint32_t retryRate = _initialBitrate ? _initialBitrate : SFVideoRate;
        BOOL hevcPref = _preferHevc;
        BOOL useDefault = (_videoOps == &SFDefaultVideoOps);
        dispatch_group_async(job->work, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
            @autoreleasepool {
                job->encoder = useDefault
                                   ? SFEncoderForProfile(retryProfile, retryRate, hevcPref)
                                   : job->ops->create((__bridge void *)job->context);
                dispatch_semaphore_signal(slots);
            }
        });
        return NO;
    }
    if (dispatch_group_wait(job->work, DISPATCH_TIME_NOW))
        return NO;
    _retryJob = nil;
    _retryVideo = kCMTimeInvalid;
    if (![self adoptOpeningEncoder:job->encoder])
        return NO;
    job->encoder = NULL;
    return YES;
}

- (void)video:(CVPixelBufferRef)pixel time:(CMTime)pts duration:(CMTime)duration origin:(CMTime)origin {
    if (atomic_load(&_failed) || atomic_load(&_finishing))
        return;
    if (!pixel || !CMTIME_IS_NUMERIC(pts) || !CMTIME_IS_NUMERIC(origin))
        return;
    CMTime elapsed = CMTimeSubtract(pts, origin);
    if (!CMTIME_IS_NUMERIC(elapsed) || CMTimeCompare(elapsed, kCMTimeZero) < 0)
        return;
    CMTime scaled = CMTimeConvertScale(elapsed, 1000, kCMTimeRoundingMethod_Default);
    if (!CMTIME_IS_NUMERIC(scaled) || scaled.value < 0)
        return;
    if (!_injected && getenv("STUDIO_TEST_RELAY_FAULT") && getenv("STUDIO_STRESS_PATTERN") &&
        CMTimeGetSeconds(elapsed) >= 46.) {
        _injected = YES;
        [self failVideo];
    }
    // Some service interruptions leave no callback and no synchronous error.
    // Allow ordinary congestion to clear. If all slots remain occupied for a
    // second of new pictures, retire this generation and keep the AAC path.
    BOOL full = _flights && atomic_load(&_flights->_pending) >= 8;
    if (full && _hasSubmittedVideo &&
        CMTimeCompare(CMTimeSubtract(pts, _lastVideoInputPts), CMTimeMake(1, 1)) >= 0)
        [self failVideo];
    // Reset the encoder on its owning queue, never inside a VT completion.
    // Suppress the broken GOP including its late callbacks. A fresh encoder
    // must open on an IDR. Repeated failures are rate limited on the media clock.
    uint64_t state = atomic_load(&_videoState);
    if (state & 1) {
        if (!CMTIME_IS_NUMERIC(_retryVideo)) {
            [self endVideo:NO];
            _retryVideo = CMTimeAdd(pts, CMTimeMake(2, 1));
        }
        if (CMTimeCompare(pts, _retryVideo) < 0 || ![self retryReady]) {
            _skipped++;
            return;
        }
        atomic_store(&_keyframe, true);
        // Only the owning queue resumes from the interrupted (odd) state.
        state = atomic_fetch_add(&_videoState, 1) + 1;
    }
    if (_sink == &SFDefaultSink && _preferHevc && _owner && studio_stream_wants_h264(_owner)) {
        _preferHevc = NO;
        [self endVideo:NO];
        atomic_store(&_keyframe, true);
    }
    int64_t expectedMs = SFRelayPictureSlot(scaled.value, _hasAudio, _hasSubmittedVideo,
                                            _lastVideoInputMs);
    SFVideoProfile targetProfile = [self effectiveEncoderProfile];
    uint32_t requested = atomic_load(&_requested);
    uint32_t effFps = targetProfile.fpsNum / MAX((uint32_t)1, targetProfile.fpsDen);
    if (_adaptive && requested > 0) {
        size_t dummyW = 0, dummyH = 0;
        uint32_t rungFps = effFps;
        SFRungForBitrate(requested, &dummyW, &dummyH, &rungFps);
        if (rungFps < effFps)
            effFps = rungFps;
    }
    int64_t minStepMs = (int64_t)llround(1000.0 / (double)MAX((uint32_t)1, effFps));
    double inDurMs = CMTIME_IS_NUMERIC(duration) ? CMTimeGetSeconds(duration) * 1000.0 : 0.0;
    // Decoupled fps down-conversion (e.g. 60 fps -> 30 fps or 30 fps -> 15 fps)
    // omits intermediate frames cleanly without reporting skips.
    if (_hasSubmittedVideo && minStepMs >= 30 && inDurMs > 0.0 &&
        inDurMs < (double)minStepMs * 0.8 && scaled.value >= _lastVideoInputMs &&
        (scaled.value - _lastVideoInputMs) < (minStepMs - 5))
        return;
    // Only skip raw pictures. Discarding an encoded reference frame
    // could leave viewers unable to decode the pictures that follow it.
    if ((_hasSubmittedVideo &&
         (CMTimeCompare(pts, _lastVideoInputPts) <= 0 || expectedMs <= _lastVideoInputMs)) ||
        full || _simulateBusy) {
        _skipped++;
        return;
    }
    // Rehearsal normally shares the movie encoder. It can need its
    // own encoder for the first time halfway through a take.
    if (!_video && _hasAudio && !_adaptive) {
        if (![self retryReady]) {
            _skipped++;
            return;
        }
        atomic_store(&_keyframe, true);
    }
    if (!_video) {
        _flights = [SFFlightGroup new];
        if (_flights) {
            uint32_t initRate = _initialBitrate ? _initialBitrate : SFVideoRate;
            _video = (_videoOps == &SFDefaultVideoOps)
                         ? SFEncoderForProfile([self effectiveEncoderProfile], initRate, _preferHevc)
                         : _videoOps->create(_videoCtx);
        }
    }
    if (!_video) {
        [self failVideoForState:state];
        return;
    }
    // A rehearsal taking over a failed movie encoder must keep the same
    // SFEncoder settings and picture, even if a lower budget was requested.
    if (_adaptive && _applied != requested) {
        // Request a one-second limit with headroom for keyframes.
        NSDictionary *settings = @{
            (__bridge NSString *)kVTCompressionPropertyKey_AverageBitRate : @(requested),
            (__bridge NSString *)
            kVTCompressionPropertyKey_DataRateLimits : @[ @((uint64_t)requested * 3 / 16), @1 ]
        };
        if (_videoOps->setProperties(_videoCtx, _video, (__bridge CFDictionaryRef)settings)) {
            [self failVideoForState:state];
            return;
        }
        _applied = requested;
    }
    CVPixelBufferRef source = _adaptive ? [self streamPicture:pixel] : CVPixelBufferRetain(pixel);
    if (!source) {
        [self failVideoForState:state];
        return;
    }
    SFFlightToken *flight = [[SFFlightToken alloc] init];
    if (!flight) {
        CVPixelBufferRelease(source);
        [self failVideoForState:state];
        return;
    }
    NSDictionary *options = atomic_exchange(&_keyframe, false)
                                ? @{(__bridge NSString *)kVTEncodeFrameOptionKey_ForceKeyFrame : @YES}
                                : nil;
    SFFlightGroup *group = _flights;
    __weak SFRelay *owner = self;
    atomic_fetch_add(&group->_pending, 1);
    OSStatus result = _videoOps->encode(
        _videoCtx, _video, source, pts, duration, (__bridge CFDictionaryRef)options,
        ^(OSStatus code, VTEncodeInfoFlags flags, CMSampleBufferRef sample) {
            if (atomic_exchange(&flight->_done, true))
                return;
            SFRelay *self = owner;
            if (self && state == atomic_load(&self->_videoState) && !atomic_load(&self->_finished) &&
                !atomic_load(&self->_brokenTail)) {
                if (code || !sample || (flags & kVTEncodeInfo_FrameDropped)) {
                    [self failVideoForState:state];
                } else {
                    [self offer:sample audio:NO origin:origin videoState:state];
                }
            }
            // Count the callback until its offer has joined the serial
            // relay queue. Only this generation can trigger its own seal.
            if (atomic_fetch_sub(&group->_pending, 1) == 1 && self && atomic_load(&group->_retiring))
                dispatch_async(self->_queue, ^{ [self seal]; });
        });
    CVPixelBufferRelease(source);
    if (result) {
        if (!atomic_exchange(&flight->_done, true))
            atomic_fetch_sub(&group->_pending, 1);
        [self failVideoForState:state];
        return;
    }
    _hasSubmittedVideo = YES;
    _lastVideoInputPts = pts;
    _lastVideoInputMs = expectedMs;
}

- (void)offer:(CMSampleBufferRef)sample audio:(BOOL)audio origin:(CMTime)origin {
    if (atomic_load(&_finishing))
        return;
    [self offer:sample audio:audio origin:origin videoState:atomic_load(&_videoState)];
}

// Keep both reservations until the worker releases the actual buffer. Use
// its byte length so invalid sample counts cannot evade the memory limit.
- (unsigned int)reserveAudio:(CMSampleBufferRef)sample {
    CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sample);
    size_t bytes = block ? CMBlockBufferGetDataLength(block) : 0;
    if (!bytes || bytes > SFMaxAudioBlockBytes || bytes % 8)
        return 0;
    if (dispatch_semaphore_wait(_audioSlots, DISPATCH_TIME_NOW)) {
        atomic_store(&_audioOverflow, true);
        return 0;
    }
    unsigned int frames = (unsigned int)(bytes / 8);
    if (atomic_fetch_add(&_queuedAudioFrames, frames) > SFMaxQueuedAudioFrames - frames) {
        atomic_store(&_audioOverflow, true);
        atomic_fetch_sub(&_queuedAudioFrames, frames);
        dispatch_semaphore_signal(_audioSlots);
        return 0;
    }
    return frames;
}

- (void)offer:(CMSampleBufferRef)sample
        audio:(BOOL)audio
       origin:(CMTime)origin
   videoState:(uint64_t)videoState {
    if (!sample || atomic_load(&_failed) || atomic_load(&_finished))
        return;
    if (!audio && ((videoState & 1) || videoState != atomic_load(&_videoState) ||
                   atomic_load(&_brokenTail)))
        return;
    dispatch_semaphore_t slots = audio ? _audioSlots : _videoSlots;
    unsigned int reserved = audio ? [self reserveAudio:sample] : 0;
    if (audio ? !reserved : dispatch_semaphore_wait(slots, DISPATCH_TIME_NOW)) {
        if (!audio) {
            [self failVideoForState:videoState];
            return;
        }
        atomic_store(&_failed, true);
        dispatch_async(_queue, ^{
            [self close:NO];
        });
        return;
    }
    CFRetain(sample);
    dispatch_async(_queue, ^{
        BOOL reported = NO;
        if (self->_owner && !atomic_load(&self->_failed) &&
            (audio || (!self->_discardTail && videoState == atomic_load(&self->_videoState))) &&
            ![self forward:sample audio:audio origin:origin reported:&reported]) {
            if (!audio) {
                // Already on the owner queue. Tell the publisher before the
                // next AAC, unless the rejected lengths have done so.
                if ([self interruptVideoForState:videoState] && !reported)
                    [self reportVideoLoss:videoState];
                // A rejected reference invalidates even followers already
                // admitted to this serial queue. Audio is independent.
                self->_discardTail = atomic_load(&self->_brokenTail);
            } else {
                atomic_store(&self->_failed, true);
                [self close:NO];
            }
        }
        if (self->_owner && self->_sink->requestKeyframe(self->_owner))
            atomic_store(&self->_keyframe, true);
        CFRelease(sample);
        if (reserved)
            atomic_fetch_sub(&self->_queuedAudioFrames, reserved);
        dispatch_semaphore_signal(slots);
    });
}

- (void)close:(BOOL)complete {
    if (_aac) {
        AudioConverterDispose(_aac);
        _aac = NULL;
    }
    _source.input = NULL;
    _source.frames = 0;
    _source.finish = false;
    _audioFinished = YES;
    if (_owner) {
        if (complete && _hashing && _packetCount) {
            uint8_t digest[CC_SHA256_DIGEST_LENGTH];
            if (CC_SHA256_Final(digest, &_packetHashes))
                studio_encoded_audio(_owner, digest, _packetCount, _first, _inputFrames, _leading,
                                     _lastEmittedAudioEnd - _inputFrames);
        }
        _sink->end(_owner, complete, atomic_load(&_audioOverflow));
        _owner = NULL;
    }
}

- (void)finishAudio:(BOOL)clean {
    if (_owner) {
        BOOL ok = clean && !atomic_load(&_failed) &&
                  (!_aac || [self encode:NULL frames:0 time:0]);
        [self close:ok];
    }
}

// Serial relay queue only. Seal the sound before encoder teardown, which
// can itself block inside VideoToolbox. The watchdog and callback can race.
- (void)seal {
    if (atomic_exchange(&_finished, true))
        return;
    BOOL pending = _flights && atomic_load(&_flights->_pending);
    BOOL healthy = !pending && !(atomic_load(&_videoState) & 1) && !atomic_load(&_brokenTail);
    [self finishAudio:_hasAudio || healthy];
    _retryJob = nil;
    [self endVideo:_flushDrained && healthy && !atomic_load(&_failed)];
    if (_testDrain)
        dispatch_group_leave(_testDrain);
}

// At Stop even a single missing callback can stall CompleteFrames. Allow
// bounded delivery of already submitted pictures, then seal the sender
// before touching VideoToolbox. No new input can join the queue.
- (void)finish:(BOOL)clean lowSpace:(BOOL)lowSpace {
    if (atomic_exchange(&_finishing, true))
        return;
    if (_testDrain)
        dispatch_group_enter(_testDrain);
    if (clean)
        [self beginPictureTail];
    else
        atomic_store(&_failed, true);
    _flushDrained = clean && !lowSpace;
    SFFlightGroup *group = _flights;
    if (group && !atomic_load(&_failed) && !(atomic_load(&_videoState) & 1)) {
        atomic_store(&group->_retiring, true);
        if (atomic_load(&group->_pending)) {
            dispatch_after(dispatch_time(DISPATCH_TIME_NOW, SFRehearsalGrace), _queue, ^{
                [self seal];
            });
            return;
        }
    }
    dispatch_async(_queue, ^{ [self seal]; });
}

- (void)finishForLowSpace {
    [self finish:YES lowSpace:YES];
}

- (void)finish:(BOOL)clean {
    [self finish:clean lowSpace:NO];
}

- (void)drainQueueForTest {
    if (_testDrain) {
        long pending = dispatch_group_wait(_testDrain, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
        NSCAssert(!pending, @"Timed out waiting for the relay to seal");
    }
    dispatch_sync(_queue, ^{});
}

- (BOOL)waitForRetryForTest {
    return _retryJob && !dispatch_group_wait(_retryJob->work,
                                             dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
}

- (void)pauseQueueForTest:(BOOL)paused {
    if (paused)
        dispatch_suspend(_queue);
    else
        dispatch_resume(_queue);
}

- (unsigned int)queuedAudioFramesForTest {
    return atomic_load(&_queuedAudioFrames);
}

- (int64_t)acceptedAudioFramesForTest {
    return _inputFrames;
}

- (unsigned int)inFlightForTest {
    return _flights ? atomic_load(&_flights->_pending) : 0;
}

- (BOOL)hasAudioConverterForTest {
    return _aac != NULL;
}

- (BOOL)hasOwnerForTest {
    return _owner != NULL;
}

- (BOOL)hasDanglingSourceForTest {
    return _source.input != NULL || _source.frames != 0;
}

- (int64_t)lastEmittedAudioEndForTest {
    return _lastEmittedAudioEnd;
}

- (BOOL)videoInterruptedForTest {
    return (atomic_load(&_videoState) & 1) != 0;
}

- (uint32_t)appliedBitrateForTest {
    return _applied;
}

- (void)setTestAudioBitrate:(UInt32)rate {
    _testAudioBitrate = rate;
}

- (void)failVideoForTest {
    [self failVideo];
}
@end

// Self-contained native regression tests. Never touch capture devices or the network.
@interface SFTestSinkState : NSObject
@property(nonatomic) uint32_t nextTarget;
@property(nonatomic) BOOL failNextAudioOffer;
@property(nonatomic) BOOL failNextVideoOffer;
@property(nonatomic) BOOL requestKeyframeNext;
@property(nonatomic) NSUInteger videoCount;
@property(nonatomic) NSUInteger oversizedPictures;
@property(nonatomic) NSUInteger pictureLosses;
@property(nonatomic) NSUInteger audioCount;
@property(nonatomic) NSUInteger endCount;
@property(nonatomic) BOOL endComplete;
@property(nonatomic) BOOL audioOverflow;
@property(nonatomic) BOOL sawOfferAfterEnd;
@property(nonatomic) BOOL firstVideoHadConfig;
@property(nonatomic) size_t lastVideoConfigSize;
@property(nonatomic) int64_t firstAudioMs;
@property(nonatomic) int64_t lastAudioMs;
@property(nonatomic) BOOL audioMonotonic;
@property(nonatomic) BOOL audioStepsValid;
@property(nonatomic) BOOL videoMonotonic;
@property(nonatomic) int64_t lastVideoMs;
@property(nonatomic, strong) NSMutableArray<NSNumber *> *videoTimestamps;
@property(nonatomic, strong) NSMutableArray<NSNumber *> *audioTimestamps;
@end

@implementation SFTestSinkState
- (instancetype)init {
    if (!(self = [super init]))
        return nil;
    _nextTarget = SFVideoRate;
    _firstAudioMs = -1;
    _lastAudioMs = -1;
    _lastVideoMs = -1;
    _audioMonotonic = YES;
    _audioStepsValid = YES;
    _videoMonotonic = YES;
    _videoTimestamps = [NSMutableArray array];
    _audioTimestamps = [NSMutableArray array];
    return self;
}
@end

static uint32_t testSinkOffer(void *owner, bool audio, int64_t ms, const void *data, size_t size,
                              const void *config, size_t configSize) {
    SFTestSinkState *state = (__bridge SFTestSinkState *)owner;
    if (!audio && !data && !config && !size && !configSize) {
        if (state.endCount)
            state.sawOfferAfterEnd = YES;
        state.pictureLosses++;
        return 0;
    }
    if (!audio && !data && !config &&
        (size > SFMaxVideoPacketBytes || configSize > SFMaxConfigBytes)) {
        state.oversizedPictures++;
        return 0;
    }
    if (!state || !data || !size || ms < 0)
        return 0;
    if (state.endCount > 0) {
        state.sawOfferAfterEnd = YES;
        return 0;
    }
    if (audio) {
        if (state.failNextAudioOffer) {
            state.failNextAudioOffer = NO;
            return 0;
        }
        if (state.audioCount == 0) {
            state.firstAudioMs = ms;
        } else {
            if (ms <= state.lastAudioMs)
                state.audioMonotonic = NO;
            int64_t step = ms - state.lastAudioMs;
            if (step < 21 || step > 22)
                state.audioStepsValid = NO;
        }
        state.lastAudioMs = ms;
        state.audioCount++;
        [state.audioTimestamps addObject:@(ms)];
    } else {
        if (state.failNextVideoOffer) {
            state.failNextVideoOffer = NO;
            return 0;
        }
        if (state.videoCount == 0)
            state.firstVideoHadConfig = (config != NULL && configSize > 0);
        else if (ms <= state.lastVideoMs)
            state.videoMonotonic = NO;
        state.lastVideoMs = ms;
        state.lastVideoConfigSize = configSize;
        state.videoCount++;
        [state.videoTimestamps addObject:@(ms)];
    }
    return state.nextTarget;
}

static bool testSinkRequestKeyframe(const void *owner) {
    SFTestSinkState *state = (__bridge SFTestSinkState *)owner;
    if (!state || !state.requestKeyframeNext)
        return false;
    state.requestKeyframeNext = NO;
    return true;
}

static void testSinkEnd(void *owner, bool complete, bool audioOverflow) {
    SFTestSinkState *state = (__bridge_transfer SFTestSinkState *)owner;
    if (!state)
        return;
    state.endCount++;
    state.endComplete = complete;
    state.audioOverflow = audioOverflow;
}

static const SFRelaySink SFTestSink = {
    .offer = testSinkOffer,
    .requestKeyframe = testSinkRequestKeyframe,
    .end = testSinkEnd,
};

static CMSampleBufferRef makeTestVideo(CMTime pts, BOOL sync, size_t payloadSize,
                                        NSData *config) CF_RETURNS_RETAINED {
    static const uint8_t kTestAvcC[] = {
        0x01, 0x64, 0x00, 0x1f, 0xff, 0xe1, 0x00, 0x04, 0x67, 0x64, 0x00, 0x1f,
        0x01, 0x00, 0x02, 0x68, 0xee
    };
    NSDictionary *ext = @{
        (__bridge NSString *)kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms : @{
            @"avcC" : config ?: [NSData dataWithBytes:kTestAvcC length:sizeof(kTestAvcC)]
        }
    };
    CMVideoFormatDescriptionRef format = NULL;
    if (CMVideoFormatDescriptionCreate(kCFAllocatorDefault, kCMVideoCodecType_H264, SFWidth,
                                       SFHeight, (__bridge CFDictionaryRef)ext, &format) != noErr)
        return NULL;
    CMBlockBufferRef block = NULL;
    if (CMBlockBufferCreateWithMemoryBlock(kCFAllocatorDefault, NULL, payloadSize,
                                           kCFAllocatorDefault, NULL, 0, payloadSize,
                                           kCMBlockBufferAssureMemoryNowFlag, &block) != noErr) {
        CFRelease(format);
        return NULL;
    }
    uint8_t nal[5] = {0, 0, 0, 1, sync ? 0x65 : 0x41};
    if (payloadSize >= sizeof(nal) &&
        CMBlockBufferReplaceDataBytes(nal, block, 0, sizeof(nal)) != noErr) {
        CFRelease(block);
        CFRelease(format);
        return NULL;
    }
    CMSampleTimingInfo timing = {
        .duration = CMTimeMake(1, 30),
        .presentationTimeStamp = pts,
        .decodeTimeStamp = kCMTimeInvalid
    };
    size_t sampleSize = payloadSize;
    CMSampleBufferRef sample = NULL;
    OSStatus status = CMSampleBufferCreateReady(kCFAllocatorDefault, block, format, 1, 1, &timing,
                                                1, &sampleSize, &sample);
    CFRelease(block);
    CFRelease(format);
    if (status != noErr || !sample) {
        if (sample)
            CFRelease(sample);
        return NULL;
    }
    if (!sync) {
        CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sample, true);
        if (!attachments || CFArrayGetCount(attachments) < 1) {
            CFRelease(sample);
            return NULL;
        }
        CFMutableDictionaryRef dict =
            (CFMutableDictionaryRef)CFArrayGetValueAtIndex(attachments, 0);
        CFDictionarySetValue(dict, kCMSampleAttachmentKey_NotSync, kCFBooleanTrue);
    }
    return sample;
}

static CMSampleBufferRef makeTestH264Sample(CMTime pts, BOOL sync,
                                            size_t payloadSize) CF_RETURNS_RETAINED {
    return makeTestVideo(pts, sync, payloadSize, nil);
}

static CMSampleBufferRef makeTestAudioSample(double sampleRate, UInt32 channels, UInt32 frames,
                                             CMTime pts) CF_RETURNS_RETAINED {
    UInt32 bytesPerFrame = channels * 4;
    AudioStreamBasicDescription stream = {
        .mSampleRate = sampleRate,
        .mFormatID = kAudioFormatLinearPCM,
        .mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
        .mBytesPerPacket = bytesPerFrame,
        .mFramesPerPacket = 1,
        .mBytesPerFrame = bytesPerFrame,
        .mChannelsPerFrame = channels,
        .mBitsPerChannel = 32
    };
    size_t bytes = (size_t)frames * bytesPerFrame;
    NSMutableData *pcm = [NSMutableData dataWithLength:bytes];
    if (!pcm)
        return NULL;
    float *samples = pcm.mutableBytes;
    for (UInt32 i = 0; i < frames; i++) {
        double t = (double)i / sampleRate;
        float v = (float)(0.1 * sin(2.0 * M_PI * 440.0 * t));
        for (UInt32 c = 0; c < channels; c++)
            samples[i * channels + c] = v;
    }
    CMAudioFormatDescriptionRef format = NULL;
    CMBlockBufferRef block = NULL;
    CMSampleBufferRef sample = NULL;
    if (CMAudioFormatDescriptionCreate(NULL, &stream, 0, NULL, 0, NULL, NULL, &format))
        return NULL;
    if (!CMBlockBufferCreateWithMemoryBlock(NULL, NULL, bytes, NULL, NULL, 0, bytes, 0, &block)) {
        if (!CMBlockBufferReplaceDataBytes(pcm.bytes, block, 0, bytes))
            CMAudioSampleBufferCreateReadyWithPacketDescriptions(
                NULL, block, format, (CMItemCount)frames, pts, NULL, &sample);
        CFRelease(block);
    }
    CFRelease(format);
    return sample;
}

typedef NS_ENUM(NSInteger, SFFakeEncodeMode) {
    SFFakeEncodeEmitSync = 0,
    SFFakeEncodeSyncError = 1,
    SFFakeEncodeCallbackAndSyncError = 2,
    SFFakeEncodeDropCallback = 3,
    SFFakeEncodeHoldHandler = 4,
};

@interface SFFakeVideoState : NSObject
@property(nonatomic, strong) dispatch_semaphore_t createStarted;
@property(nonatomic, strong) dispatch_semaphore_t allowCreate;
@property(nonatomic, strong) dispatch_semaphore_t released;
@property(nonatomic) BOOL timedOut;
@property(nonatomic) NSUInteger createCount;
@property(nonatomic) NSUInteger setPropertiesCount;
@property(nonatomic) NSUInteger encodeCount;
@property(nonatomic) NSUInteger completeCount;
@property(nonatomic) NSUInteger invalidateCount;
@property(nonatomic) NSUInteger releaseCount;
@property(nonatomic) uint32_t lastBitrate;
@property(nonatomic) BOOL lastForcedKeyframe;
@property(nonatomic) BOOL nextFrameSync;
@property(nonatomic) size_t expectedWidth;
@property(nonatomic) size_t expectedHeight;
@property(nonatomic) OSStatus nextCompleteStatus;
@property(nonatomic) SFFakeEncodeMode mode;
@property(nonatomic, strong) NSMutableArray<VTCompressionOutputHandler> *heldHandlers;
@end

@implementation SFFakeVideoState
- (instancetype)init {
    if (!(self = [super init]))
        return nil;
    _nextFrameSync = YES;
    _heldHandlers = [NSMutableArray array];
    return self;
}
@end

static VTCompressionSessionRef fakeVideoCreate(void *ctx) {
    SFFakeVideoState *state = (__bridge SFFakeVideoState *)ctx;
    state.createCount++;
    if (state.allowCreate) {
        dispatch_semaphore_signal(state.createStarted);
        state.timedOut = dispatch_semaphore_wait(state.allowCreate,
                                                 dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)) != 0;
    }
    return (VTCompressionSessionRef)(uintptr_t)state.createCount;
}

static OSStatus fakeVideoSetProperties(void *ctx, VTCompressionSessionRef session,
                                       CFDictionaryRef props) {
    SFFakeVideoState *state = (__bridge SFFakeVideoState *)ctx;
    if (!session || !props)
        return paramErr;
    state.setPropertiesCount++;
    NSDictionary *dict = (__bridge NSDictionary *)props;
    NSNumber *rate = dict[(__bridge NSString *)kVTCompressionPropertyKey_AverageBitRate];
    if (rate)
        state.lastBitrate = rate.unsignedIntValue;
    return noErr;
}

static OSStatus fakeVideoEncode(void *ctx, VTCompressionSessionRef session, CVPixelBufferRef image,
                                CMTime pts, CMTime duration, CFDictionaryRef options,
                                VTCompressionOutputHandler handler) {
    (void)duration;
    SFFakeVideoState *state = (__bridge SFFakeVideoState *)ctx;
    size_t wantW = state.expectedWidth ? state.expectedWidth : SFWidth;
    size_t wantH = state.expectedHeight ? state.expectedHeight : SFHeight;
    if (!session || !image || !handler || CVPixelBufferGetWidth(image) != wantW ||
        CVPixelBufferGetHeight(image) != wantH)
        return paramErr;
    state.encodeCount++;
    NSDictionary *opts = (__bridge NSDictionary *)options;
    state.lastForcedKeyframe =
        [opts[(__bridge NSString *)kVTEncodeFrameOptionKey_ForceKeyFrame] boolValue];
    switch (state.mode) {
        case SFFakeEncodeSyncError:
            return kVTVideoEncoderMalfunctionErr;
        case SFFakeEncodeCallbackAndSyncError:
            handler(kVTVideoEncoderMalfunctionErr, 0, NULL);
            return kVTVideoEncoderMalfunctionErr;
        case SFFakeEncodeDropCallback:
            return noErr;
        case SFFakeEncodeHoldHandler:
            [state.heldHandlers addObject:[handler copy]];
            return noErr;
        case SFFakeEncodeEmitSync: {
            BOOL sync = state.nextFrameSync || state.lastForcedKeyframe;
            CMSampleBufferRef sample = makeTestH264Sample(pts, sync, 64);
            if (!sample)
                return kVTVideoEncoderMalfunctionErr;
            handler(noErr, 0, sample);
            CFRelease(sample);
            return noErr;
        }
    }
    return paramErr;
}

static OSStatus fakeVideoComplete(void *ctx, VTCompressionSessionRef session) {
    SFFakeVideoState *state = (__bridge SFFakeVideoState *)ctx;
    if (!session)
        return paramErr;
    state.completeCount++;
    return state.nextCompleteStatus;
}

static void fakeVideoInvalidate(void *ctx, VTCompressionSessionRef session) {
    SFFakeVideoState *state = (__bridge SFFakeVideoState *)ctx;
    if (session)
        state.invalidateCount++;
}

static void fakeVideoRelease(void *ctx, VTCompressionSessionRef session) {
    SFFakeVideoState *state = (__bridge SFFakeVideoState *)ctx;
    if (session)
        state.releaseCount++;
    if (state.released)
        dispatch_semaphore_signal(state.released);
}

static const SFVideoOps SFFakeVideoOps = {
    .create = fakeVideoCreate,
    .setProperties = fakeVideoSetProperties,
    .encode = fakeVideoEncode,
    .complete = fakeVideoComplete,
    .invalidate = fakeVideoInvalidate,
    .release = fakeVideoRelease,
};

extern bool sf_movie_flight_selftest(void);
extern bool sf_movie_low_space_selftest(SFRelay *relay);

// Only synthetic clocks can jump through the whole holdoff in one call.
// Give the real worker a chance to return before advancing that clock.
static void testVideoAtFrame(SFRelay *relay, CVPixelBufferRef pixel, int64_t frame) {
    CMTime pts = CMTimeMake(frame, 30), duration = CMTimeMake(1, 30);
    [relay video:pixel time:pts duration:duration origin:kCMTimeZero];
    if ([relay waitForRetryForTest])
        [relay video:pixel time:pts duration:duration origin:kCMTimeZero];
}

static BOOL testBlockedOpeningRetry(CVPixelBufferRef pixel, BOOL adaptive) {
    SFTestSinkState *sink = [SFTestSinkState new];
    SFFakeVideoState *video = [SFFakeVideoState new];
    video.createStarted = dispatch_semaphore_create(0);
    video.allowCreate = dispatch_semaphore_create(0);
    video.released = dispatch_semaphore_create(0);
    SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                               sink:&SFTestSink videoOps:&SFFakeVideoOps
                                           videoCtx:(__bridge void *)video];
    relay.adaptive = adaptive;
    relay.hasAudio = YES;
    BOOL ok = !adaptive || ![relay adoptOpeningEncoder:NULL];
    CMTime duration = CMTimeMake(1, 30);
    [relay video:pixel time:kCMTimeZero duration:duration origin:kCMTimeZero];
    [relay video:pixel time:CMTimeMake(2, 1) duration:duration origin:kCMTimeZero];
    ok = ok && !dispatch_semaphore_wait(video.createStarted,
                                         dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC));
    // A blocked retry does not own capture, the AAC queue, or the take.
    for (int i = 0; ok && i < 15; ++i) {
        CMSampleBufferRef audio = SFPulse(i);
        if (!audio) {
            ok = NO;
            break;
        }
        [relay offer:audio audio:YES origin:kCMTimeZero];
        CFRelease(audio);
        [relay video:pixel time:CMTimeMake(i + 61, 30) duration:duration origin:kCMTimeZero];
    }
    [relay drainQueueForTest];
    ok = ok && relay.videoInterruptedForTest == adaptive && sink.audioCount && !sink.videoCount &&
         sink.pictureLosses == (adaptive ? 1 : 0);
    [relay finish:YES];
    [relay drainQueueForTest];
    dispatch_semaphore_signal(video.allowCreate);
    if (dispatch_semaphore_wait(video.released, dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC)))
        return NO;
    return ok && !video.timedOut && video.createCount == 1 && video.releaseCount == 1 &&
           sink.endComplete && sink.endCount == 1 && sink.audioStepsValid && !sink.sawOfferAfterEnd;
}

static BOOL testOpeningPictureLoss(CVPixelBufferRef pixel) {
    for (int scenario = 0; scenario < 5; ++scenario) {
        SFTestSinkState *sink = [SFTestSinkState new];
        SFFakeVideoState *video = [SFFakeVideoState new];
        SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                   sink:&SFTestSink videoOps:&SFFakeVideoOps
                                               videoCtx:(__bridge void *)video];
        relay.adaptive = YES;
        relay.hasAudio = YES;
        if (scenario == 0) {
            video.mode = SFFakeEncodeHoldHandler;
            testVideoAtFrame(relay, pixel, 0);
            if (video.heldHandlers.count != 1)
                return NO;
            video.heldHandlers[0](noErr, kVTEncodeInfo_FrameDropped, NULL);
            video.heldHandlers[0](kVTVideoEncoderMalfunctionErr, 0, NULL);
            [video.heldHandlers removeAllObjects];
        } else {
            NSData *config = nil;
            if (scenario == 2)
                config = [NSData data];
            else if (scenario == 3)
                config = [NSMutableData dataWithLength:SFMaxConfigBytes + 1];
            else if (scenario == 4)
                config = [NSData dataWithBytes:"bad" length:3];
            CMSampleBufferRef idr = makeTestVideo(kCMTimeZero, YES, 64, config);
            if (!idr)
                return NO;
            if (scenario == 1) {
                [relay pauseQueueForTest:YES];
                for (int i = 0; i < 17; ++i)
                    [relay offer:idr audio:NO origin:kCMTimeZero];
                [relay pauseQueueForTest:NO];
            } else {
                [relay offer:idr audio:NO origin:kCMTimeZero];
            }
            CFRelease(idr);
        }
        [relay drainQueueForTest];
        if (!relay.videoInterruptedForTest || sink.videoCount || sink.endCount ||
            sink.oversizedPictures != (scenario == 3) || sink.pictureLosses != (scenario != 3))
            return NO;
        for (int i = 0; i < 6; ++i) {
            CMSampleBufferRef audio = SFPulse(i);
            if (!audio)
                return NO;
            [relay offer:audio audio:YES origin:kCMTimeZero];
            CFRelease(audio);
        }
        [relay finish:YES];
        [relay drainQueueForTest];
        if (!sink.endComplete || sink.endCount != 1 || sink.sawOfferAfterEnd ||
            !sink.audioStepsValid || sink.firstAudioMs != 0 || sink.audioCount < 10 ||
            relay.acceptedAudioFramesForTest != 9600 || relay.lastEmittedAudioEndForTest < 9600)
            return NO;
    }
    return YES;
}

int sf_relay_sync_vt_error_recovery_selftest(void) {
    @autoreleasepool {
        if (!sf_movie_flight_selftest())
            return 22;
        CVPixelBufferRef pixel = SFPattern(0);
        if (!pixel)
            return 1;
        if (!testOpeningPictureLoss(pixel)) {
            CVPixelBufferRelease(pixel);
            return 24;
        }
        if (!testBlockedOpeningRetry(pixel, YES) || !testBlockedOpeningRetry(pixel, NO)) {
            CVPixelBufferRelease(pixel);
            return 23;
        }

        // Subtest A: 12 consecutive sync VT errors (> 8) must never leak _inFlight or wedge video.
        {
            SFTestSinkState *sink = [[SFTestSinkState alloc] init];
            SFFakeVideoState *video = [[SFFakeVideoState alloc] init];
            video.mode = SFFakeEncodeSyncError;
            SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                       sink:&SFTestSink
                                                   videoOps:&SFFakeVideoOps
                                                   videoCtx:(__bridge void *)video];
            relay.adaptive = YES;
            relay.hasAudio = YES;

            int64_t frame = 0;
            for (int err = 0; err < 12; err++) {
                testVideoAtFrame(relay, pixel, frame);
                if (relay.inFlightForTest != 0 || !relay.videoInterruptedForTest) {
                    CVPixelBufferRelease(pixel);
                    return 2;
                }
                // Next frame triggers endVideo and starts the 2-second retry holdoff.
                frame++;
                [relay video:pixel
                        time:CMTimeMake(frame, 30)
                    duration:CMTimeMake(1, 30)
                      origin:kCMTimeZero];
                if (relay.inFlightForTest != 0) {
                    CVPixelBufferRelease(pixel);
                    return 3;
                }
                // Advance past the 2-second media-clock retry window (60 frames at 30 fps).
                frame += 60;
            }
            if (video.encodeCount != 12 || video.createCount != 12 || video.releaseCount != 12) {
                CVPixelBufferRelease(pixel);
                return 4;
            }
            // Recovery on attempt 13 must succeed with a forced IDR and subsequent P-frames.
            video.mode = SFFakeEncodeEmitSync;
            video.nextFrameSync = NO;
            testVideoAtFrame(relay, pixel, frame);
            if (!video.lastForcedKeyframe || relay.inFlightForTest != 0) {
                CVPixelBufferRelease(pixel);
                return 5;
            }
            for (int i = 1; i <= 4; i++) {
                [relay video:pixel
                        time:CMTimeMake(frame + i, 30)
                    duration:CMTimeMake(1, 30)
                      origin:kCMTimeZero];
            }
            [relay finish:YES];
            [relay drainQueueForTest];
            if (sink.videoCount != 5 || !sink.firstVideoHadConfig || !sink.videoMonotonic ||
                sink.endCount != 1 || !sink.endComplete || video.releaseCount != video.createCount ||
                video.invalidateCount != video.createCount) {
                CVPixelBufferRelease(pixel);
                return 6;
            }
        }

        // Subtest B: Sync error where VT also invoked output handler must not underflow _inFlight.
        {
            SFTestSinkState *sink = [[SFTestSinkState alloc] init];
            SFFakeVideoState *video = [[SFFakeVideoState alloc] init];
            video.mode = SFFakeEncodeCallbackAndSyncError;
            SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                       sink:&SFTestSink
                                                   videoOps:&SFFakeVideoOps
                                                   videoCtx:(__bridge void *)video];
            relay.adaptive = YES;
            relay.hasAudio = YES;

            [relay video:pixel
                    time:CMTimeMake(0, 30)
                duration:CMTimeMake(1, 30)
                  origin:kCMTimeZero];
            [relay drainQueueForTest];
            if (relay.inFlightForTest != 0 || !relay.videoInterruptedForTest ||
                sink.pictureLosses != 1) {
                CVPixelBufferRelease(pixel);
                return 7;
            }
            [relay video:pixel
                    time:CMTimeMake(1, 30)
                duration:CMTimeMake(1, 30)
                  origin:kCMTimeZero];
            video.mode = SFFakeEncodeEmitSync;
            testVideoAtFrame(relay, pixel, 61);
            [relay finish:YES];
            [relay drainQueueForTest];
            if (sink.videoCount != 1 || relay.inFlightForTest != 0 || sink.endCount != 1 ||
                sink.pictureLosses != 1 ||
                !sink.endComplete) {
                CVPixelBufferRelease(pixel);
                return 8;
            }
        }

        // Subtest C: Never flush eight lost callbacks whilst retiring a stuck encoder.
        {
            SFTestSinkState *sink = [[SFTestSinkState alloc] init];
            SFFakeVideoState *video = [[SFFakeVideoState alloc] init];
            video.mode = SFFakeEncodeDropCallback;
            SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                       sink:&SFTestSink
                                                   videoOps:&SFFakeVideoOps
                                                   videoCtx:(__bridge void *)video];
            relay.adaptive = YES;
            relay.hasAudio = YES;

            for (int i = 0; i < 8; i++) {
                [relay video:pixel
                        time:CMTimeMake(i, 30)
                    duration:CMTimeMake(1, 30)
                      origin:kCMTimeZero];
            }
            if (relay.inFlightForTest != 8 || video.encodeCount != 8) {
                CVPixelBufferRelease(pixel);
                return 9;
            }
            // Frame 8 hits the in-flight ceiling and is skipped cleanly.
            [relay video:pixel
                    time:CMTimeMake(8, 30)
                duration:CMTimeMake(1, 30)
                  origin:kCMTimeZero];
            if (relay.skipped != 1 || video.encodeCount != 8) {
                CVPixelBufferRelease(pixel);
                return 10;
            }
            // No error callback. The watchdog must wait one second from the
            // eighth submission at frame 7, then reset without manual help.
            [relay video:pixel
                    time:CMTimeMake(36, 30)
                duration:CMTimeMake(1, 30)
                  origin:kCMTimeZero];
            if (relay.inFlightForTest != 8 || relay.videoInterruptedForTest) {
                CVPixelBufferRelease(pixel);
                return 18;
            }
            video.nextCompleteStatus = kVTVideoEncoderMalfunctionErr;
            [relay video:pixel
                    time:CMTimeMake(37, 30)
                duration:CMTimeMake(1, 30)
                  origin:kCMTimeZero];
            if (relay.inFlightForTest != 0 || video.releaseCount != 1 ||
                video.completeCount != 0 || video.invalidateCount != 1 ||
                !relay.videoInterruptedForTest || !relay.hasOwnerForTest) {
                CVPixelBufferRelease(pixel);
                return 11;
            }
            // After 2 seconds, recovery creates a fresh session and delivers frames.
            video.nextCompleteStatus = noErr;
            video.mode = SFFakeEncodeEmitSync;
            testVideoAtFrame(relay, pixel, 97);
            [relay finish:YES];
            [relay drainQueueForTest];
            if (sink.videoCount != 1 || !video.lastForcedKeyframe || video.completeCount != 1 ||
                relay.inFlightForTest != 0 ||
                sink.endCount != 1 || !sink.endComplete) {
                CVPixelBufferRelease(pixel);
                return 12;
            }
        }

        // Subtest D: Stale callbacks from a dead GOP arriving after recovery are fenced.
        {
            SFTestSinkState *sink = [[SFTestSinkState alloc] init];
            SFFakeVideoState *video = [[SFFakeVideoState alloc] init];
            video.mode = SFFakeEncodeHoldHandler;
            SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                       sink:&SFTestSink
                                                   videoOps:&SFFakeVideoOps
                                                   videoCtx:(__bridge void *)video];
            relay.adaptive = YES;
            relay.hasAudio = YES;

            [relay video:pixel
                    time:CMTimeMake(0, 30)
                duration:CMTimeMake(1, 30)
                  origin:kCMTimeZero];
            [relay video:pixel
                    time:CMTimeMake(1, 30)
                duration:CMTimeMake(1, 30)
                  origin:kCMTimeZero];
            if (video.heldHandlers.count != 2 || relay.inFlightForTest != 2) {
                CVPixelBufferRelease(pixel);
                return 13;
            }
            // Interrupt gen 0, reset on frame 2, recover gen 1 on frame 62.
            [relay failVideoForTest];
            [relay video:pixel
                    time:CMTimeMake(2, 30)
                duration:CMTimeMake(1, 30)
                  origin:kCMTimeZero];
            video.mode = SFFakeEncodeEmitSync;
            video.nextFrameSync = NO;
            testVideoAtFrame(relay, pixel, 62);
            [relay drainQueueForTest];
            if (sink.videoCount != 1 || !sink.firstVideoHadConfig || relay.videoInterruptedForTest) {
                CVPixelBufferRelease(pixel);
                return 14;
            }
            // Hold a gen-1 submission open while both gen-0 handlers fire.
            video.mode = SFFakeEncodeHoldHandler;
            [relay video:pixel
                    time:CMTimeMake(63, 30)
                duration:CMTimeMake(1, 30)
                  origin:kCMTimeZero];
            if (video.heldHandlers.count != 3 || relay.inFlightForTest != 1) {
                CVPixelBufferRelease(pixel);
                return 19;
            }
            // Fire both held gen-0 handlers: one stale P-frame and one stale error.
            CMSampleBufferRef staleP = makeTestH264Sample(CMTimeMake(1, 30), NO, 48);
            if (!staleP) {
                CVPixelBufferRelease(pixel);
                return 15;
            }
            video.heldHandlers[0](noErr, 0, staleP);
            CFRelease(staleP);
            video.heldHandlers[1](kVTVideoEncoderMalfunctionErr, 0, NULL);
            [relay drainQueueForTest];
            if (sink.videoCount != 1 || relay.videoInterruptedForTest ||
                relay.inFlightForTest != 1) {
                CVPixelBufferRelease(pixel);
                return 16;
            }
            CMSampleBufferRef liveP = makeTestH264Sample(CMTimeMake(63, 30), NO, 48);
            if (!liveP) {
                CVPixelBufferRelease(pixel);
                return 20;
            }
            video.heldHandlers[2](noErr, 0, liveP);
            CFRelease(liveP);
            [relay drainQueueForTest];
            if (relay.inFlightForTest || relay.videoInterruptedForTest) {
                CVPixelBufferRelease(pixel);
                return 21;
            }
            [relay finish:YES];
            [relay drainQueueForTest];
            if (sink.videoCount != 2 || !sink.videoMonotonic || sink.endCount != 1 ||
                !sink.endComplete) {
                CVPixelBufferRelease(pixel);
                return 17;
            }
        }

        CVPixelBufferRelease(pixel);
        return 0;
    }
}

// The first encoded picture can release two seconds of audio to a private
// rehearsal while the AAC worker is still opening. Suspend that worker so
// this test never depends on the scheduler winning a race with the producer.
static BOOL testAudioBurst(UInt32 frames, UInt32 blocks, BOOL overflow) {
    SFTestSinkState *sink = [SFTestSinkState new];
    SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                               sink:&SFTestSink videoOps:&SFFakeVideoOps
                                           videoCtx:NULL];
    relay.hasAudio = YES;
    [relay pauseQueueForTest:YES];
    BOOL ok = YES;
    for (int i = 0; ok && i < 16; ++i) {
        CMSampleBufferRef picture = makeTestH264Sample(CMTimeMake(i, 30), !i, 48);
        if (picture) {
            [relay offer:picture audio:NO origin:kCMTimeZero];
            CFRelease(picture);
        } else {
            ok = NO;
        }
    }
    for (UInt32 i = 0; ok && i < blocks; ++i) {
        UInt32 at = i * frames / blocks, count = (i + 1) * frames / blocks - at;
        CMSampleBufferRef sample = makeTestAudioSample(48000, 2, count, CMTimeMake(at, 48000));
        if (sample) {
            [relay offer:sample audio:YES origin:kCMTimeZero];
            CFRelease(sample);
        } else {
            ok = NO;
        }
    }
    ok = ok && (overflow || relay.queuedAudioFramesForTest == frames);
    [relay pauseQueueForTest:NO];
    [relay finish:YES];
    [relay drainQueueForTest];
    if (!ok || relay.queuedAudioFramesForTest || sink.endCount != 1 || sink.audioOverflow != overflow ||
        sink.sawOfferAfterEnd || relay.hasOwnerForTest ||
        relay.hasAudioConverterForTest || relay.hasDanglingSourceForTest)
        return NO;
    if (overflow)
        return !sink.endComplete && !sink.audioCount;
    int64_t end = relay.lastEmittedAudioEndForTest;
    return sink.endComplete && relay.acceptedAudioFramesForTest == frames &&
           sink.videoCount == 16 && sink.firstAudioMs == 0 &&
           sink.audioMonotonic && sink.audioStepsValid && end >= frames && end - frames < 1024;
}

int sf_relay_aac_and_ownership_selftest(void) {
    @autoreleasepool {
        if (!testAudioBurst(96000, 750, NO) || !testAudioBurst(96000, 375, NO) ||
            !testAudioBurst(96000, 1024, NO))
            return 17;
        // Bound retained payload and callback objects independently.
        if (!testAudioBurst(144000, 1536, NO) || !testAudioBurst(144000, 3, NO) ||
            !testAudioBurst(144001, 4, YES) ||
            !testAudioBurst(1536, 1536, NO) || !testAudioBurst(1537, 1537, YES))
            return 18;
        // Subtest A: Real SFPulse PCM through CoreAudio AAC-LC, priming and tail flush.
        {
            SFTestSinkState *sink = [[SFTestSinkState alloc] init];
            SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                       sink:&SFTestSink
                                                   videoOps:&SFFakeVideoOps
                                                   videoCtx:NULL];
            relay.adaptive = YES;
            relay.hasAudio = YES;

            const int64_t totalBlocks = 15;
            const int64_t totalFrames = totalBlocks * 1600;
            for (int64_t f = 0; f < totalBlocks; f++) {
                CMSampleBufferRef audio = SFPulse(f);
                if (!audio)
                    return 1;
                [relay offer:audio audio:YES origin:kCMTimeZero];
                CFRelease(audio);
            }
            [relay finish:YES];
            [relay drainQueueForTest];

            int64_t emittedEnd = relay.lastEmittedAudioEndForTest;
            if (sink.endCount != 1 || !sink.endComplete || sink.sawOfferAfterEnd)
                return 2;
            if (sink.audioCount < 24 || sink.firstAudioMs != 0 || !sink.audioMonotonic ||
                !sink.audioStepsValid)
                return 3;
            if (emittedEnd < totalFrames || emittedEnd - totalFrames >= 1024)
                return 4;
            if (relay.hasAudioConverterForTest || relay.hasOwnerForTest ||
                relay.hasDanglingSourceForTest)
                return 5;

            // Subtest D (part 1): Double finish and post-finish offers/video are safe no-ops.
            [relay finish:YES];
            CMSampleBufferRef lateAudio = SFPulse(totalBlocks);
            CVPixelBufferRef latePixel = SFPattern(0);
            if (!lateAudio || !latePixel) {
                if (lateAudio)
                    CFRelease(lateAudio);
                if (latePixel)
                    CVPixelBufferRelease(latePixel);
                return 6;
            }
            NSUInteger audioBefore = sink.audioCount;
            [relay offer:lateAudio audio:YES origin:kCMTimeZero];
            [relay video:latePixel
                    time:CMTimeMake(totalBlocks, 30)
                duration:CMTimeMake(1, 30)
                  origin:kCMTimeZero];
            CFRelease(lateAudio);
            CVPixelBufferRelease(latePixel);
            [relay drainQueueForTest];
            if (sink.endCount != 1 || sink.audioCount != audioBefore || sink.videoCount != 0 ||
                sink.sawOfferAfterEnd)
                return 7;
        }

        // Subtest B: Audio timestamp discontinuity (> 960 samples) fails cleanly without splicing.
        {
            SFTestSinkState *sink = [[SFTestSinkState alloc] init];
            SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                       sink:&SFTestSink
                                                   videoOps:&SFFakeVideoOps
                                                   videoCtx:NULL];
            relay.adaptive = YES;
            relay.hasAudio = YES;

            CMSampleBufferRef a0 = makeTestAudioSample(48000, 2, 1600, CMTimeMake(0, 48000));
            // Expected next PTS is 1600; jump to 3600 (+2000 > 960 samples).
            CMSampleBufferRef a1 = makeTestAudioSample(48000, 2, 1600, CMTimeMake(3600, 48000));
            if (!a0 || !a1) {
                if (a0)
                    CFRelease(a0);
                if (a1)
                    CFRelease(a1);
                return 8;
            }
            [relay offer:a0 audio:YES origin:kCMTimeZero];
            [relay offer:a1 audio:YES origin:kCMTimeZero];
            CFRelease(a0);
            CFRelease(a1);
            [relay drainQueueForTest];
            if (sink.endCount != 1 || sink.endComplete || relay.hasAudioConverterForTest ||
                relay.hasOwnerForTest || relay.hasDanglingSourceForTest)
                return 9;
        }

        // Subtest C: beginAudio failure disposes converter and leaves _aac == NULL.
        {
            SFTestSinkState *sink = [[SFTestSinkState alloc] init];
            SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                       sink:&SFTestSink
                                                   videoOps:&SFFakeVideoOps
                                                   videoCtx:NULL];
            relay.adaptive = YES;
            relay.hasAudio = YES;
            // 128 kbps succeeds AudioConverterNew + SetProperty but fails rate != SFMusicRate.
            [relay setTestAudioBitrate:128000];

            CMSampleBufferRef a0 = SFPulse(0);
            if (!a0)
                return 10;
            [relay offer:a0 audio:YES origin:kCMTimeZero];
            CFRelease(a0);
            [relay drainQueueForTest];
            if (sink.endCount != 1 || sink.endComplete || sink.audioCount != 0 ||
                relay.hasAudioConverterForTest || relay.hasOwnerForTest)
                return 11;
        }

        // Subtest D (part 2): Wrong PCM format (44.1 kHz / mono) is rejected cleanly.
        {
            SFTestSinkState *sink = [[SFTestSinkState alloc] init];
            SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                       sink:&SFTestSink
                                                   videoOps:&SFFakeVideoOps
                                                   videoCtx:NULL];
            relay.adaptive = YES;
            relay.hasAudio = YES;
            CMSampleBufferRef badRate = makeTestAudioSample(44100, 2, 1024, CMTimeMake(0, 44100));
            if (!badRate)
                return 12;
            [relay offer:badRate audio:YES origin:kCMTimeZero];
            CFRelease(badRate);
            [relay drainQueueForTest];
            if (sink.endCount != 1 || sink.endComplete || sink.audioCount != 0 ||
                relay.hasAudioConverterForTest)
                return 13;
        }

        // Subtest D (part 3): Mid-stream audio offer failure clears source, converter, and owner.
        {
            SFTestSinkState *sink = [[SFTestSinkState alloc] init];
            SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                       sink:&SFTestSink
                                                   videoOps:&SFFakeVideoOps
                                                   videoCtx:NULL];
            relay.adaptive = YES;
            relay.hasAudio = YES;
            sink.failNextAudioOffer = YES;
            for (int64_t f = 0; f < 4; f++) {
                CMSampleBufferRef audio = SFPulse(f);
                if (!audio)
                    return 14;
                [relay offer:audio audio:YES origin:kCMTimeZero];
                CFRelease(audio);
            }
            [relay drainQueueForTest];
            if (sink.endCount != 1 || sink.endComplete || relay.hasAudioConverterForTest ||
                relay.hasOwnerForTest || relay.hasDanglingSourceForTest)
                return 15;
        }

        // Subtest D (part 4): Dropping SFRelay without finish closes owner once with complete=NO.
        {
            SFTestSinkState *sink = [[SFTestSinkState alloc] init];
            @autoreleasepool {
                SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                           sink:&SFTestSink
                                                       videoOps:&SFFakeVideoOps
                                                       videoCtx:NULL];
                relay.adaptive = YES;
                relay.hasAudio = YES;
                (void)relay;
            }
            if (sink.endCount != 1 || sink.endComplete)
                return 16;
        }

        return 0;
    }
}

// One pending picture here is 333 ms newer than the confirmed one. A
// premature close exceeds the private receiver's 250 ms sync allowance.
static BOOL testPictureTail(BOOL missing, BOOL broken, BOOL normalStop) {
    SFTestSinkState *sink = [SFTestSinkState new];
    SFFakeVideoState *video = [SFFakeVideoState new];
    video.released = dispatch_semaphore_create(0);
    SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                               sink:&SFTestSink videoOps:&SFFakeVideoOps
                                           videoCtx:(__bridge void *)video];
    relay.hasAudio = YES;
    relay.adaptive = normalStop;
    if (![relay adoptOpeningEncoder:fakeVideoCreate((__bridge void *)video)])
        return NO;
    CVPixelBufferRef pixel = SFPattern(0);
    if (!pixel)
        return NO;
    testVideoAtFrame(relay, pixel, 0);
    video.mode = SFFakeEncodeHoldHandler;
    if (broken)
        testVideoAtFrame(relay, pixel, 8);
    testVideoAtFrame(relay, pixel, 10);
    CVPixelBufferRelease(pixel);
    for (int i = 0; i <= 10; ++i) {
        CMSampleBufferRef audio = SFPulse(i);
        if (!audio)
            return NO;
        [relay offer:audio audio:YES origin:kCMTimeZero];
        CFRelease(audio);
    }
    [relay drainQueueForTest];
    if (video.heldHandlers.count != (broken ? 2 : 1) || sink.videoCount != 1)
        return NO;
    if (normalStop)
        [relay finish:YES];
    else
        [relay finishForLowSpace];
    [relay finish:YES];
    CMSampleBufferRef after = SFPulse(11);
    [relay offer:after audio:YES origin:kCMTimeZero];
    if (after)
        CFRelease(after);
    if (broken)
        video.heldHandlers[0](kVTVideoEncoderMalfunctionErr, 0, NULL);
    CMSampleBufferRef sample = makeTestH264Sample(CMTimeMake(10, 30), NO, 64);
    if (!sample)
        return NO;
    if (!missing)
        video.heldHandlers.lastObject(noErr, 0, sample);
    BOOL released = !dispatch_semaphore_wait(video.released, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
    // Late or duplicate callback must not resurrect the sink or an older GOP.
    video.heldHandlers.lastObject(noErr, 0, sample);
    CFRelease(sample);
    [video.heldHandlers removeAllObjects];
    [relay drainQueueForTest];
    return released && relay.acceptedAudioFramesForTest == 17600 &&
           relay.lastEmittedAudioEndForTest >= 17600 && sink.audioCount && sink.endComplete &&
           sink.videoCount == (missing || broken ? 1 : 2) &&
           (missing || broken || llabs(sink.lastAudioMs - sink.lastVideoMs) <= 42) &&
           sink.endCount == 1 && !sink.sawOfferAfterEnd &&
           video.completeCount == (normalStop && !missing && !broken ? 1 : 0) &&
           video.releaseCount == 1 && video.invalidateCount == 1;
}

// Both a shared movie callback and a replacement encoder can lose the
// last picture to slot pressure or rejection by the downstream sink.
// A rejected reference must also suppress a follower already queued.
static BOOL testRetiringOffer(BOOL full, BOOL replacement) {
    SFTestSinkState *sink = [SFTestSinkState new];
    SFFakeVideoState *video = [SFFakeVideoState new];
    SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                               sink:&SFTestSink videoOps:&SFFakeVideoOps
                                           videoCtx:(__bridge void *)video];
    relay.hasAudio = YES;
    CMSampleBufferRef idr = makeTestH264Sample(kCMTimeZero, YES, 64);
    if (!idr)
        return NO;
    [relay offer:idr audio:NO origin:kCMTimeZero];
    CFRelease(idr);
    [relay drainQueueForTest];
    if (sink.videoCount != 1)
        return NO;
    const int first = full ? 17 : 1;
    if (replacement) {
        if (![relay adoptOpeningEncoder:fakeVideoCreate((__bridge void *)video)])
            return NO;
        video.mode = SFFakeEncodeHoldHandler;
        CVPixelBufferRef pixel = SFPattern(0);
        if (!pixel)
            return NO;
        testVideoAtFrame(relay, pixel, first);
        testVideoAtFrame(relay, pixel, first + 1);
        CVPixelBufferRelease(pixel);
        if (video.heldHandlers.count != 2)
            return NO;
    }
    BOOL ok = YES;
    [relay pauseQueueForTest:YES];
    sink.failNextVideoOffer = !full;
    for (int i = 0; i < first + 2; ++i) {
        CMSampleBufferRef audio = SFPulse(i);
        if (audio) {
            [relay offer:audio audio:YES origin:kCMTimeZero];
            CFRelease(audio);
        } else {
            ok = NO;
        }
        if (i && i < first) {
            CMSampleBufferRef frame = makeTestH264Sample(CMTimeMake(i, 30), NO, 64);
            if (frame) {
                [relay offer:frame audio:NO origin:kCMTimeZero];
                CFRelease(frame);
            } else {
                ok = NO;
            }
        }
    }
    if (replacement)
        [relay finishForLowSpace];
    else
        [relay beginPictureTail];
    for (int i = 0; i < 2; ++i) {
        CMSampleBufferRef frame = makeTestH264Sample(CMTimeMake(first + i, 30), NO, 64);
        if (frame) {
            if (replacement)
                video.heldHandlers[i](noErr, 0, frame);
            else
                [relay offer:frame audio:NO origin:kCMTimeZero];
            CFRelease(frame);
        } else {
            ok = NO;
        }
    }
    [relay finishForLowSpace];
    [relay pauseQueueForTest:NO];
    [relay drainQueueForTest];
    const int64_t samples = (first + 2) * 1600;
    return ok && sink.endCount == 1 && sink.endComplete && !sink.sawOfferAfterEnd &&
           !sink.failNextVideoOffer && sink.videoCount == (NSUInteger)first &&
           sink.videoMonotonic && sink.audioStepsValid && sink.audioCount &&
           relay.acceptedAudioFramesForTest == samples &&
           relay.lastEmittedAudioEndForTest >= samples &&
           relay.lastEmittedAudioEndForTest < samples + 1024 && !video.completeCount &&
           video.releaseCount == (NSUInteger)replacement && video.invalidateCount == (NSUInteger)replacement;
}

int sf_relay_video_timestamps_and_scaling_selftest(void) {
    @autoreleasepool {
        if (!testPictureTail(NO, NO, NO))
            return 22;
        if (!testPictureTail(YES, NO, NO))
            return 23;
        if (!testPictureTail(NO, YES, NO))
            return 24;
        if (!testPictureTail(NO, NO, YES) || !testPictureTail(YES, NO, YES) ||
            !testPictureTail(NO, YES, YES))
            return 25;
        if (!testRetiringOffer(NO, NO) || !testRetiringOffer(YES, NO))
            return 26;
        if (!testRetiringOffer(NO, YES) || !testRetiringOffer(YES, YES))
            return 27;
        // Retire a rehearsal with an active replacement encoder before
        // the first movie callback. Opening PCM, including the low-space
        // block, reaches AAC before teardown without a synchronous flush.
        {
            SFTestSinkState *sink = [SFTestSinkState new];
            SFFakeVideoState *video = [SFFakeVideoState new];
            SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                       sink:&SFTestSink
                                                   videoOps:&SFFakeVideoOps
                                                   videoCtx:(__bridge void *)video];
            relay.hasAudio = YES;
            if (![relay adoptOpeningEncoder:fakeVideoCreate((__bridge void *)video)] ||
                !sf_movie_low_space_selftest(relay))
                return 18;
            [relay drainQueueForTest];
            if (relay.acceptedAudioFramesForTest != 4800 || !sink.audioCount ||
                sink.endCount != 1 || !sink.endComplete || video.completeCount ||
                video.invalidateCount != 1 || video.releaseCount != 1)
                return 19;
        }
        // A first picture preceding PCM must not collide with the next
        // one when late AAC changes the measured leading overlap.
        for (int adaptive = 0; adaptive <= 1; ++adaptive) {
            SFTestSinkState *sink = [SFTestSinkState new];
            SFFakeVideoState *video = [SFFakeVideoState new];
            SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                       sink:&SFTestSink
                                                   videoOps:&SFFakeVideoOps
                                                   videoCtx:(__bridge void *)video];
            sink.nextTarget = 1000000;
            relay.hasAudio = YES;
            relay.adaptive = adaptive;
            CVPixelBufferRef pixel = SFPattern(0);
            CMSampleBufferRef audio = makeTestAudioSample(48000, 2, 1600, CMTimeMake(4800, 48000));
            if (!pixel || !audio) {
                if (pixel)
                    CVPixelBufferRelease(pixel);
                if (audio)
                    CFRelease(audio);
                return 20;
            }
            testVideoAtFrame(relay, pixel, 0);
            [relay drainQueueForTest];
            [relay offer:audio audio:YES origin:kCMTimeZero];
            CFRelease(audio);
            [relay drainQueueForTest];
            video.nextFrameSync = NO;
            [relay video:pixel time:CMTimeMake(1, 1000) duration:CMTimeMake(1, 30) origin:kCMTimeZero];
            CVPixelBufferRelease(pixel);
            [relay finish:YES];
            [relay drainQueueForTest];
            if (!sink.endComplete || sink.videoCount != 2 || !sink.audioCount ||
                sink.videoTimestamps[0].longLongValue != SFOverlapMs ||
                sink.videoTimestamps[1].longLongValue != SFOverlapMs + 1 ||
                relay.videoInterruptedForTest ||
                (adaptive ? video.lastBitrate != 1000000 : video.setPropertiesCount != 0))
                return 21;
        }

        // Subtest A: Late opening picture retains its true delay after the overlap.
        {
            SFTestSinkState *sink = [[SFTestSinkState alloc] init];
            SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                       sink:&SFTestSink
                                                   videoOps:&SFFakeVideoOps
                                                   videoCtx:NULL];
            relay.adaptive = NO;
            relay.hasAudio = YES;

            CMSampleBufferRef v0 = makeTestH264Sample(CMTimeMake(17, 1000), YES, 64);
            CMSampleBufferRef v1 = makeTestH264Sample(CMTimeMake(50, 1000), NO, 48);
            CMSampleBufferRef v2 = makeTestH264Sample(CMTimeMake(83, 1000), NO, 48);
            if (!v0 || !v1 || !v2) {
                if (v0)
                    CFRelease(v0);
                if (v1)
                    CFRelease(v1);
                if (v2)
                    CFRelease(v2);
                return 1;
            }
            [relay offer:v0 audio:NO origin:kCMTimeZero];
            [relay offer:v1 audio:NO origin:kCMTimeZero];
            [relay offer:v2 audio:NO origin:kCMTimeZero];
            CFRelease(v0);
            CFRelease(v1);
            CFRelease(v2);
            [relay finish:YES];
            [relay drainQueueForTest];
            if (sink.videoCount != 3 || !sink.endComplete ||
                sink.videoTimestamps[0].longLongValue != 17 + SFOverlapMs ||
                sink.videoTimestamps[1].longLongValue != 50 + SFOverlapMs ||
                sink.videoTimestamps[2].longLongValue != 83 + SFOverlapMs)
                return 2;
        }

        // Subtest B: Preserve distinct sub-millisecond opening pictures.
        {
            SFTestSinkState *sink = [[SFTestSinkState alloc] init];
            SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                       sink:&SFTestSink
                                                   videoOps:&SFFakeVideoOps
                                                   videoCtx:NULL];
            relay.adaptive = NO;
            relay.hasAudio = YES;

            CMSampleBufferRef v0 = makeTestH264Sample(CMTimeMake(0, 10000), YES, 64);
            CMSampleBufferRef v1 = makeTestH264Sample(CMTimeMake(3, 10000), NO, 48);
            CMSampleBufferRef v2 = makeTestH264Sample(CMTimeMake(333, 10000), NO, 48);
            if (!v0 || !v1 || !v2) {
                if (v0)
                    CFRelease(v0);
                if (v1)
                    CFRelease(v1);
                if (v2)
                    CFRelease(v2);
                return 3;
            }
            CMSampleBufferRef early = makeTestH264Sample(CMTimeMake(10, 10000), NO, 48);
            if (!early) {
                CFRelease(v0);
                CFRelease(v1);
                CFRelease(v2);
                return 3;
            }
            [relay offer:v0 audio:NO origin:kCMTimeZero];
            [relay offer:v1 audio:NO origin:kCMTimeZero];
            [relay offer:early audio:NO origin:kCMTimeZero];
            CFRelease(early);
            [relay offer:v2 audio:NO origin:kCMTimeZero];
            CFRelease(v0);
            CFRelease(v1);
            CFRelease(v2);
            [relay finish:YES];
            [relay drainQueueForTest];
            if (sink.videoCount != 4 || SFOverlapMs != 23 || !sink.endComplete ||
                sink.videoTimestamps[0].longLongValue != SFOverlapMs ||
                sink.videoTimestamps[1].longLongValue != SFOverlapMs + 1 ||
                sink.videoTimestamps[2].longLongValue != SFOverlapMs + 2 ||
                sink.videoTimestamps[3].longLongValue != 33 + SFOverlapMs)
                return 4;
        }

        // Subtest C: Raw colliding timestamps skipped before VT; direct duplicate triggers failVideo.
        {
            CVPixelBufferRef pixel = SFPattern(0);
            if (!pixel)
                return 5;
            SFTestSinkState *sink = [[SFTestSinkState alloc] init];
            SFFakeVideoState *video = [[SFFakeVideoState alloc] init];
            SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                       sink:&SFTestSink
                                                   videoOps:&SFFakeVideoOps
                                                   videoCtx:(__bridge void *)video];
            relay.adaptive = YES;
            relay.hasAudio = YES;

            video.nextFrameSync = YES;
            [relay video:pixel time:CMTimeMake(0, 10000) duration:CMTimeMake(1, 30) origin:kCMTimeZero];
            video.nextFrameSync = NO;
            [relay video:pixel
                    time:CMTimeMake(331, 10000)
                duration:CMTimeMake(1, 30)
                  origin:kCMTimeZero];
            // 33.4 ms rounds to the same 33 ms -> skipped before VT, GOP stays healthy.
            [relay video:pixel
                    time:CMTimeMake(334, 10000)
                duration:CMTimeMake(1, 30)
                  origin:kCMTimeZero];
            [relay video:pixel
                    time:CMTimeMake(667, 10000)
                duration:CMTimeMake(1, 30)
                  origin:kCMTimeZero];
            [relay finish:YES];
            [relay drainQueueForTest];
            CVPixelBufferRelease(pixel);
            if (video.encodeCount != 3 || relay.skipped != 1 || sink.videoCount != 3 || sink.pictureLosses ||
                !sink.videoMonotonic || !sink.endComplete)
                return 6;

            // Direct offer duplicate ms in adaptive+audio interrupts video without poisoning sink.
            SFTestSinkState *sink2 = [[SFTestSinkState alloc] init];
            SFRelay *relay2 = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink2
                                                        sink:&SFTestSink
                                                    videoOps:&SFFakeVideoOps
                                                    videoCtx:NULL];
            relay2.adaptive = YES;
            relay2.hasAudio = YES;
            CMSampleBufferRef d0 = makeTestH264Sample(CMTimeMake(0, 1000), YES, 64);
            CMSampleBufferRef d1 = makeTestH264Sample(CMTimeMake(33, 1000), NO, 48);
            CMSampleBufferRef d2 = makeTestH264Sample(CMTimeMake(33, 1000), NO, 48);
            if (!d0 || !d1 || !d2) {
                if (d0)
                    CFRelease(d0);
                if (d1)
                    CFRelease(d1);
                if (d2)
                    CFRelease(d2);
                return 7;
            }
            [relay2 offer:d0 audio:NO origin:kCMTimeZero];
            [relay2 offer:d1 audio:NO origin:kCMTimeZero];
            [relay2 offer:d2 audio:NO origin:kCMTimeZero];
            CFRelease(d0);
            CFRelease(d1);
            CFRelease(d2);
            [relay2 drainQueueForTest];
            if (sink2.videoCount != 2 || !relay2.videoInterruptedForTest || sink2.endCount != 0 ||
                sink2.pictureLosses != 1)
                return 8;
            [relay2 finish:YES];
            [relay2 drainQueueForTest];
            if (sink2.endCount != 1 || !sink2.endComplete)
                return 9;
        }

        // Subtest D: Opening non-sync picture, oversized frame, and negative elapsed rejected.
        {
            SFTestSinkState *sink = [[SFTestSinkState alloc] init];
            SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                       sink:&SFTestSink
                                                   videoOps:&SFFakeVideoOps
                                                   videoCtx:NULL];
            relay.adaptive = YES;
            relay.hasAudio = YES;
            CMSampleBufferRef pFirst = makeTestH264Sample(CMTimeMake(0, 1000), NO, 64);
            if (!pFirst)
                return 10;
            [relay offer:pFirst audio:NO origin:kCMTimeZero];
            CFRelease(pFirst);
            [relay drainQueueForTest];
            if (sink.videoCount != 0 || !relay.videoInterruptedForTest || sink.pictureLosses != 1)
                return 11;
            [relay finish:YES];
            [relay drainQueueForTest];

            SFTestSinkState *sink2 = [[SFTestSinkState alloc] init];
            SFRelay *relay2 = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink2
                                                        sink:&SFTestSink
                                                    videoOps:&SFFakeVideoOps
                                                    videoCtx:NULL];
            relay2.adaptive = YES;
            relay2.hasAudio = YES;
            CMSampleBufferRef huge =
                makeTestH264Sample(CMTimeMake(0, 1000), YES, SFMaxVideoPacketBytes + 1);
            if (!huge)
                return 12;
            [relay2 offer:huge audio:NO origin:kCMTimeZero];
            CFRelease(huge);
            [relay2 drainQueueForTest];
            if (sink2.videoCount != 0 || !relay2.videoInterruptedForTest ||
                sink2.oversizedPictures != 1 || sink2.pictureLosses)
                return 13;
            // The broken picture must not suppress the independent AAC
            // encoder, even when it was the first callback of the take.
            for (int i = 0; i < 6; i++) {
                CMSampleBufferRef pulse = SFPulse(i);
                if (!pulse)
                    return 42;
                [relay2 offer:pulse audio:YES origin:kCMTimeZero];
                CFRelease(pulse);
            }
            [relay2 finish:YES];
            [relay2 drainQueueForTest];
            if (sink2.endCount != 1 || !sink2.endComplete || sink2.firstAudioMs != 0 ||
                !sink2.audioStepsValid || relay2.acceptedAudioFramesForTest != 9600 ||
                relay2.lastEmittedAudioEndForTest < 9600 || sink2.audioCount < 10)
                return 43;

            // Negative elapsed and invalid CMTime must be rejected without forwarding.
            SFTestSinkState *sink3 = [[SFTestSinkState alloc] init];
            SFRelay *relay3 = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink3
                                                        sink:&SFTestSink
                                                    videoOps:&SFFakeVideoOps
                                                    videoCtx:NULL];
            relay3.adaptive = YES;
            relay3.hasAudio = YES;
            CMSampleBufferRef early = makeTestH264Sample(CMTimeMake(0, 1000), YES, 64);
            if (!early)
                return 18;
            [relay3 offer:early audio:NO origin:CMTimeMake(100, 1000)];
            CFRelease(early);
            [relay3 drainQueueForTest];
            if (sink3.videoCount != 0 || !relay3.videoInterruptedForTest || sink3.pictureLosses != 1)
                return 19;
            [relay3 finish:YES];
            [relay3 drainQueueForTest];
        }

        // Subtest E: Video-only mode applies no audio overlap offset.
        {
            SFTestSinkState *sink = [[SFTestSinkState alloc] init];
            SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                       sink:&SFTestSink
                                                   videoOps:&SFFakeVideoOps
                                                   videoCtx:NULL];
            relay.adaptive = NO;
            relay.hasAudio = NO;
            CMSampleBufferRef v0 = makeTestH264Sample(CMTimeMake(0, 1000), YES, 64);
            CMSampleBufferRef v1 = makeTestH264Sample(CMTimeMake(33, 1000), NO, 48);
            if (!v0 || !v1) {
                if (v0)
                    CFRelease(v0);
                if (v1)
                    CFRelease(v1);
                return 14;
            }
            [relay offer:v0 audio:NO origin:kCMTimeZero];
            [relay offer:v1 audio:NO origin:kCMTimeZero];
            CFRelease(v0);
            CFRelease(v1);
            [relay finish:YES];
            [relay drainQueueForTest];
            if (sink.videoCount != 2 || !sink.endComplete ||
                sink.videoTimestamps[0].longLongValue != 0 ||
                sink.videoTimestamps[1].longLongValue != 33)
                return 15;
        }

        // Subtest F: Adaptive bitrate step-downs exercise real streamPicture downscaling & pool.
        {
            CVPixelBufferRef pixel = SFPattern(1);
            if (!pixel)
                return 16;
            SFTestSinkState *sink = [[SFTestSinkState alloc] init];
            SFFakeVideoState *video = [[SFFakeVideoState alloc] init];
            SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                       sink:&SFTestSink
                                                   videoOps:&SFFakeVideoOps
                                                   videoCtx:(__bridge void *)video];
            relay.adaptive = YES;
            relay.hasAudio = YES;

            const uint32_t rates[] = {3000000, 2000000, 1250000, 800000, SFVideoRate};
            const size_t rateCount = sizeof(rates) / sizeof(rates[0]);
            for (size_t i = 0; i < rateCount; i++) {
                video.nextFrameSync = (i == 0);
                sink.nextTarget = rates[i];
                if (i == 2)
                    sink.requestKeyframeNext = YES;
                [relay video:pixel
                        time:CMTimeMake((int64_t)i, 30)
                    duration:CMTimeMake(1, 30)
                      origin:kCMTimeZero];
                [relay drainQueueForTest];
                if (i == 3 && !video.lastForcedKeyframe) {
                    [relay finish:NO];
                    [relay drainQueueForTest];
                    CVPixelBufferRelease(pixel);
                    return 20;
                }
            }
            // One more frame applies the restored SFVideoRate target.
            video.nextFrameSync = NO;
            [relay video:pixel
                    time:CMTimeMake((int64_t)rateCount, 30)
                duration:CMTimeMake(1, 30)
                  origin:kCMTimeZero];
            if (relay.appliedBitrateForTest != SFVideoRate) {
                [relay finish:NO];
                [relay drainQueueForTest];
                CVPixelBufferRelease(pixel);
                return 21;
            }
            [relay finish:YES];
            [relay drainQueueForTest];
            CVPixelBufferRelease(pixel);
            if (sink.videoCount != rateCount + 1 || video.lastBitrate != SFVideoRate ||
                !sink.videoMonotonic || !sink.endComplete)
                return 17;
        }

        // Subtest G: 4K60 profile stepping down to 400 kb/s decimates 60 -> 15 fps cleanly.
        {
            SFVideoProfile uhd4k60 = {
                .width = 3840,
                .height = 2160,
                .fpsNum = 60,
                .fpsDen = 1,
                .pixelFormat = SFPixelNV12,
                .colourSpace = SFColourRec709,
            };
            CVPixelBufferRef pixel = SFPatternForProfile(0, uhd4k60);
            if (!pixel)
                return 28;
            SFTestSinkState *sink = [[SFTestSinkState alloc] init];
            SFFakeVideoState *video = [[SFFakeVideoState alloc] init];
            video.expectedWidth = 3840;
            video.expectedHeight = 2160;
            SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                       sink:&SFTestSink
                                                   videoOps:&SFFakeVideoOps
                                                   videoCtx:(__bridge void *)video];
            relay.adaptive = YES;
            relay.hasAudio = YES;
            relay.profile = uhd4k60;
            relay.initialBitrate = 400000;
            sink.nextTarget = 400000;
            for (int i = 0; i < 8; ++i) {
                video.nextFrameSync = (i == 0);
                [relay video:pixel
                        time:CMTimeMake(i, 60)
                    duration:CMTimeMake(1, 60)
                      origin:kCMTimeZero];
                [relay drainQueueForTest];
            }
            CVPixelBufferRelease(pixel);
            [relay finish:YES];
            [relay drainQueueForTest];
            if (!sink.endComplete || sink.videoCount != 2 || relay.skipped != 0 ||
                video.lastBitrate != 400000)
                return 29;
        }

        // Subtest H: Opt-in 192 kb/s AAC opens AudioConverter cleanly.
        {
            SFTestSinkState *sink = [[SFTestSinkState alloc] init];
            SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                       sink:&SFTestSink
                                                   videoOps:&SFFakeVideoOps
                                                   videoCtx:NULL];
            relay.adaptive = YES;
            relay.hasAudio = YES;
            relay.audioBitrate = 192000;
            for (int i = 0; i < 4; ++i) {
                CMSampleBufferRef a = SFPulse(i);
                if (!a)
                    return 30;
                [relay offer:a audio:YES origin:kCMTimeZero];
                CFRelease(a);
            }
            [relay finish:YES];
            [relay drainQueueForTest];
            if (!sink.endComplete || !sink.audioCount || relay.videoInterruptedForTest)
                return 31;
        }

        return 0;
    }
}

@interface SFHardwareFaultState : NSObject
@property(nonatomic) NSUInteger remainingSyncErrors;
@property(nonatomic) NSUInteger injectedSyncErrors;
@property(nonatomic) NSUInteger realEncodeCalls;
@property(nonatomic) NSUInteger createCount;
@property(nonatomic) NSUInteger releaseCount;
@end

@implementation SFHardwareFaultState
@end

static VTCompressionSessionRef hwFaultCreate(void *ctx) {
    SFHardwareFaultState *state = (__bridge SFHardwareFaultState *)ctx;
    VTCompressionSessionRef session = SFEncoder();
    if (session)
        state.createCount++;
    return session;
}

static OSStatus hwFaultSetProperties(void *ctx, VTCompressionSessionRef session,
                                     CFDictionaryRef props) {
    (void)ctx;
    return VTSessionSetProperties(session, props);
}

static OSStatus hwFaultEncode(void *ctx, VTCompressionSessionRef session, CVPixelBufferRef image,
                              CMTime pts, CMTime duration, CFDictionaryRef options,
                              VTCompressionOutputHandler handler) {
    SFHardwareFaultState *state = (__bridge SFHardwareFaultState *)ctx;
    if (state.remainingSyncErrors > 0) {
        state.remainingSyncErrors--;
        state.injectedSyncErrors++;
        return kVTVideoEncoderMalfunctionErr;
    }
    state.realEncodeCalls++;
    return VTCompressionSessionEncodeFrameWithOutputHandler(session, image, pts, duration, options,
                                                            NULL, handler);
}

static OSStatus hwFaultComplete(void *ctx, VTCompressionSessionRef session) {
    (void)ctx;
    return VTCompressionSessionCompleteFrames(session, kCMTimeInvalid);
}

static void hwFaultInvalidate(void *ctx, VTCompressionSessionRef session) {
    (void)ctx;
    VTCompressionSessionInvalidate(session);
}

static void hwFaultRelease(void *ctx, VTCompressionSessionRef session) {
    SFHardwareFaultState *state = (__bridge SFHardwareFaultState *)ctx;
    state.releaseCount++;
    CFRelease(session);
}

static const SFVideoOps SFHardwareFaultOps = {
    .create = hwFaultCreate,
    .setProperties = hwFaultSetProperties,
    .encode = hwFaultEncode,
    .complete = hwFaultComplete,
    .invalidate = hwFaultInvalidate,
    .release = hwFaultRelease,
};

int sf_relay_hardware_generated_path_selftest(void) {
    @autoreleasepool {
        // Quick probe for hardware H.264 encoder availability on this Mac.
        VTCompressionSessionRef probe = SFEncoder();
        if (!probe)
            return 100;
        VTCompressionSessionInvalidate(probe);
        CFRelease(probe);

        SFTestSinkState *sink = [[SFTestSinkState alloc] init];
        SFHardwareFaultState *hw = [[SFHardwareFaultState alloc] init];
        hw.remainingSyncErrors = 10;
        SFRelay *relay = [[SFRelay alloc] initWithOwner:(__bridge_retained void *)sink
                                                   sink:&SFTestSink
                                               videoOps:&SFHardwareFaultOps
                                               videoCtx:(__bridge void *)hw];
        relay.adaptive = YES;
        relay.hasAudio = YES;

        CVPixelBufferRef basePattern = SFPattern(0);
        if (!basePattern)
            return 1;

        // 10 sync VT errors spaced by 61 frames (2 s retry window + 1 trigger frame) = frame 610,
        // then 30 real hardware-encoded generated frames (frames 610..639) alongside continuous AAC.
        const int64_t totalFrames = 640;
        for (int64_t frame = 0; frame < totalFrames; frame++) {
            CMSampleBufferRef audio = SFPulse(frame);
            if (!audio) {
                CVPixelBufferRelease(basePattern);
                return 2;
            }
            [relay offer:audio audio:YES origin:kCMTimeZero];
            CFRelease(audio);

            if (frame >= 610) {
                for (int wait = 0; wait < 5000 && relay.inFlightForTest >= 4; wait++)
                    usleep(1000);
            }
            CVPixelBufferRef pixel = frame >= 610 ? SFPattern(frame) : CVPixelBufferRetain(basePattern);
            if (!pixel) {
                CVPixelBufferRelease(basePattern);
                return 3;
            }
            testVideoAtFrame(relay, pixel, frame);
            CVPixelBufferRelease(pixel);

            if ((frame % 30) == 29)
                [relay drainQueueForTest];
        }
        CVPixelBufferRelease(basePattern);

        [relay finish:YES];
        [relay drainQueueForTest];

        if (hw.injectedSyncErrors != 10 || hw.realEncodeCalls != 30)
            return 4;
        if (hw.releaseCount != hw.createCount || relay.inFlightForTest != 0)
            return 5;
        if (sink.videoCount != 30 || !sink.firstVideoHadConfig || !sink.videoMonotonic)
            return 6;
        const int64_t totalSamples = totalFrames * 1600;
        int64_t emittedEnd = relay.lastEmittedAudioEndForTest;
        if (sink.firstAudioMs != 0 || !sink.audioMonotonic || !sink.audioStepsValid ||
            emittedEnd < totalSamples || emittedEnd - totalSamples >= 1024)
            return 7;
        if (sink.endCount != 1 || !sink.endComplete || sink.sawOfferAfterEnd)
            return 8;
        if (relay.hasAudioConverterForTest || relay.hasOwnerForTest ||
            relay.hasDanglingSourceForTest)
            return 9;
        return 0;
    }
}

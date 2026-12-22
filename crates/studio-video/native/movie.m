#import "Studio.h"
#import <stdatomic.h>
#import <time.h>
#include "movie-writer.inc"

// Only the worker accesses these resources until it hands them to the
// camera queue. Cancellation never waits for a hardware service to return.
@interface SFMovieOpening : NSObject {
@public
    atomic_bool cancelled;
    VTCompressionSessionRef local, feed;
}
@end

@implementation SFMovieOpening
- (instancetype)init {
    if ((self = [super init]))
        atomic_init(&cancelled, false);
    return self;
}
- (void)dealloc {
    SFRetireEncoder(local, NO);
    SFRetireEncoder(feed, NO);
}
@end

// Four 720p BGRA surfaces, at most 14.1 MiB. Preserve the opening picture
// even if hardware startup is unusually slow. Audio has its own queue.
enum { SFOpeningPictures = 4 };
@interface SFMovie ()
- (instancetype)initAudio:(BOOL)audio queue:(dispatch_queue_t)queue relay:(SFRelay *)relay;
- (void)prepare:(void (^)(SFMovieOpening *))block;
- (void)submitPicture:(CVPixelBufferRef)image time:(CMTime)pts duration:(CMTime)duration;
+ (BOOL)verifyOpeningCancellation;
+ (BOOL)verifyLowSpace:(SFRelay *)relay;
+ (BOOL)verifyRetiringStop;
+ (BOOL)verifyBoundedStop;
+ (BOOL)verifyWriterPressure;
@end

// A driver fault can wedge invalidation as well as CompleteFrames. Never
// hold a camera, PCM or relay queue here. Refuse further opens if repeated
// takes leave two whole pairs of encoders stuck in the system service.
static atomic_uint retiringEncoders;

void SFRetireEncoder(VTCompressionSessionRef encoder, BOOL drained) {
    if (!encoder)
        return;
    atomic_fetch_add(&retiringEncoders, 1);
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        if (drained)
            VTCompressionSessionCompleteFrames(encoder, kCMTimeInvalid);
        VTCompressionSessionInvalidate(encoder);
        CFRelease(encoder);
        atomic_fetch_sub(&retiringEncoders, 1);
    });
}

VTCompressionSessionRef SFEncoderForArchive(SFVideoProfile profile, uint32_t codec,
                                            uint32_t bitrate) {
    if (atomic_load(&retiringEncoders) >= 4 || !SFProfileValid(profile))
        return NULL;
    if (codec > SFArchiveProRes422)
        codec = SFArchiveH264;
    BOOL isHdr = profile.pixelFormat == SFPixelP010 || profile.colourSpace != SFColourRec709;
    BOOL prores = (codec >= SFArchiveProRes422Proxy);
    if (isHdr && (codec == SFArchiveH264 || codec == SFArchiveHEVC))
        return NULL;

    CMVideoCodecType codecType = kCMVideoCodecType_H264;
    CFStringRef profileLevel = kVTProfileLevel_H264_High_AutoLevel;
    switch (codec) {
    case SFArchiveHEVC:
        codecType = kCMVideoCodecType_HEVC;
        profileLevel = kVTProfileLevel_HEVC_Main_AutoLevel;
        break;
    case SFArchiveHEVC10:
        codecType = kCMVideoCodecType_HEVC;
        profileLevel = kVTProfileLevel_HEVC_Main10_AutoLevel;
        break;
    case SFArchiveProRes422Proxy:
        codecType = kCMVideoCodecType_AppleProRes422Proxy;
        break;
    case SFArchiveProRes422LT:
        codecType = kCMVideoCodecType_AppleProRes422LT;
        break;
    case SFArchiveProRes422:
        codecType = kCMVideoCodecType_AppleProRes422;
        break;
    case SFArchiveH264:
    default:
        break;
    }

    uint32_t targetRate = bitrate ? bitrate : SFDefaultBitrateForProfile(profile);
    double fps = (double)profile.fpsNum / (double)profile.fpsDen;

    VTCompressionSessionRef encoder = NULL;
    NSDictionary *spec =
        prores
            ? @{(__bridge NSString *)kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder : @YES}
            : @{(__bridge NSString *)kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder : @YES};
    NSDictionary *attributes =
        (codec == SFArchiveHEVC10)
            ? @{(NSString *)kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange)}
            : nil;
    if (VTCompressionSessionCreate(NULL, (int32_t)profile.width, (int32_t)profile.height,
                                   codecType, (__bridge CFDictionaryRef)spec,
                                   (__bridge CFDictionaryRef)attributes, NULL, NULL, NULL,
                                   &encoder) != noErr)
        return NULL;

    CFStringRef primaries = kCVImageBufferColorPrimaries_ITU_R_709_2;
    CFStringRef transfer = kCVImageBufferTransferFunction_ITU_R_709_2;
    CFStringRef matrix = kCVImageBufferYCbCrMatrix_ITU_R_709_2;
    if (profile.colourSpace == SFColourRec2020HLG) {
        primaries = kCVImageBufferColorPrimaries_ITU_R_2020;
        transfer = kCVImageBufferTransferFunction_ITU_R_2100_HLG;
        matrix = kCVImageBufferYCbCrMatrix_ITU_R_2020;
    } else if (profile.colourSpace == SFColourRec2020PQ) {
        primaries = kCVImageBufferColorPrimaries_ITU_R_2020;
        transfer = kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ;
        matrix = kCVImageBufferYCbCrMatrix_ITU_R_2020;
    }

    NSMutableDictionary *settings = [@{
        (__bridge NSString *)kVTCompressionPropertyKey_RealTime : @YES,
        (__bridge NSString *)kVTCompressionPropertyKey_ExpectedFrameRate : @(fps),
        (__bridge NSString *)kVTCompressionPropertyKey_ColorPrimaries : (__bridge id)primaries,
        (__bridge NSString *)kVTCompressionPropertyKey_TransferFunction : (__bridge id)transfer,
        (__bridge NSString *)kVTCompressionPropertyKey_YCbCrMatrix : (__bridge id)matrix,
    } mutableCopy];
    if (!prores) {
        settings[(__bridge NSString *)kVTCompressionPropertyKey_AllowFrameReordering] = @NO;
        settings[(__bridge NSString *)kVTCompressionPropertyKey_ProfileLevel] =
            (__bridge id)profileLevel;
        settings[(__bridge NSString *)kVTCompressionPropertyKey_AverageBitRate] = @(targetRate);
        settings[(__bridge NSString *)kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration] = @1;
    }
    if (VTSessionSetProperties(encoder, (__bridge CFDictionaryRef)settings) ||
        VTCompressionSessionPrepareToEncodeFrames(encoder)) {
        VTCompressionSessionInvalidate(encoder);
        CFRelease(encoder);
        return NULL;
    }
    if (!prores) {
        CFTypeRef hardware = NULL;
        OSStatus result = VTSessionCopyProperty(
            encoder, kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder, NULL,
            &hardware);
        BOOL active = !result && hardware && CFEqual(hardware, kCFBooleanTrue);
        if (hardware)
            CFRelease(hardware);
        if (!active) {
            VTCompressionSessionInvalidate(encoder);
            CFRelease(encoder);
            return NULL;
        }
    }
    return encoder;
}

VTCompressionSessionRef SFEncoderForProfile(SFVideoProfile profile, uint32_t bitrate,
                                            BOOL allowHevc) {
    BOOL isHdr = profile.pixelFormat == SFPixelP010 || profile.colourSpace != SFColourRec709;
    uint32_t codec = (allowHevc && isHdr) ? SFArchiveHEVC10 : SFArchiveH264;
    return SFEncoderForArchive(profile, codec, bitrate);
}

VTCompressionSessionRef SFEncoder(void) {
    return SFEncoderForProfile(SFDefaultBGRAProfile(), SFVideoRate, NO);
}

// Both paths settle on the movie queue. A synchronous error can arrive
// after VideoToolbox has already dispatched its callback to that queue.
static BOOL settleMovieFrame(NSInteger *pending, BOOL *settled) {
    if (*settled)
        return NO;
    *settled = YES;
    --*pending;
    return YES;
}

static BOOL movieEncoderStalled(NSInteger pending, uint64_t progress, uint64_t now) {
    // The stream rejects a full second without pictures. Reserve time for
    // the rehearsal to bring up a replacement and produce its first IDR.
    // A camera switch or late adoption can jump PTS almost instantly.
    return pending > 0 && now >= progress && now - progress >= 400 * NSEC_PER_MSEC;
}

bool sf_movie_low_space_selftest(SFRelay *relay) {
    return [SFMovie verifyLowSpace:relay];
}

bool sf_movie_flight_selftest(void) {
    NSInteger pending = 2;
    BOOL failed = NO, successful = NO;
    if (!settleMovieFrame(&pending, &failed) || settleMovieFrame(&pending, &failed) ||
        pending != 1 || !settleMovieFrame(&pending, &successful) || pending != 0)
        return false;
    uint64_t submitted = NSEC_PER_SEC, deadline = submitted + 400 * NSEC_PER_MSEC;
    return [SFMovieFile verifyClosing] && [SFMovie verifyOpeningCancellation] &&
           [SFMovie verifyWriterPressure] && [SFMovie verifyRetiringStop] &&
           [SFMovie verifyBoundedStop] &&
           !movieEncoderStalled(16, submitted, deadline - 1) &&
           !movieEncoderStalled(0, submitted, deadline) &&
           movieEncoderStalled(12, submitted, deadline) &&
           movieEncoderStalled(16, submitted, deadline);
}

// Hardware H.264 samples pass through the writer unchanged. Its audio input
// converts PCM to AAC. Both tracks retain the source session's clock.
@implementation SFMovie {
    VTCompressionSessionRef _encoder;
    dispatch_queue_t _queue;
    NSURL *_url, *_mirrorDir;
    SFMovieFile *_file, *_mirrorFile;
    SFRelay *_retiringRehearsal;
    dispatch_block_t _stopAfterPictures;
    NSUInteger _fileAudio, _fileSamples, _fileVideo, _fileBytes;
    NSUInteger _mirrorAudio, _mirrorSamples, _mirrorVideo, _mirrorBytes;
    double _fileDeadline;
    BOOL _watchingFile, _mirrorFailed;
    void (^_fileDone)(void);
    SFLowerThird *_lowerThird;
    SFTitleTally *_titleTally;
    id _programmeCard; // ARC retains the immutable CVPixelBuffer.
    NSMutableArray *_pendingAudio;
    int64_t _pendingAudioSamples;
    CMTime _sourceOrigin, _lastVideo, _lastAudio;
    uint64_t _progress;
    int64_t _rehearsalSlot;
    SFMovieOpening *_opening;
    SFVideoProfile _profile;
    SFRecordConfig _config;
    NSString *_extension;
    uint64_t _partMaxBytes;
    BOOL _decoupledRelay, _shareMovieSamples;
    id _openingImages[SFOpeningPictures];
    CMTime _openingTimes[SFOpeningPictures], _openingDurations[SFOpeningPictures];
    NSUInteger _openingCount;
    NSInteger _inFlight;
    BOOL _withAudio, _encoded, _encoderFailed;
}

- (instancetype)initAudio:(BOOL)audio queue:(dispatch_queue_t)queue relay:(SFRelay *)relay {
    if (!(self = [super init]))
        return nil;
    _queue = queue;
    _relay = relay;
    _profile = SFDefaultBGRAProfile();
    _config = SFDefaultRecordConfig(_profile);
    _extension = @"mp4";
    _partMaxBytes = _config.partMaxBytes;
    _shareMovieSamples = relay && !relay.adaptive;
    _withAudio = audio;
    _pendingAudio = [NSMutableArray array];
    _origin = _sourceOrigin = _lastVideo = _lastAudio = kCMTimeInvalid;
    _rehearsalSlot = -1;
    return self;
}

- (instancetype)initAt:(NSURL *)url audio:(BOOL)audio queue:(dispatch_queue_t)queue
         openingFault:(SFProblem)fault relay:(SFRelay *)relay {
    return [self initAt:url audio:audio queue:queue openingFault:fault relay:relay
                profile:SFDefaultBGRAProfile()];
}

- (instancetype)initAt:(NSURL *)url audio:(BOOL)audio queue:(dispatch_queue_t)queue
         openingFault:(SFProblem)fault relay:(SFRelay *)relay profile:(SFVideoProfile)profile {
    SFVideoProfile valid = SFProfileValid(profile) ? profile : SFDefaultBGRAProfile();
    return [self initAt:url audio:audio queue:queue openingFault:fault relay:relay
                profile:valid config:SFDefaultRecordConfig(valid) mirrorDir:nil];
}

- (instancetype)initAt:(NSURL *)url
                 audio:(BOOL)audio
                 queue:(dispatch_queue_t)queue
          openingFault:(SFProblem)fault
                 relay:(SFRelay *)relay
               profile:(SFVideoProfile)profile
                config:(SFRecordConfig)config
             mirrorDir:(NSURL *)mirrorDir {
    if (!(self = [self initAudio:audio queue:queue relay:relay]))
        return nil;
    _profile = SFProfileValid(profile) ? profile : SFDefaultBGRAProfile();
    if (config.codec > SFArchiveProRes422)
        config = SFDefaultRecordConfig(_profile);
    _config = config;
    _extension = (config.codec >= SFArchiveProRes422Proxy) ? @"mov" : @"mp4";
    _partMaxBytes =
        config.partMaxBytes ? config.partMaxBytes : (uint64_t)3500 * 1024 * 1024;
    _mirrorDir = mirrorDir;
    SFVideoProfile feedProfile =
        SFProfileValid(config.streamProfile) ? config.streamProfile : _profile;
    BOOL feedHdr = (feedProfile.pixelFormat == SFPixelP010 ||
                    feedProfile.colourSpace != SFColourRec709);
    if (feedHdr) {
        feedProfile.pixelFormat = SFPixelNV12;
        feedProfile.colourSpace = SFColourRec709;
    }
    BOOL captureHdr = (_profile.pixelFormat == SFPixelP010 ||
                       _profile.colourSpace != SFColourRec709);
    BOOL exactH264Match =
        (config.codec == SFArchiveH264 && config.streamCodec == SFStreamH264 && !captureHdr &&
         feedProfile.width == _profile.width && feedProfile.height == _profile.height &&
         feedProfile.fpsNum == _profile.fpsNum && feedProfile.fpsDen == _profile.fpsDen);
    _decoupledRelay = !exactH264Match;
    if (relay)
        relay.profile = feedProfile;
    BOOL adaptive = relay.adaptive;
    _shareMovieSamples = relay != nil && !adaptive && !_decoupledRelay;
    if (fault == SFHardware && !relay) {
        [self encoderFailed:SFHardware];
        return self;
    }
    _url = url;
    if (fault == SFWrite)
        [self movieFailed:SFWrite];
    BOOL stream = relay != nil;
    SFVideoProfile localProfile = _profile;
    uint32_t localCodec = config.codec;
    uint32_t localRate = config.bitrateBps;
    uint32_t streamRate =
        relay.initialBitrate ? relay.initialBitrate : SFDefaultBitrateForProfile(feedProfile);
    BOOL streamHevc = relay.preferHevc;
    [self prepare:^(SFMovieOpening *job) {
        if (fault != SFHardware)
            job->local = SFEncoderForArchive(localProfile, localCodec, localRate);
        if (stream && (adaptive || !job->local || self->_decoupledRelay) &&
            !atomic_load(&job->cancelled))
            job->feed = SFEncoderForProfile(feedProfile, streamRate, streamHevc);
    }];
    return self;
}

- (void)cancelOpening {
    if (!_opening)
        return;
    atomic_store(&_opening->cancelled, true);
    _opening = nil;
    for (NSUInteger i = 0; i < _openingCount; ++i)
        _openingImages[i] = nil;
    _skipped += _openingCount;
    if (_relay.adaptive)
        [_relay skipOpeningPictures:_openingCount];
    // Do not attempt a synchronous cold start on the camera queue when
    // the hardware service is already unavailable.
    [_relay adoptOpeningEncoder:NULL];
    _openingCount = 0;
    [self encoderFailed:SFHardware];
}

- (BOOL)adopt:(SFMovieOpening *)job {
    if (!_opening || _opening != job)
        return NO;
    _opening = nil;
    _encoder = job->local;
    job->local = NULL;
    _hardware = _encoder != NULL;
    if (!_encoder)
        [self encoderFailed:SFHardware];
    if ((_relay.adaptive || !_encoder || _decoupledRelay) && [_relay adoptOpeningEncoder:job->feed])
        job->feed = NULL;
    for (NSUInteger i = 0; i < _openingCount; ++i) {
        if (!_problem)
            [self submitPicture:(__bridge CVPixelBufferRef)_openingImages[i]
                           time:_openingTimes[i] duration:_openingDurations[i]];
        _openingImages[i] = nil;
    }
    _openingCount = 0;
    // Opening pictures were submitted together only just now.
    _progress = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    return YES;
}

- (void)prepare:(void (^)(SFMovieOpening *))block {
    // Repeated start/stop during a system service outage must not create
    // unbounded workers. Never enqueue audio or capture objects on them.
    static dispatch_semaphore_t slots;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ slots = dispatch_semaphore_create(2); });
    SFMovieOpening *job = _opening = [SFMovieOpening new];
    if (dispatch_semaphore_wait(slots, DISPATCH_TIME_NOW)) {
        [self cancelOpening];
        return;
    }
    __weak SFMovie *movie = self;
    dispatch_queue_t queue = _queue;
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        @autoreleasepool {
            if (!atomic_load(&job->cancelled))
                block(job);
            if (!atomic_load(&job->cancelled))
                dispatch_async(queue, ^{ [movie adopt:job]; });
            dispatch_semaphore_signal(slots);
        }
    });
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC), queue, ^{
        [movie cancelOpening];
    });
}

// A local file fault must not end a healthy WAV or server broadcast.
- (void)movieFailed:(SFProblem)problem {
    if (_withAudio) {
        if (!_movieIssue)
            _movieIssue = 1;
    } else {
        _problem = problem;
    }
}

// Later callbacks from this encoder may depend on an unavailable picture.
// A rehearsal can use the relay's separate encoder from its next keyframe.
// The WAV and the public encoder keep receiving the original sample clock.
- (void)encoderFailed:(SFProblem)problem {
    _encoderFailed = YES;
    if (!_withAudio)
        _problem = problem;
    else if (!_movieIssue)
        _movieIssue = 4;
}

// The camera queue owns all counts, deadlines and take status. The one
// outstanding timer retains only a weak reference to this particular movie.
- (void)fileFinished:(BOOL)complete {
    if (!_file)
        return; // A timed-out writer returned after its take was released.
    if (!complete && !_problem && !_movieIssue)
        [self movieFailed:SFWrite];
    _file = nil;
    _fileDeadline = 0;
    _fileAudio = _fileVideo = _fileBytes = _fileSamples = 0;
    void (^done)(void) = _fileDone;
    _fileDone = nil;
    if (done)
        done();
}

- (void)watchFile {
    if (_watchingFile || !_fileDeadline)
        return;
    double remaining = _fileDeadline - NSProcessInfo.processInfo.systemUptime;
    if (remaining <= 0) {
        [_file abandon];
        [self fileFinished:NO];
        return;
    }
    _watchingFile = YES;
    __weak SFMovie *movie = self;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(remaining * NSEC_PER_SEC)),
                   _queue, ^{
        SFMovie *owner = movie;
        if (owner) {
            owner->_watchingFile = NO;
            [owner watchFile];
        }
    });
}

- (void)fileProgress {
    if (_fileDone)
        return; // Acknowledgements cannot extend the finalisation deadline.
    _fileDeadline = (_fileAudio || _fileVideo) ? NSProcessInfo.processInfo.systemUptime + 4. : 0;
    [self watchFile];
}

- (void)writeMirrorSample:(CMSampleBufferRef)sample audio:(BOOL)audio {
    if (!_mirrorDir || _mirrorFailed)
        return;
    if (!_mirrorFile) {
        _mirrorFile = [[SFMovieFile alloc] initInDir:_mirrorDir
                                           extension:_extension
                                        partMaxBytes:_partMaxBytes
                                               audio:_withAudio
                                               stall:SFWriterNormal];
        if (!_mirrorFile) {
            _mirrorFailed = YES;
            return;
        }
        _mirrorFile.fpsNum = _profile.fpsNum ? _profile.fpsNum : 30;
        _mirrorFile.fpsDen = _profile.fpsDen ? _profile.fpsDen : 1;
    }
    CMBlockBufferRef data = CMSampleBufferGetDataBuffer(sample);
    size_t bytes = data ? CMBlockBufferGetDataLength(data) : 0;
    NSUInteger frames = audio ? CMSampleBufferGetNumSamples(sample) : 0;
    if (!bytes || bytes > 64 * 1024 * 1024 - _mirrorBytes || (audio && _mirrorAudio >= 512) ||
        frames > 48000 - _mirrorSamples || (!audio && _mirrorVideo >= 90)) {
        _mirrorFailed = YES;
        [_mirrorFile abandon];
        _mirrorFile = nil;
        return;
    }
    _mirrorBytes += bytes;
    _mirrorSamples += frames;
    if (audio)
        _mirrorAudio++;
    else
        _mirrorVideo++;
    CMTime origin = _origin;
    dispatch_queue_t queue = _queue;
    __weak SFMovie *movie = self;
    [_mirrorFile append:sample audio:audio origin:origin completion:^(SFProblem result) {
        dispatch_async(queue, ^{
            SFMovie *owner = movie;
            if (!owner || !owner->_mirrorFile)
                return;
            owner->_mirrorBytes -= bytes;
            owner->_mirrorSamples -= frames;
            if (audio)
                owner->_mirrorAudio--;
            else
                owner->_mirrorVideo--;
            if (result != SFOK) {
                owner->_mirrorFailed = YES;
                [owner->_mirrorFile abandon];
                owner->_mirrorFile = nil;
            }
        });
    }];
}

- (void)writeSample:(CMSampleBufferRef)sample audio:(BOOL)audio {
    if (!_file) {
        _file = [[SFMovieFile alloc] initInDir:_url
                                     extension:_extension
                                  partMaxBytes:_partMaxBytes
                                         audio:_withAudio
                                         stall:_simulateWriterStall];
        if (!_file) {
            [self movieFailed:SFOverrun];
            return;
        }
        _file.fpsNum = _profile.fpsNum ? _profile.fpsNum : 30;
        _file.fpsDen = _profile.fpsDen ? _profile.fpsDen : 1;
    }
    // WAV-first protection: shed local video if disk stalls accumulate.
    if (_withAudio && !audio && _fileVideo >= 150) {
        [self movieFailed:SFOverrun];
        return;
    }
    // Bounded RAM buffer absorbs SD card wear-levelling pauses up to 128 MiB / 180 frames.
    CMBlockBufferRef data = CMSampleBufferGetDataBuffer(sample);
    size_t bytes = data ? CMBlockBufferGetDataLength(data) : 0;
    NSUInteger frames = audio ? CMSampleBufferGetNumSamples(sample) : 0;
    if (!bytes || bytes > 128 * 1024 * 1024 - _fileBytes || (audio && _fileAudio >= 1024) ||
        frames > 96000 - _fileSamples || (!audio && _fileVideo >= 180)) {
        [self movieFailed:SFOverrun];
        return;
    }
    _fileBytes += bytes;
    _fileSamples += frames;
    if (audio)
        _fileAudio++;
    else
        _fileVideo++;
    if (!_fileDeadline)
        [self fileProgress];
    CMTime pts = CMSampleBufferGetPresentationTimeStamp(sample);
    CMTime origin = _origin;
    dispatch_queue_t queue = _queue;
    __weak SFMovie *movie = self;
    [_file append:sample audio:audio origin:origin completion:^(SFProblem result) {
        dispatch_async(queue, ^{
            SFMovie *owner = movie;
            if (!owner || !owner->_file)
                return;
            owner->_fileBytes -= bytes;
            owner->_fileSamples -= frames;
            if (audio)
                owner->_fileAudio--;
            else
                owner->_fileVideo--;
            if (result != SFOK) {
                if (!owner->_problem && !owner->_movieIssue)
                    [owner movieFailed:result];
            } else if (audio) {
                owner->_audioBuffers++;
            } else {
                owner->_frames++;
                if (!owner->_withAudio)
                    owner->_milliseconds = CMTimeConvertScale(CMTimeSubtract(pts, origin), 1000,
                                                               kCMTimeRoundingMethod_Default).value;
            }
            [owner fileProgress];
        });
    }];
}

- (void)finishFile:(void (^)(void))done {
    if (_mirrorFile) {
        SFMovieFile *mirror = _mirrorFile;
        _mirrorFile = nil;
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
            [mirror finish:^(BOOL _unused) { (void)_unused; }];
        });
    }
    if (!_file) {
        done();
        return;
    }
    _fileDone = [done copy];
    double deadline = NSProcessInfo.processInfo.systemUptime + 4.;
    // Stop cannot buy another four seconds for an already retired writer.
    if (_fileDeadline && (_movieIssue || _problem))
        deadline = MIN(deadline, _fileDeadline);
    _fileDeadline = deadline;
    [self watchFile];
    dispatch_queue_t queue = _queue;
    __weak SFMovie *movie = self;
    [_file finish:^(BOOL complete) {
        dispatch_async(queue, ^{ [movie fileFinished:complete]; });
    }];
}

- (void)endTitle {
    [_titleTally update:SFTitleEnded];
    _titleTally = nil;
    [_lowerThird clear];
}

- (void)setSceneCard:(id)card {
    // Never restore an old artist name on a later camera cut.
    if (card)
        [self endTitle];
    _programmeCard = card;
}

- (void)setTitle:(NSString *)title detail:(NSString *)detail fade:(BOOL)fade
           tally:(SFTitleTally *)tally {
    if (_problem || _programmeCard || !title.length) {
        [self endTitle];
        [tally update:SFTitleEnded];
        return;
    }
    [_titleTally update:SFTitleEnded];
    _titleTally = tally;
    if (!_lowerThird)
        _lowerThird = [[SFLowerThird alloc] initWithQueue:_queue];
    [_lowerThird setTitle:title detail:detail fade:fade];
}

- (void)finishMaster:(BOOL)clean {
    if (_master) {
        studio_pcm_end(_master, clean);
        _master = NULL;
    }
}

- (void)dealloc {
    [_file abandon];
    [_mirrorFile abandon];
    if (_opening)
        atomic_store(&_opening->cancelled, true);
    SFRetireEncoder(_encoder, NO);
    [self finishMaster:NO];
    [self endTitle];
    [_lowerThird invalidate];
}

- (void)savePCM:(CMSampleBufferRef)sample sourceTime:(CMTime)sourcePts {
    if (!_master)
        return;
    CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sample);
    size_t length = CMBlockBufferGetDataLength(block);
    char *bytes = NULL;
    size_t contiguous = 0;
    __attribute__((objc_precise_lifetime)) NSMutableData *copy = nil;
    if (CMBlockBufferGetDataPointer(block, 0, &contiguous, NULL, &bytes) || contiguous < length) {
        copy = [NSMutableData dataWithLength:length];
        if (CMBlockBufferCopyDataBytes(block, 0, length, copy.mutableBytes)) {
            [self finishMaster:NO];
            return;
        }
        bytes = copy.mutableBytes;
    }
    // Measure capture time relative to the original source stamp. Subtracting
    // the rounded programme origin can turn a clock tick into a one-frame gap.
    CMTime elapsed = CMTimeSubtract(sourcePts, _sourceOrigin);
    CMTime scaled = CMTimeConvertScale(elapsed, 48000, kCMTimeRoundingMethod_Default);
    int64_t start = CMTIME_IS_NUMERIC(scaled) ? scaled.value : INT64_MIN;
    SFPCMResult result = studio_pcm(_master, start, bytes, length);
    if (result == SFPCMFailed) {
        [self finishMaster:NO]; // Keep a working movie as the remaining local copy.
    } else if (result == SFPCMSlow || result == SFPCMLow) {
        if (!_movieIssue || result == SFPCMLow)
            _movieIssue = result;
    }
}

- (void)appendAudio:(CMSampleBufferRef)sample {
    if (!_relay.adaptive)
        [_relay offer:sample audio:YES origin:_origin];
    if (_problem || _movieIssue)
        return;
    [self writeSample:sample audio:YES];
    [self writeMirrorSample:sample audio:YES];
}

- (void)drainPendingAudio {
    if (_pendingAudio.count) {
        for (id audio in _pendingAudio)
            [self appendAudio:(__bridge CMSampleBufferRef)audio];
        [_pendingAudio removeAllObjects];
        _pendingAudioSamples = 0;
    }
}

- (void)finishPictureTail {
    if (_retiringRehearsal) {
        [_retiringRehearsal finishForLowSpace];
        _retiringRehearsal = nil;
    }
    dispatch_block_t stop = _stopAfterPictures;
    _stopAfterPictures = nil;
    if (stop)
        stop();
}

- (void)retireRehearsal {
    // Freeze both input clocks now. Only accept callbacks from the shared
    // encoder's already submitted pictures until the last one or a deadline.
    _retiringRehearsal = _relay;
    _relay = nil;
    if (!_inFlight || _encoderFailed) {
        [self finishPictureTail];
        return;
    }
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, SFRehearsalGrace), _queue, ^{
        if (self->_retiringRehearsal) {
            if (self->_inFlight)
                [self encoderFailed:SFHardware];
            [self finishPictureTail];
        }
    });
}

- (int64_t)videoPending {
    // Once the local movie retires, future encoder callbacks can go only
    // to the rehearsal. Do not count those as unwritten MP4 pictures.
    return _fileVideo + ((_movieIssue || _problem) ? 0 : _inFlight + _openingCount);
}

- (void)audio:(CMSampleBufferRef)sample sourceTime:(CMTime)sourcePts {
    if (!_withAudio || _problem)
        return;
    CMTime pts = CMSampleBufferGetPresentationTimeStamp(sample);
    if (!CMTIME_IS_NUMERIC(pts)) {
        _problem = SFTiming;
        return;
    }
    if (!CMTIME_IS_VALID(_origin)) {
        _origin = pts;
        _sourceOrigin = CMTIME_IS_NUMERIC(sourcePts) ? sourcePts : pts;
    }
    if (CMTimeCompare(pts, _origin) < 0)
        return;
    if (CMTIME_IS_VALID(_lastAudio) && CMTimeCompare(pts, _lastAudio) <= 0) {
        _problem = SFTiming;
        return;
    }
    _lastAudio = pts;
    CMTime audioElapsed = CMTimeSubtract(pts, _origin);
    _masterFrame = CMTimeConvertScale(audioElapsed, 48000, kCMTimeRoundingMethod_Default).value;
    _milliseconds = CMTimeConvertScale(audioElapsed, 1000, kCMTimeRoundingMethod_Default).value;
    [self savePCM:sample sourceTime:sourcePts];
    if (_simulateLowSpace && _milliseconds >= 2600)
        _movieIssue = SFPCMLow;
    // Arm before releasing any queued opening sound. A pending compressed
    // picture may fail to join or leave the relay queue during this handoff.
    if (_movieIssue == SFPCMLow && _relay && !_relay.adaptive)
        [_relay beginPictureTail];
    // The public encoder and optional SRT copy must never wait for the
    // first local video callback. Ordered delivery is handled downstream.
    if (_relay.adaptive)
        [_relay offer:sample audio:YES origin:_origin];
    if (!_encoded && !_movieIssue) {
        int64_t samples = CMSampleBufferGetNumSamples(sample);
        if (_pendingAudio.count >= 1024 || _pendingAudioSamples + samples > 48000 * 2) {
            [self movieFailed:SFOverrun];
            [self drainPendingAudio];
            [self appendAudio:sample];
            return;
        }
        _pendingAudioSamples += samples;
        [_pendingAudio addObject:(__bridge id)sample];
    } else {
        [self drainPendingAudio];
        [self appendAudio:sample];
    }
    // Include every opening block and this last accepted block. Only a
    // private rehearsal competes for the local drive's remaining space.
    if (_movieIssue == SFPCMLow && _relay && !_relay.adaptive)
        [self retireRehearsal];
}

- (void)encoded:(CMSampleBufferRef)sample {
    _encoded = YES;
    if (_problem)
        return;
    if (_shareMovieSamples)
        [(_relay ?: _retiringRehearsal) offer:sample audio:NO origin:_origin];
    if (!_movieIssue) {
        if (_simulateMovieFailure && _milliseconds >= 2000)
            [self movieFailed:SFWrite];
        else {
            [self writeSample:sample audio:NO];
            [self writeMirrorSample:sample audio:NO];
        }
    }
    [self drainPendingAudio];
}

- (void)video:(CVPixelBufferRef)pixel time:(CMTime)pts duration:(CMTime)duration {
    if (_problem)
        return;
    if (!CMTIME_IS_NUMERIC(pts)) {
        if (!_withAudio)
            _problem = SFTiming;
        return;
    }
    if (_withAudio) {
        if (!CMTIME_IS_VALID(_origin) || CMTimeCompare(pts, _origin) < 0)
            return;
        if (CMTIME_IS_VALID(_lastVideo) && CMTimeCompare(pts, _lastVideo) <= 0)
            return;
    } else {
        if (CMTIME_IS_VALID(_lastVideo) && CMTimeCompare(pts, _lastVideo) <= 0) {
            _problem = SFTiming;
            return;
        }
        if (!CMTIME_IS_VALID(_origin))
            _origin = pts;
    }
    _lastVideo = pts;
    if (_config.avSyncOffsetMs != 0) {
        pts = CMTimeAdd(pts, CMTimeMake(_config.avSyncOffsetMs, 1000));
        if (_withAudio && CMTimeCompare(pts, _origin) < 0)
            return;
    }
    // A rehearsal normally uses these same encoded pictures. Skip
    // collisions on its millisecond clock before creating a reference
    // picture. Throwing away a compressed sample would corrupt the GOP.
    if (_relay && !_relay.adaptive) {
        CMTime elapsed = CMTimeConvertScale(CMTimeSubtract(pts, _origin), 1000,
                                            kCMTimeRoundingMethod_Default);
        int64_t slot = SFRelayPictureSlot(elapsed.value, _withAudio, _rehearsalSlot >= 0,
                                          _rehearsalSlot);
        if (!CMTIME_IS_NUMERIC(elapsed) || slot <= _rehearsalSlot) {
            _skipped++;
            return;
        }
        _rehearsalSlot = slot;
    }
    uint64_t now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    if (!_encoderFailed && !_retiringRehearsal &&
        ((_simulateEncoderFailure && _milliseconds >= 1000) ||
         movieEncoderStalled(_inFlight, _progress, now)))
        [self encoderFailed:SFHardware];
    BOOL localPaused = _encoderFailed || (_movieIssue && (!_relay || _relay.adaptive || _decoupledRelay));
    BOOL localEncode = !localPaused && _inFlight < 16 && !_simulateBusy;
    BOOL relayEncode = _relay && (_relay.adaptive || _encoderFailed || _decoupledRelay);
    CVPixelBufferRef composited =
        !_programmeCard && (localEncode || relayEncode) ? [_lowerThird composite:pixel at:pts] : NULL;
    if (_titleTally && (localEncode || relayEncode)) {
        SFTitleState state = _lowerThird.fading ? SFTitleFading : SFTitleApplied;
        [_titleTally update:composited ? state : SFTitleBypassed];
    }
    CVPixelBufferRef programme = _programmeCard ? (__bridge CVPixelBufferRef)_programmeCard
                                               : (composited ? composited : pixel);
    if (!_opening)
        [self submitPicture:programme time:pts duration:duration];
    else if (_openingCount == SFOpeningPictures) {
        // Preserve the opening pair and the newest programme picture.
        // Anchor the remaining slot near halfway through the one-second
        // preparation limit to avoid a single long jump on adoption.
        const NSUInteger last = SFOpeningPictures - 1, middle = last - 1;
        if (CMTimeCompare(CMTimeSubtract(_openingTimes[last], _openingTimes[0]),
                          CMTimeMake(1, 2)) <= 0) {
            _openingImages[middle] = _openingImages[last];
            _openingTimes[middle] = _openingTimes[last];
            _openingDurations[middle] = _openingDurations[last];
        }
        _openingImages[last] = (__bridge id)programme;
        _openingTimes[last] = pts;
        _openingDurations[last] = duration;
        _skipped++;
        if (_relay.adaptive)
            [_relay skipOpeningPictures:1];
    } else {
        // Freeze the actual programme selection at capture time. A cut or
        // title change during startup must never reveal another picture.
        _openingImages[_openingCount] = (__bridge id)programme;
        _openingTimes[_openingCount] = pts;
        _openingDurations[_openingCount++] = duration;
    }
    if (composited)
        CVPixelBufferRelease(composited);
}

- (void)submitPicture:(CVPixelBufferRef)programme time:(CMTime)pts duration:(CMTime)duration {
    BOOL localPaused = _encoderFailed || (_movieIssue && (!_relay || _relay.adaptive || _decoupledRelay));
    BOOL localEncode = !localPaused && _inFlight < 16 && !_simulateBusy;
    BOOL relayEncode = _relay && (_relay.adaptive || _encoderFailed || _decoupledRelay);
    if (relayEncode)
        [_relay video:programme time:pts duration:duration origin:_origin];
    if (localPaused) {
        CMTime elapsed = CMTimeSubtract(pts, _origin);
        if (!_withAudio)
            _milliseconds = CMTimeConvertScale(elapsed, 1000, kCMTimeRoundingMethod_Default).value;
        return;
    }
    // An occupied local encoder need not end the WAV or interfere with
    // the independent server encoder. Keep the original media clock.
    if (!localEncode) {
        _skipped++;
        return;
    }
    if (!_inFlight)
        _progress = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    _inFlight++;
    if (_simulateEncoderStall && _milliseconds >= 1000)
        return; // Synthetic missing callback, including a successful submission.
    // Generated fixture only. Leave the last 300 ms of submitted H.264
    // outstanding at the cut while sound continues at its normal cadence.
    BOOL late = _simulateLowSpace && _milliseconds >= 2300;
    __block BOOL settled = NO;
    __weak SFMovie *owner = self;
    dispatch_queue_t queue = _queue;
    OSStatus result = VTCompressionSessionEncodeFrameWithOutputHandler(
        _encoder, programme, pts, duration, NULL, NULL,
        ^(OSStatus code, VTEncodeInfoFlags flags, CMSampleBufferRef sample) {
            if (sample)
                CFRetain(sample);
            dispatch_block_t deliver = ^{
                SFMovie *self = owner;
                if (self && settleMovieFrame(&self->_inFlight, &settled) && !self->_encoderFailed) {
                    self->_progress = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
                    if (code || !sample || (flags & kVTEncodeInfo_FrameDropped))
                        [self encoderFailed:SFOverrun];
                    else if (!self->_problem && !self->_encoderFailed)
                        [self encoded:sample];
                    if ((self->_retiringRehearsal || self->_stopAfterPictures) &&
                        (!self->_inFlight || self->_encoderFailed))
                        [self finishPictureTail];
                }
                if (sample)
                    CFRelease(sample);
            };
            if (late)
                dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 330 * NSEC_PER_MSEC), queue, deliver);
            else
                dispatch_async(queue, deliver);
        });
    if (result && settleMovieFrame(&_inFlight, &settled))
        [self encoderFailed:SFHardware];
}

- (void)sealMovie:(BOOL)clean completion:(void (^)(void))done {
    // The timer and the last callback race only on this queue. A callback
    // after timeout may settle its token but cannot reach any output again.
    if (_inFlight) {
        if (!_problem)
            [self encoderFailed:SFHardware];
        _encoderFailed = YES;
    }
    VTCompressionSessionRef encoder = _encoder;
    _encoder = NULL;
    SFRetireEncoder(encoder, !_encoderFailed && !_movieIssue && !_problem && clean);
    if (_movieIssue)
        [self drainPendingAudio];
    if (!_problem && !_movieIssue &&
        ((!_frames && !_fileVideo) || (_withAudio && !_audioBuffers && !_fileAudio)))
        _problem = SFNoMedia;
    if (!_withAudio || !_relay.adaptive)
        [_relay finish:clean && !_problem];
    [self endTitle];
    [_lowerThird invalidate];
    _lowerThird = nil;
    [self finishFile:done];
}

- (void)finishClean:(BOOL)clean completion:(void (^)(void))done {
    if (_retiringRehearsal) {
        // The WAV is already draining. A simultaneous Stop must neither
        // discard the final pictures nor wait in CompleteFrames for a
        // callback that might never come. Reuse the existing deadline.
        __weak SFMovie *movie = self;
        _stopAfterPictures = ^{ [movie finishClean:clean completion:done]; };
        return;
    }
    [self cancelOpening];
    // A public feed already has all of its PCM and its own video encoder.
    // It must not wait behind even one missing local picture at Stop.
    if (_withAudio && _relay.adaptive)
        [_relay finish:clean && !_problem];
    else if (clean && !_problem)
        [_relay beginPictureTail];
    BOOL needsPicture = !_movieIssue || (_relay && !_relay.adaptive);
    if (needsPicture && _inFlight && !_encoderFailed && !_problem &&
        !movieEncoderStalled(_inFlight, _progress, clock_gettime_nsec_np(CLOCK_UPTIME_RAW))) {
        __weak SFMovie *movie = self;
        _stopAfterPictures = ^{ [movie sealMovie:clean completion:done]; };
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, SFRehearsalGrace), _queue, ^{
            if (self->_stopAfterPictures)
                [self finishPictureTail];
        });
        return;
    }
    [self sealMovie:clean completion:done];
}

+ (BOOL)verifyWriterPressure {
    dispatch_queue_t queue = dispatch_queue_create("studio.test.movie.progress", DISPATCH_QUEUE_SERIAL);
    SFMovie *movie = [[SFMovie alloc] initAudio:YES queue:queue relay:nil];
    __block BOOL ok = NO;
    dispatch_sync(queue, ^{
        // Encoder pressure and file pressure have different owners. One
        // frame on the file queue cannot exhaust the full encoder budget.
        movie->_origin = movie->_lastVideo = kCMTimeZero;
        movie->_inFlight = 15;
        movie->_fileVideo = 1;
        movie->_simulateBusy = YES;
        movie->_progress = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        [movie video:NULL time:CMTimeMake(1, 1) duration:CMTimeMake(1, 30)];
        ok = !movie.movieIssue && !movie.problem && movie.videoPending == 16 && movie.skipped == 1;
        [movie movieFailed:SFWrite];
        ok = ok && movie.videoPending == 1;
    });
    return ok;
}

+ (BOOL)verifyRetiringStop {
    dispatch_queue_t queue = dispatch_queue_create("studio.test.low.stop", DISPATCH_QUEUE_SERIAL);
    dispatch_semaphore_t finished = dispatch_semaphore_create(0);
    SFRelay *relay = [[SFRelay alloc] initWithOwner:NULL];
    SFMovie *movie = [[SFMovie alloc] initAudio:YES queue:queue relay:relay];
    __block BOOL deferred = NO;
    dispatch_sync(queue, ^{
        movie->_movieIssue = SFPCMLow;
        movie->_inFlight = 1; // No callback will arrive for this frame.
        [movie retireRehearsal];
        [movie finishClean:YES completion:^{ dispatch_semaphore_signal(finished); }];
        deferred = movie->_stopAfterPictures && !movie->_encoderFailed;
    });
    if (dispatch_semaphore_wait(finished, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)))
        return NO;
    return deferred && movie->_encoderFailed && !movie->_retiringRehearsal &&
           !movie->_stopAfterPictures && movie.movieIssue == SFPCMLow && !movie.problem;
}

+ (BOOL)verifyBoundedStop {
    dispatch_queue_t queue = dispatch_queue_create("studio.test.stop", DISPATCH_QUEUE_SERIAL);
    for (int scenario = 0; scenario < 3; ++scenario) {
        dispatch_semaphore_t finished = dispatch_semaphore_create(0);
        SFRelay *relay = [[SFRelay alloc] initWithOwner:NULL];
        relay.adaptive = YES;
        relay.hasAudio = YES;
        SFMovie *movie = [[SFMovie alloc] initAudio:YES queue:queue relay:relay];
        __block BOOL deferred = NO;
        dispatch_sync(queue, ^{
            // Retired writer, already stalled, and one newly lost callback.
            movie->_movieIssue = scenario == 0 ? SFPCMSlow : 0;
            movie->_inFlight = 1;
            movie->_progress = scenario == 1 ? 0 : clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
            [movie finishClean:YES completion:^{ dispatch_semaphore_signal(finished); }];
            deferred = movie->_stopAfterPictures != nil;
        });
        if (deferred != (scenario == 2) ||
            dispatch_semaphore_wait(finished, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)) ||
            !movie->_encoderFailed || movie->_stopAfterPictures || movie.problem ||
            movie.movieIssue != (scenario == 0 ? SFPCMSlow : 4) || movie.videoPending)
            return NO;
    }
    return YES;
}

+ (BOOL)verifyLowSpace:(SFRelay *)relay {
    dispatch_queue_t queue = dispatch_queue_create("studio.test.low.movie", DISPATCH_QUEUE_SERIAL);
    SFMovie *movie = [[SFMovie alloc] initAudio:YES queue:queue relay:relay];
    __block BOOL ok = YES;
    dispatch_sync(queue, ^{
        for (int i = 0; i < 3; ++i) {
            CMSampleBufferRef audio = SFPulse(i);
            if (!audio) {
                ok = NO;
                break;
            }
            if (i == 2)
                movie->_movieIssue = SFPCMLow;
            [movie audio:audio sourceTime:CMTimeMake(i, 30)];
            CFRelease(audio);
            ok = ok && movie->_pendingAudio.count == (NSUInteger)(i == 2 ? 0 : i + 1);
            if (i == 0) {
                movie->_opening = [SFMovieOpening new];
                CVPixelBufferRef pixel = SFPattern(0);
                if (!pixel) {
                    ok = NO;
                    break;
                }
                int offsets[] = {10000, 10331, 10334};
                for (int j = 0; j < 3; ++j)
                    [movie video:pixel time:CMTimeMake(offsets[j], 10000) duration:CMTimeMake(1, 30)];
                CVPixelBufferRelease(pixel);
                ok = ok && movie.videoPending == 2 && movie.skipped == 1;
            }
        }
        ok = ok && !movie.relay && movie.masterFrame == 3200;
    });
    return ok;
}

+ (BOOL)verifyOpeningCancellation {
    dispatch_queue_t queue = dispatch_queue_create("studio.test.movie", DISPATCH_QUEUE_SERIAL);
    dispatch_semaphore_t started = dispatch_semaphore_create(0);
    dispatch_semaphore_t release = dispatch_semaphore_create(0);
    dispatch_semaphore_t returned = dispatch_semaphore_create(0);
    dispatch_semaphore_t finished = dispatch_semaphore_create(0);
    SFMovie *movie = [[SFMovie alloc] initAudio:YES queue:queue relay:nil];
    __block SFMovieOpening *job;
    __block BOOL cancelled = NO;
    dispatch_sync(queue, ^{
        [movie prepare:^(SFMovieOpening *task) {
            dispatch_semaphore_signal(started);
            dispatch_semaphore_wait(release, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
            cancelled = atomic_load(&task->cancelled);
            dispatch_semaphore_signal(returned);
        }];
        job = movie->_opening;
    });
    BOOL ok = job && !dispatch_semaphore_wait(started, dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC));
    __block BOOL buffered = NO;
    dispatch_sync(queue, ^{
        CVPixelBufferRef pixel = SFPattern(0);
        if (pixel) {
            for (int i = 0; i < 30; ++i) {
                CMSampleBufferRef audio = SFPulse(i);
                if (!audio)
                    break;
                [movie audio:audio sourceTime:CMTimeMake(i, 30)];
                CFRelease(audio);
                [movie video:pixel time:CMTimeMake(i, 30) duration:CMTimeMake(1, 30)];
            }
            CVPixelBufferRelease(pixel);
        }
        buffered = movie.videoPending == SFOpeningPictures && movie.skipped == 30 - SFOpeningPictures &&
                   movie.masterFrame == 29 * 1600 && movie->_pendingAudio.count == 30 &&
                   !CMTimeCompare(movie->_openingTimes[0], kCMTimeZero) &&
                   !CMTimeCompare(movie->_openingTimes[1], CMTimeMake(1, 30)) &&
                   !CMTimeCompare(movie->_openingTimes[2], CMTimeMake(15, 30)) &&
                   !CMTimeCompare(movie->_openingTimes[3], CMTimeMake(29, 30));
        [movie finishClean:YES completion:^{ dispatch_semaphore_signal(finished); }];
    });
    long pending = dispatch_semaphore_wait(finished, dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC));
    dispatch_semaphore_signal(release);
    if (dispatch_semaphore_wait(returned, dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC)))
        return NO;
    __block BOOL closed = NO;
    dispatch_sync(queue, ^{
        // A completion already in flight at stop must not install anything.
        closed = ![movie adopt:job] && !movie->_opening && !movie.videoPending &&
                 !movie->_pendingAudio.count &&
                 !movie->_openingImages[0] && movie.movieIssue == 4 && !movie.hardware;
    });
    return ok && buffered && !pending && closed && cancelled;
}
@end

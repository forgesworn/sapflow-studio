#import "Studio.h"
#import <stdatomic.h>

// Only the worker accesses these resources until it hands them to the
// camera queue. Cancellation never waits for a hardware service to return.
@interface SFMovieOpening : NSObject {
@public
    atomic_bool cancelled;
    VTCompressionSessionRef local, feed;
    AVAssetWriter *writer;
}
@end

@implementation SFMovieOpening
- (instancetype)init {
    if ((self = [super init]))
        atomic_init(&cancelled, false);
    return self;
}
- (void)dealloc {
    if (local) {
        VTCompressionSessionInvalidate(local);
        CFRelease(local);
    }
    if (feed) {
        VTCompressionSessionInvalidate(feed);
        CFRelease(feed);
    }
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
@end

VTCompressionSessionRef SFEncoder(void) {
    VTCompressionSessionRef encoder = NULL;
    NSDictionary *spec = @{
        (__bridge NSString *)kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder : @YES
    };
    NSDictionary *attributes =
        @{(NSString *)kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_32BGRA)};
    if (VTCompressionSessionCreate(NULL, SFWidth, SFHeight, kCMVideoCodecType_H264,
                                   (__bridge CFDictionaryRef)spec, (__bridge CFDictionaryRef)attributes,
                                   NULL, NULL, NULL, &encoder) != noErr)
        return NULL;
    NSDictionary *settings = @{
        (__bridge NSString *)kVTCompressionPropertyKey_RealTime : @YES,
        (__bridge NSString *)kVTCompressionPropertyKey_AllowFrameReordering : @NO,
        (__bridge NSString *)kVTCompressionPropertyKey_AverageBitRate : @(SFVideoRate),
        (__bridge NSString *)kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration : @1,
        (__bridge NSString *)kVTCompressionPropertyKey_ExpectedFrameRate : @30
    };
    if (VTSessionSetProperties(encoder, (__bridge CFDictionaryRef)settings) ||
        VTCompressionSessionPrepareToEncodeFrames(encoder)) {
        VTCompressionSessionInvalidate(encoder);
        CFRelease(encoder);
        return NULL;
    }
    CFTypeRef hardware = NULL;
    OSStatus result = VTSessionCopyProperty(
        encoder, kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder, NULL, &hardware);
    BOOL active = !result && hardware && CFEqual(hardware, kCFBooleanTrue);
    if (hardware)
        CFRelease(hardware);
    if (!active) {
        VTCompressionSessionInvalidate(encoder);
        CFRelease(encoder);
        return NULL;
    }

    return encoder;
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

static BOOL movieEncoderStalled(NSInteger pending, CMTime submitted, CMTime pts) {
    return pending >= 16 && CMTIME_IS_NUMERIC(submitted) &&
           CMTimeCompare(CMTimeSubtract(pts, submitted), CMTimeMake(1, 1)) >= 0;
}

bool sf_movie_flight_selftest(void) {
    NSInteger pending = 2;
    BOOL failed = NO, successful = NO;
    if (!settleMovieFrame(&pending, &failed) || settleMovieFrame(&pending, &failed) ||
        pending != 1 || !settleMovieFrame(&pending, &successful) || pending != 0)
        return false;
    CMTime submitted = CMTimeMake(15, 30);
    return [SFMovie verifyOpeningCancellation] &&
           !movieEncoderStalled(16, submitted, CMTimeMake(44, 30)) &&
           !movieEncoderStalled(15, submitted, CMTimeMake(45, 30)) &&
           movieEncoderStalled(16, submitted, CMTimeMake(45, 30));
}

// Hardware H.264 samples pass through the writer unchanged. Its audio input
// converts PCM to AAC. Both tracks retain the source session's clock.
@implementation SFMovie {
    VTCompressionSessionRef _encoder;
    dispatch_queue_t _queue;
    AVAssetWriter *_writer;
    AVAssetWriterInput *_picture, *_sound;
    SFLowerThird *_lowerThird;
    SFTitleTally *_titleTally;
    id _programmeCard; // ARC retains the immutable CVPixelBuffer.
    NSMutableArray *_pendingAudio;
    int64_t _pendingAudioSamples;
    CMTime _sourceOrigin, _lastVideo, _lastAudio, _lastSubmission;
    SFMovieOpening *_opening;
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
    _withAudio = audio;
    _pendingAudio = [NSMutableArray array];
    _origin = _sourceOrigin = _lastVideo = _lastAudio = _lastSubmission = kCMTimeInvalid;
    return self;
}

- (instancetype)initAt:(NSURL *)url audio:(BOOL)audio queue:(dispatch_queue_t)queue
         openingFault:(SFProblem)fault relay:(SFRelay *)relay {
    if (!(self = [self initAudio:audio queue:queue relay:relay]))
        return nil;
    if (fault == SFHardware && !relay) {
        [self encoderFailed:SFHardware];
        return self;
    }
    BOOL stream = relay != nil, adaptive = relay.adaptive;
    [self prepare:^(SFMovieOpening *job) {
        if (fault != SFHardware)
            job->local = SFEncoder();
        if (stream && (adaptive || !job->local) && !atomic_load(&job->cancelled))
            job->feed = SFEncoder();
        if (job->local && fault != SFWrite && !atomic_load(&job->cancelled)) {
            job->writer = [AVAssetWriter assetWriterWithURL:url fileType:AVFileTypeMPEG4 error:NULL];
            job->writer.movieFragmentInterval = CMTimeMake(2, 1);
        }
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
    _writer = job->writer;
    if (!_encoder)
        [self encoderFailed:SFHardware];
    else if (!_writer)
        [self movieFailed:SFWrite];
    if ((_relay.adaptive || !_encoder) && [_relay adoptOpeningEncoder:job->feed])
        job->feed = NULL;
    for (NSUInteger i = 0; i < _openingCount; ++i) {
        if (!_problem)
            [self submitPicture:(__bridge CVPixelBufferRef)_openingImages[i]
                           time:_openingTimes[i] duration:_openingDurations[i]];
        _openingImages[i] = nil;
    }
    _openingCount = 0;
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

- (void)start:(CMSampleBufferRef)sample {
    _picture =
        [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeVideo
                                           outputSettings:nil
                                         sourceFormatHint:CMSampleBufferGetFormatDescription(sample)];
    _picture.expectsMediaDataInRealTime = YES;
    if (![_writer canAddInput:_picture]) {
        [self movieFailed:SFWrite];
        return;
    }
    [_writer addInput:_picture];
    if (_withAudio) {
        _sound = [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeAudio
                                                    outputSettings:@{
                                                        AVFormatIDKey : @(kAudioFormatMPEG4AAC),
                                                        AVSampleRateKey : @48000,
                                                        AVNumberOfChannelsKey : @2,
                                                        AVEncoderBitRateKey : @(SFMusicRate),
                                                        AVEncoderAudioQualityKey : @(AVAudioQualityMax)
                                                    }];
        _sound.expectsMediaDataInRealTime = YES;
        if (![_writer canAddInput:_sound]) {
            [self movieFailed:SFWrite];
            return;
        }
        [_writer addInput:_sound];
    }
    if (![_writer startWriting]) {
        [self movieFailed:SFWrite];
        return;
    }
    [_writer startSessionAtSourceTime:_origin];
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
    if (_opening)
        atomic_store(&_opening->cancelled, true);
    if (_encoder) {
        VTCompressionSessionInvalidate(_encoder);
        CFRelease(_encoder);
    }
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
        // The private rehearsal also writes to this drive. An adaptive
        // server broadcast never consumes the local audio reserve.
        if (result == SFPCMLow && _relay && !_relay.adaptive) {
            [_relay finish:YES];
            _relay = nil;
        }
    }
}

- (void)appendAudio:(CMSampleBufferRef)sample {
    if (!_relay.adaptive)
        [_relay offer:sample audio:YES origin:_origin];
    if (_problem || _movieIssue)
        return;
    if (!_sound.readyForMoreMediaData) {
        [self movieFailed:SFOverrun];
        return;
    }
    if (![_sound appendSampleBuffer:sample]) {
        [self movieFailed:SFWrite];
        return;
    }
    _audioBuffers++;
}

- (void)drainPendingAudio {
    if (_pendingAudio.count) {
        for (id audio in _pendingAudio)
            [self appendAudio:(__bridge CMSampleBufferRef)audio];
        [_pendingAudio removeAllObjects];
        _pendingAudioSamples = 0;
    }
}

- (int64_t)videoPending {
    return _inFlight + _openingCount;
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
}

- (void)encoded:(CMSampleBufferRef)sample {
    if (!_encoded && !_movieIssue)
        [self start:sample];
    _encoded = YES;
    if (_problem)
        return;
    if (!_relay.adaptive)
        [_relay offer:sample audio:NO origin:_origin];
    CMTime elapsed = CMTimeSubtract(CMSampleBufferGetPresentationTimeStamp(sample), _origin);
    if (!_withAudio)
        _milliseconds = CMTimeConvertScale(elapsed, 1000, kCMTimeRoundingMethod_Default).value;
    if (!_movieIssue) {
        if (!_picture.readyForMoreMediaData)
            [self movieFailed:SFOverrun];
        else if ((_simulateMovieFailure && _milliseconds >= 2000) ||
                 ![_picture appendSampleBuffer:sample])
            [self movieFailed:SFWrite];
        else
            _frames++;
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
    if (!_encoderFailed && ((_simulateEncoderFailure && _milliseconds >= 1000) ||
                            movieEncoderStalled(_inFlight, _lastSubmission, pts)))
        [self encoderFailed:SFHardware];
    BOOL localPaused = _encoderFailed || (_movieIssue && (!_relay || _relay.adaptive));
    BOOL localEncode = !localPaused && _inFlight < 16 && !_simulateBusy;
    BOOL relayEncode = _relay && (_relay.adaptive || _encoderFailed);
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
    BOOL localPaused = _encoderFailed || (_movieIssue && (!_relay || _relay.adaptive));
    BOOL localEncode = !localPaused && _inFlight < 16 && !_simulateBusy;
    BOOL relayEncode = _relay && (_relay.adaptive || _encoderFailed);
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
    _inFlight++;
    _lastSubmission = pts;
    __block BOOL settled = NO;
    OSStatus result = VTCompressionSessionEncodeFrameWithOutputHandler(
        _encoder, programme, pts, duration, NULL, NULL,
        ^(OSStatus code, VTEncodeInfoFlags flags, CMSampleBufferRef sample) {
            if (sample)
                CFRetain(sample);
            dispatch_async(self->_queue, ^{
                if (settleMovieFrame(&self->_inFlight, &settled)) {
                    if (code || !sample || (flags & kVTEncodeInfo_FrameDropped))
                        [self encoderFailed:SFOverrun];
                    else if (!self->_problem && !self->_encoderFailed)
                        [self encoded:sample];
                }
                if (sample)
                    CFRelease(sample);
            });
        });
    if (result && settleMovieFrame(&_inFlight, &settled))
        [self encoderFailed:SFHardware];
}

- (void)finishClean:(BOOL)clean completion:(void (^)(void))done {
    [self cancelOpening];
    if (_encoder) {
        // A failed generation may have stopped returning callbacks.
        // Its movie is already marked incomplete. Never wait for its
        // missing pictures before flushing the independent AAC relay.
        if (!_encoderFailed && VTCompressionSessionCompleteFrames(_encoder, kCMTimeInvalid) && !_problem)
            [self encoderFailed:SFHardware];
        VTCompressionSessionInvalidate(_encoder);
        CFRelease(_encoder);
        _encoder = NULL;
    }
    // Output callbacks have queued all remaining samples ahead of this block.
    dispatch_async(_queue, ^{
        if (self->_inFlight && !self->_problem)
            [self encoderFailed:SFHardware];
        if (self->_movieIssue)
            [self drainPendingAudio];
        if (!self->_problem && !self->_movieIssue &&
            (self->_inFlight || !self->_frames || (self->_withAudio && !self->_audioBuffers)))
            self->_problem = SFNoMedia;
        [self->_relay finish:clean && !self->_problem];
        [self endTitle];
        [self->_lowerThird invalidate];
        self->_lowerThird = nil;
        if (!self->_writer || self->_writer.status != AVAssetWriterStatusWriting) {
            if (!self->_problem && !self->_movieIssue)
                [self movieFailed:SFWrite];
            done();
            return;
        }
        [self->_picture markAsFinished];
        [self->_sound markAsFinished];
        [self->_writer finishWritingWithCompletionHandler:^{
            dispatch_async(self->_queue, ^{
                if (!self->_problem && !self->_movieIssue &&
                    self->_writer.status != AVAssetWriterStatusCompleted)
                    [self movieFailed:SFWrite];
                done();
            });
        }];
    });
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

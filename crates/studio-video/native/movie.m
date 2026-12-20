#import "Studio.h"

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

// Hardware H.264 samples pass through the writer unchanged. Its audio input
// converts PCM to AAC. Both tracks retain the source session's clock.
@implementation SFMovie {
    VTCompressionSessionRef _encoder;
    dispatch_queue_t _queue;
    AVAssetWriter *_writer;
    AVAssetWriterInput *_picture, *_sound;
    SFLowerThird *_lowerThird;
    NSMutableArray *_pendingAudio;
    int64_t _pendingAudioSamples;
    CMTime _lastVideo, _lastAudio;
    NSInteger _inFlight;
    BOOL _withAudio, _encoded;
}

- (instancetype)initAt:(NSURL *)url audio:(BOOL)audio queue:(dispatch_queue_t)queue {
    if (!(self = [super init]))
        return nil;
    _queue = queue;
    _withAudio = audio;
    _pendingAudio = [NSMutableArray array];
    _origin = _lastVideo = _lastAudio = kCMTimeInvalid;
    _problem = SFHardware;
    _encoder = SFEncoder();
    if (!_encoder)
        return self;
    _hardware = YES;
    _problem = SFWrite;
    _writer = [AVAssetWriter assetWriterWithURL:url fileType:AVFileTypeMPEG4 error:NULL];
    if (!_writer)
        return self;
    _writer.movieFragmentInterval = CMTimeMake(2, 1);
    _problem = SFOK;
    return self;
}

// A local file fault must not end a healthy WAV or server broadcast.
- (void)movieFailed:(SFProblem)problem {
    if (_withAudio)
        _movieIssue = 1;
    else
        _problem = problem;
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

- (void)setTitle:(NSString *)title detail:(NSString *)detail {
    if (_problem)
        return;
    BOOL hasTitle =
        title && [title stringByTrimmingCharactersInSet:
                            NSCharacterSet.whitespaceAndNewlineCharacterSet]
                     .length > 0;
    if (!hasTitle) {
        [_lowerThird clear];
        return;
    }
    if (!_lowerThird)
        _lowerThird = [[SFLowerThird alloc] initWithQueue:_queue];
    [_lowerThird setTitle:title detail:detail];
}

- (void)finishMaster:(BOOL)clean {
    if (_master) {
        studio_pcm_end(_master, clean);
        _master = NULL;
    }
}

- (void)dealloc {
    [self finishMaster:NO];
    [_lowerThird invalidate];
}

- (void)savePCM:(CMSampleBufferRef)sample {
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
    CMTime elapsed = CMTimeSubtract(CMSampleBufferGetPresentationTimeStamp(sample), _origin);
    int64_t start = CMTimeConvertScale(elapsed, 48000, kCMTimeRoundingMethod_Default).value;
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

- (void)audio:(CMSampleBufferRef)sample {
    if (!_withAudio || _problem)
        return;
    CMTime pts = CMSampleBufferGetPresentationTimeStamp(sample);
    if (!CMTIME_IS_NUMERIC(pts)) {
        _problem = SFTiming;
        return;
    }
    if (!CMTIME_IS_VALID(_origin))
        _origin = pts;
    if (CMTimeCompare(pts, _origin) < 0)
        return;
    if (CMTIME_IS_VALID(_lastAudio) && CMTimeCompare(pts, _lastAudio) <= 0) {
        _problem = SFTiming;
        return;
    }
    _lastAudio = pts;
    CMTime audioElapsed = CMTimeSubtract(pts, _origin);
    _milliseconds = CMTimeConvertScale(audioElapsed, 1000, kCMTimeRoundingMethod_Default).value;
    [self savePCM:sample];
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
    BOOL localPaused = _movieIssue && (!_relay || _relay.adaptive);
    BOOL localEncode = !localPaused && _inFlight < 16 && !_simulateBusy;
    BOOL relayEncode = _relay.adaptive;
    CVPixelBufferRef composited =
        (localEncode || relayEncode) ? [_lowerThird composite:pixel] : NULL;
    CVPixelBufferRef programme = composited ? composited : pixel;
    if (relayEncode)
        [_relay video:programme time:pts duration:duration origin:_origin];
    if (localPaused) {
        if (composited)
            CVPixelBufferRelease(composited);
        CMTime elapsed = CMTimeSubtract(pts, _origin);
        if (!_withAudio)
            _milliseconds = CMTimeConvertScale(elapsed, 1000, kCMTimeRoundingMethod_Default).value;
        return;
    }
    // An occupied local encoder need not end the WAV or interfere with
    // the independent server encoder. Keep the original media clock.
    if (!localEncode) {
        if (composited)
            CVPixelBufferRelease(composited);
        _skipped++;
        return;
    }
    _inFlight++;
    OSStatus result = VTCompressionSessionEncodeFrameWithOutputHandler(
        _encoder, programme, pts, duration, NULL, NULL,
        ^(OSStatus code, VTEncodeInfoFlags flags, CMSampleBufferRef sample) {
            if (sample)
                CFRetain(sample);
            dispatch_async(self->_queue, ^{
                self->_inFlight--;
                if (code || !sample || (flags & kVTEncodeInfo_FrameDropped)) {
                    self->_problem = SFOverrun;
                } else if (!self->_problem) {
                    [self encoded:sample];
                }
                if (sample)
                    CFRelease(sample);
            });
        });
    if (composited)
        CVPixelBufferRelease(composited);
    if (result) {
        _inFlight--;
        _problem = SFHardware;
    }
}

- (void)finishClean:(BOOL)clean completion:(void (^)(void))done {
    if (_encoder) {
        if (VTCompressionSessionCompleteFrames(_encoder, kCMTimeInvalid) && !_problem)
            _problem = SFHardware;
        VTCompressionSessionInvalidate(_encoder);
        CFRelease(_encoder);
        _encoder = NULL;
    }
    // Output callbacks have queued all remaining samples ahead of this block.
    dispatch_async(_queue, ^{
        [self->_relay finish:clean && !self->_problem && !self->_inFlight];
        [self->_lowerThird invalidate];
        self->_lowerThird = nil;
        if (!self->_problem && !self->_movieIssue &&
            (self->_inFlight || !self->_frames || (self->_withAudio && !self->_audioBuffers)))
            self->_problem = SFNoMedia;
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
@end

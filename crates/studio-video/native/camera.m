#import "Studio.h"
#import <Accelerate/Accelerate.h>

static double now(void) { return NSProcessInfo.processInfo.systemUptime; }

static NSArray<AVCaptureDevice *> *devices(BOOL audio) {
    NSArray *types;
    if (@available(macOS 14.0, *)) {
        types = audio ? @[ AVCaptureDeviceTypeMicrophone, AVCaptureDeviceTypeExternal ]
                      : @[ AVCaptureDeviceTypeBuiltInWideAngleCamera, AVCaptureDeviceTypeExternal ];
    } else {
        // The replacement names only exist from macOS 14.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        types = audio
                    ? @[ AVCaptureDeviceTypeBuiltInMicrophone, AVCaptureDeviceTypeExternalUnknown ]
                    : @[ AVCaptureDeviceTypeBuiltInWideAngleCamera, AVCaptureDeviceTypeExternalUnknown ];
#pragma clang diagnostic pop
    }
    return [AVCaptureDeviceDiscoverySession
               discoverySessionWithDeviceTypes:types
                                     mediaType:audio ? AVMediaTypeAudio : AVMediaTypeVideo
                                      position:AVCaptureDevicePositionUnspecified]
        .devices;
}

static AVCaptureDevice *selected(NSString *identifier, BOOL audio) {
    for (AVCaptureDevice *device in devices(audio)) {
        if ([device.uniqueID isEqualToString:identifier])
            return device;
    }
    return nil; // Never silently switch inputs.
}

char *sf_devices(void) {
    @autoreleasepool {
        NSMutableArray *list = [NSMutableArray array];
        for (int i = 0; i < 2; i++) {
            for (AVCaptureDevice *device in devices(i != 0)) {
                [list addObject:@{
                    @"id" : device.uniqueID,
                    @"name" : device.localizedName,
                    @"audio" : i ? @YES : @NO
                }];
            }
        }
        NSData *data = [NSJSONSerialization dataWithJSONObject:list options:0 error:NULL];
        return strdup([[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding].UTF8String
                          ?: "[]");
    }
}
void sf_free(char *text) { free(text); }

@interface SFCamera : NSObject <AVCaptureVideoDataOutputSampleBufferDelegate,
                                AVCaptureAudioDataOutputSampleBufferDelegate>
- (instancetype)initVideo:(NSString *)video audio:(NSString *)audio tone:(BOOL)tone;
- (void)record:(NSURL *)url relay:(SFRelay *)relay master:(void *)master;
- (void)resetSoundcheck;
- (void)close;
- (SFStatus)read:(uint8_t *)bytes after:(int64_t)previous;
@end

@implementation SFCamera {
    dispatch_queue_t _queue;
    dispatch_source_t _timer;
    AVCaptureSession *_capture;
    AVCaptureVideoDataOutput *_videoOutput;
    AVCaptureAudioDataOutput *_audioOutput;
    NSString *_camera, *_mic;
    SFMovie *_movie;
    SFStatus _state, _published;
    NSMutableData *_small, *_rgba;
    int64_t _testFrame;
    BOOL _closing, _exerciseEncoders;
    double _lastVideo, _lastAudio, _lastPreview, _lastClip;
}

- (instancetype)initVideo:(NSString *)video audio:(NSString *)audio tone:(BOOL)tone {
    if (!(self = [super init]))
        return nil;
    _camera = video;
    _mic = audio;
    _state.audio = _camera ? _mic != nil : tone;
    _small = [NSMutableData dataWithLength:SFPreviewBytes];
    _rgba = [NSMutableData dataWithLength:SFPreviewBytes];
    _queue = dispatch_queue_create("studio.camera", DISPATCH_QUEUE_SERIAL_WITH_AUTORELEASE_POOL);
    dispatch_async(_queue, ^{
        if (self->_camera)
            [self authorise:AVMediaTypeVideo];
        else
            [self beginTimer];
    });
    return self;
}

- (SFStatus)read:(uint8_t *)bytes after:(int64_t)previous {
    @synchronized(self) {
        if (bytes && _published.preview > previous)
            memcpy(bytes, _rgba.bytes, SFPreviewBytes);
        return _published;
    }
}

- (void)publish {
    _state.hardware = _movie.hardware;
    _state.movieIssue = _movie.movieIssue;
    _state.movieSkipped = _movie.skipped;
    _state.streamSkipped = _movie.relay.adaptive ? _movie.relay.skipped
                                               : (_movie.relay ? _movie.skipped : 0);
    _state.frames = _movie.frames;
    _state.milliseconds = _movie.milliseconds;
    _state.audioBuffers = _movie.audioBuffers;
    _state.recording = _movie && !_closing;
    @synchronized(self) {
        _published = _state;
    }
}

- (void)complete {
    if (!_state.problem)
        _state.problem = _movie.problem;
    _state.done = YES;
    [self publish];
}

- (void)stop:(SFProblem)problem {
    if (_closing)
        return;
    _closing = YES;
    _state.problem = problem;
    // No more input can arrive. Let the WAV drain independently of MP4 finalisation.
    [_movie finishMaster:problem == SFOK];
    [self publish];
    if (_timer) {
        dispatch_source_cancel(_timer);
        _timer = nil;
    }
    [_videoOutput setSampleBufferDelegate:nil queue:NULL];
    [_audioOutput setSampleBufferDelegate:nil queue:NULL];
    [_capture stopRunning];
    _capture = nil;
    if (_movie)
        [_movie finishClean:problem == SFOK completion:^{
            [self complete];
        }];
    else
        [self complete];
}

- (void)clearLevels {
    _state.soundcheck = (SFSoundcheck){0};
    _state.peak = _state.peakRight = _state.clips = 0;
    _lastClip = 0;
}

- (void)resetSoundcheck {
    dispatch_async(_queue, ^{
        if (!self->_movie && !self->_closing) {
            [self clearLevels];
            [self publish];
        }
    });
}

- (void)record:(NSURL *)url relay:(SFRelay *)relay master:(void *)master {
    dispatch_async(_queue, ^{
        if (self->_closing || self->_movie) {
            studio_pcm_end(master, false);
            return;
        }
        if (!self->_state.preview) {
            studio_pcm_end(master, false);
            [self stop:SFNoMedia];
            return;
        }
        self->_movie = [[SFMovie alloc] initAt:url audio:self->_state.audio queue:self->_queue];
        relay.hasAudio = self->_state.audio;
        self->_movie.relay = relay;
        self->_movie.master = master;
        if (!self->_camera && getenv("STUDIO_TEST_DRIVE"))
            self->_movie.simulateMovieFailure = !strcmp(getenv("STUDIO_TEST_DRIVE"), "movie");
        [self clearLevels];
        self->_exerciseEncoders = !self->_camera && getenv("STUDIO_TEST_ENCODER");
        if (self->_exerciseEncoders || (!self->_camera && getenv("STUDIO_TEST_LOSS")))
            self->_testFrame = 0; // Align generated faults to the take.
        if (self->_movie.problem)
            [self stop:self->_movie.problem];
        else
            [self publish];
    });
}

- (void)close {
    dispatch_async(_queue, ^{
        [self stop:SFOK];
    });
}

- (void)authorise:(AVMediaType)type {
    if (_closing)
        return;
    NSString *usage = [type isEqualToString:AVMediaTypeVideo] ? @"NSCameraUsageDescription"
                                                              : @"NSMicrophoneUsageDescription";
    if (![NSBundle.mainBundle objectForInfoDictionaryKey:usage]) {
        [self stop:SFBundle];
        return;
    }
    [AVCaptureDevice requestAccessForMediaType:type
                             completionHandler:^(BOOL granted) {
                                 dispatch_async(self->_queue, ^{
                                     if (self->_closing)
                                         return;
                                     if (!granted) {
                                         [self stop:SFPermission];
                                         return;
                                     }
                                     if ([type isEqualToString:AVMediaTypeVideo] && self->_mic)
                                         [self authorise:AVMediaTypeAudio];
                                     else
                                         [self connect];
                                 });
                             }];
}

- (BOOL)addDevice:(NSString *)identifier audio:(BOOL)audio {
    AVCaptureDevice *device = selected(identifier, audio);
    if (!device)
        return NO;
    AVCaptureDeviceInput *input = [AVCaptureDeviceInput deviceInputWithDevice:device error:NULL];
    if (!input || ![_capture canAddInput:input])
        return NO;
    [_capture addInput:input];
    return YES;
}

- (void)connect {
    _capture = [[AVCaptureSession alloc] init];
    if (![self addDevice:_camera audio:NO] || (_mic && ![self addDevice:_mic audio:YES])) {
        [self stop:SFUnavailable];
        return;
    }
    if (![_capture canSetSessionPreset:AVCaptureSessionPreset1280x720]) {
        [self stop:SFFormat];
        return;
    }
    _capture.sessionPreset = AVCaptureSessionPreset1280x720;
    _videoOutput = [[AVCaptureVideoDataOutput alloc] init];
    _videoOutput.alwaysDiscardsLateVideoFrames = YES;
    _videoOutput.videoSettings =
        @{(NSString *)kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_32BGRA)};
    if (![_capture canAddOutput:_videoOutput]) {
        [self stop:SFFormat];
        return;
    }
    [_capture addOutput:_videoOutput];
    [_videoOutput setSampleBufferDelegate:self queue:_queue];
    if (_mic) {
        _audioOutput = [[AVCaptureAudioDataOutput alloc] init];
        _audioOutput.audioSettings = @{
            AVFormatIDKey : @(kAudioFormatLinearPCM),
            AVSampleRateKey : @48000,
            AVNumberOfChannelsKey : @2,
            AVLinearPCMBitDepthKey : @32,
            AVLinearPCMIsFloatKey : @YES,
            AVLinearPCMIsBigEndianKey : @NO,
            AVLinearPCMIsNonInterleaved : @NO
        };
        if (![_capture canAddOutput:_audioOutput]) {
            [self stop:SFFormat];
            return;
        }
        [_capture addOutput:_audioOutput];
        [_audioOutput setSampleBufferDelegate:self queue:_queue];
    }
    [_capture startRunning];
    if (!_capture.running) {
        [self stop:SFUnavailable];
        return;
    }
    [self beginTimer];
}

- (void)beginTimer {
    _lastAudio = _lastVideo = now();
    _timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, _queue);
    dispatch_source_set_timer(_timer, dispatch_time(DISPATCH_TIME_NOW, 0),
                              _camera ? NSEC_PER_SEC / 4 : NSEC_PER_SEC / 30, NSEC_PER_MSEC);
    __weak SFCamera *owner = self;
    dispatch_source_set_event_handler(_timer, ^{
        [owner tick];
    });
    dispatch_resume(_timer);
}

- (void)tick {
    if (_closing)
        return;
    if (_movie.problem) {
        [self stop:_movie.problem];
        return;
    }
    if (_camera) {
        if (!_capture.running || now() - _lastVideo > 3 || (_mic && now() - _lastAudio > 3))
            [self stop:SFInterrupted];
        return;
    }
    if (_exerciseEncoders) {
        // Two distinct 200 ms windows, on the generated source only.
        _movie.simulateBusy = _testFrame >= 72 && _testFrame < 78;
        _movie.relay.simulateBusy = _testFrame >= 102 && _testFrame < 108;
    }
    CVPixelBufferRef pixel = SFPattern(_testFrame);
    CMSampleBufferRef audio = _state.audio ? SFPulse(_testFrame) : NULL;
    if (pixel && (audio || !_state.audio)) {
        [self video:pixel time:CMTimeMake(_testFrame, 30) duration:CMTimeMake(1, 30)];
        if (audio)
            [self audio:audio];
    } else
        [self stop:SFNoMedia];
    if (pixel)
        CVPixelBufferRelease(pixel);
    if (audio)
        CFRelease(audio);
    _testFrame++;
}

- (void)captureOutput:(AVCaptureOutput *)output
    didOutputSampleBuffer:(CMSampleBufferRef)sample
           fromConnection:(AVCaptureConnection *)connection {
    if (_closing)
        return;
    if (output == _videoOutput) {
        [self video:CMSampleBufferGetImageBuffer(sample)
                time:CMSampleBufferGetPresentationTimeStamp(sample)
            duration:CMSampleBufferGetDuration(sample)];
    } else if (output == _audioOutput) {
        [self audio:sample];
    }
}

- (void)captureOutput:(AVCaptureOutput *)output
    didDropSampleBuffer:(CMSampleBufferRef)sample
         fromConnection:(AVCaptureConnection *)connection {
    if (_movie && !_closing) {
        _state.dropped++;
        [self publish];
    }
}

- (void)audio:(CMSampleBufferRef)sample {
    if (_closing)
        return;
    _lastAudio = now();
    const AudioStreamBasicDescription *desc =
        CMAudioFormatDescriptionGetStreamBasicDescription(CMSampleBufferGetFormatDescription(sample));
    if (!desc || desc->mFormatID != kAudioFormatLinearPCM || desc->mBitsPerChannel != 32 ||
        desc->mBytesPerFrame != 8 || !(desc->mFormatFlags & kAudioFormatFlagIsFloat) ||
        (desc->mFormatFlags & (kAudioFormatFlagIsBigEndian | kAudioFormatFlagIsNonInterleaved)) ||
        desc->mChannelsPerFrame != 2 || desc->mSampleRate != 48000) {
        [self stop:SFFormat];
        return;
    }
    CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sample);
    char *data = NULL;
    size_t size = 0;
    int64_t peaks[2] = {0};
    // Inspect every channel independently, including non-contiguous blocks.
    size_t length = block ? CMBlockBufferGetDataLength(block) : 0;
    if (!length || length % 8 || length / 8 != CMSampleBufferGetNumSamples(sample) || length > 384000) {
        [self stop:SFFormat];
        return;
    }
    __attribute__((objc_precise_lifetime)) NSMutableData *copy = nil;
    if (CMBlockBufferGetDataPointer(block, 0, &size, NULL, &data) || size < length) {
        copy = [NSMutableData dataWithLength:length];
        if (CMBlockBufferCopyDataBytes(block, 0, length, copy.mutableBytes)) {
            [self stop:SFFormat];
            return;
        }
        data = copy.mutableBytes;
    }
    if (!studio_measure(&_state.soundcheck, (const uint8_t *)data, length, peaks)) {
        [self stop:SFFormat];
        return;
    }
    _state.peak = MAX(peaks[0], _state.peak * 9 / 10);
    _state.peakRight = MAX(peaks[1], _state.peakRight * 9 / 10);
    if (peaks[0] >= 32768 || peaks[1] >= 32768) {
        _state.clips++;
        _lastClip = _lastAudio;
    } else if (!_movie && _lastAudio - _lastClip > 1.5) {
        _state.clips = 0;
    }
    [_movie audio:sample];
    if (_movie.problem)
        [self stop:_movie.problem];
    else if (_lastAudio - _lastVideo > 0.1)
        [self publish]; // Keep meters moving through short picture stalls.
}

- (void)video:(CVPixelBufferRef)pixel time:(CMTime)pts duration:(CMTime)duration {
    if (!pixel || CVPixelBufferGetWidth(pixel) != SFWidth || CVPixelBufferGetHeight(pixel) != SFHeight ||
        CVPixelBufferGetPixelFormatType(pixel) != kCVPixelFormatType_32BGRA) {
        [self stop:SFFormat];
        return;
    }
    _lastVideo = now();
    [_movie video:pixel time:pts duration:duration];
    if (_movie.problem) {
        [self stop:_movie.problem];
        return;
    }
    // Preview is a bounded, replaceable sample. Never queue images for the UI.
    if (_lastVideo - _lastPreview < 1. / 16.) {
        [self publish];
        return;
    }
    _lastPreview = _lastVideo;
    if (CVPixelBufferLockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly)) {
        [self stop:SFFormat];
        return;
    }
    vImage_Buffer source = {CVPixelBufferGetBaseAddress(pixel), SFHeight, SFWidth,
                            CVPixelBufferGetBytesPerRow(pixel)};
    vImage_Buffer small = {_small.mutableBytes, 360, 640, 640 * 4};
    vImage_Error result = vImageScale_ARGB8888(&source, &small, NULL, kvImageNoFlags);
    CVPixelBufferUnlockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly);
    if (result) {
        [self stop:SFFormat];
        return;
    }
    @synchronized(self) {
        vImage_Buffer dest = {_rgba.mutableBytes, 360, 640, 640 * 4};
        const uint8_t order[4] = {2, 1, 0, 3};
        result = vImagePermuteChannels_ARGB8888(&small, &dest, order, kvImageNoFlags);
        _state.preview++;
        [self publish];
    }
    if (result)
        [self stop:SFFormat];
}
@end

// The Rust owner holds one retained object. Queued work retains its receiver
// until stop and asynchronous file finalisation are complete.
void *sf_open(const char *camera, const char *mic, bool tone) {
    @autoreleasepool {
        NSString *v = camera ? [NSString stringWithUTF8String:camera] : nil;
        NSString *a = mic ? [NSString stringWithUTF8String:mic] : nil;
        return (__bridge_retained void *)[[SFCamera alloc] initVideo:v audio:a tone:tone];
    }
}
void sf_record(void *session, const char *path, void *owner, void *master, bool adaptive) {
    @autoreleasepool {
        NSURL *url = [NSURL fileURLWithPath:[NSString stringWithUTF8String:path]];
        SFRelay *relay = owner ? [[SFRelay alloc] initWithOwner:owner] : nil;
        relay.adaptive = adaptive;
        [(__bridge SFCamera *)session record:url relay:relay master:master];
    }
}
void sf_reset_soundcheck(void *session) { [(__bridge SFCamera *)session resetSoundcheck]; }
void sf_stop(void *session) { [(__bridge SFCamera *)session close]; }
SFStatus sf_read(void *session, uint8_t *bytes, int64_t after) {
    return [(__bridge SFCamera *)session read:bytes after:after];
}
void sf_release(void *session) { [(__bridge_transfer SFCamera *)session close]; }

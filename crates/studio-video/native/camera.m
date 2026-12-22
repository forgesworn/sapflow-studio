#import "Studio.h"
#import <Accelerate/Accelerate.h>
#import <math.h>
#import <stdatomic.h>

static const char kSFOwnerQueueKey = 0;
static const char kSFSetupQueueKey = 0;

static double now(void) { return NSProcessInfo.processInfo.systemUptime; }

static BOOL envEnabled(const char *name) {
    const char *value = getenv(name);
    return value && value[0] && strcmp(value, "0") != 0;
}

static CMClockRef sessionClock(AVCaptureSession *session) {
    if (!session || ![session isKindOfClass:AVCaptureSession.class])
        return NULL;
    if (@available(macOS 12.3, *))
        return session.synchronizationClock;
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    return session.masterClock;
#pragma clang diagnostic pop
}

static BOOL isHardwareRefusalError(NSError *error) {
    for (int depth = 0; error && depth < 4; depth++) {
        if ([error.domain isEqualToString:AVFoundationErrorDomain] &&
            error.code == AVErrorDeviceAlreadyUsedByAnotherSession)
            return YES;
        if ([error.domain isEqualToString:NSOSStatusErrorDomain] ||
            [error.domain isEqualToString:NSMachErrorDomain]) {
            // IOKit kIOReturnNoBandwidth, kIOReturnNoResources, kIOReturnExclusiveAccess.
            NSInteger code = error.code;
            if (code == (NSInteger)(int32_t)0xe00002ca ||
                code == (NSInteger)(int32_t)0xe00002bd ||
                code == (NSInteger)(int32_t)0xe00002c5)
                return YES;
        }
        error = error.userInfo[NSUnderlyingErrorKey];
    }
    return NO;
}

// Register before startRunning. The same observer follows the standby
// through adoption and promotion. Refusals received on any queue before
// adoption are held until the camera owner can act on them.
@interface SFStartWatch : NSObject
- (void)attach:(id)session;
- (BOOL)refused;
- (BOOL)activate:(void (^)(BOOL))handler;
@end
@implementation SFStartWatch {
    BOOL _failed, _refused;
    void (^_handler)(BOOL);
}
- (void)attach:(id)session {
    [NSNotificationCenter.defaultCenter addObserver:self selector:@selector(failed:)
        name:AVCaptureSessionRuntimeErrorNotification object:session];
}
- (void)dealloc {
    [NSNotificationCenter.defaultCenter removeObserver:self];
}
- (void)failed:(NSNotification *)note {
    BOOL refused = isHardwareRefusalError(note.userInfo[AVCaptureSessionErrorKey]);
    void (^handler)(BOOL);
    @synchronized(self) {
        _failed = YES;
        _refused |= refused;
        handler = _handler;
    }
    if (handler)
        handler(refused);
}
- (BOOL)refused {
    @synchronized(self) {
        return _refused;
    }
}
- (BOOL)activate:(void (^)(BOOL))handler {
    @synchronized(self) {
        if (_failed)
            return NO;
        _handler = [handler copy];
        return YES;
    }
}
@end

static const double SFCameraStallTimeout = 0.5;
static const double SFCameraReconnectInterval = 1.5;
static const double SFCameraSwitchFrameTimeout = 3.5;

typedef NS_ENUM(int64_t, SFSwitchStep) {
    SFSwitchIdle = 0,
    SFSwitchCheckingTarget,
    SFSwitchWarmingTarget,
    SFSwitchAwaitingStandbyFrame,
    SFSwitchOpeningTarget,
    SFSwitchAwaitingTargetFrame,
    SFSwitchOpeningRollback,
    SFSwitchAwaitingRollbackFrame,
};

typedef NS_ENUM(int64_t, SFSwitchOutcome) {
    SFSwitchOutcomeIdle = 0,
    SFSwitchOutcomeSwitching = 1,
    SFSwitchOutcomeSwitched = 2,
    SFSwitchOutcomeRolledBack = 3,
    SFSwitchOutcomeStayed = 4,
    SFSwitchOutcomeRollbackFailed = 5,
};

typedef struct {
    int64_t outcome;
    int64_t problem;
    uint64_t seq;
} SFSwitchSnapshot;
_Static_assert(sizeof(SFSwitchSnapshot) == 24, "Rust camera switch snapshot size");

static NSArray<AVCaptureDevice *> *devices(BOOL audio) {
    NSArray *types;
    if (@available(macOS 14.0, *)) {
        types = audio ? @[ AVCaptureDeviceTypeMicrophone, AVCaptureDeviceTypeExternal ]
                      : @[
                            AVCaptureDeviceTypeBuiltInWideAngleCamera,
                            AVCaptureDeviceTypeExternal,
                            AVCaptureDeviceTypeContinuityCamera
                        ];
    } else {
        // The replacement names and Continuity Camera device type only exist from macOS 14.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        types = audio
                    ? @[ AVCaptureDeviceTypeBuiltInMicrophone, AVCaptureDeviceTypeExternalUnknown ]
                    : @[ AVCaptureDeviceTypeBuiltInWideAngleCamera, AVCaptureDeviceTypeExternalUnknown ];
#pragma clang diagnostic pop
    }
    NSArray<AVCaptureDevice *> *found =
        [AVCaptureDeviceDiscoverySession
            discoverySessionWithDeviceTypes:types
                                  mediaType:audio ? AVMediaTypeAudio : AVMediaTypeVideo
                                   position:AVCaptureDevicePositionUnspecified]
            .devices;
    NSMutableSet<NSString *> *seen = [NSMutableSet set];
    NSMutableArray<AVCaptureDevice *> *unique = [NSMutableArray arrayWithCapacity:found.count];
    for (AVCaptureDevice *device in found) {
        if (device.uniqueID.length && ![seen containsObject:device.uniqueID]) {
            [seen addObject:device.uniqueID];
            [unique addObject:device];
        }
    }
    return unique;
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

typedef BOOL (^SFTestAvailableBlock)(NSString *cameraID);
typedef SFProblem (^SFTestCreateSessionBlock)(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                              id __autoreleasing *outSession,
                                              id __autoreleasing *outOutput,
                                              BOOL *outHardwareRefusal);
typedef SFProblem (^SFTestCreateAudioSessionBlock)(NSString *micID,
                                                   id __autoreleasing *outSession,
                                                   id __autoreleasing *outOutput,
                                                   uint32_t *outChannels);

@interface SFCamera : NSObject <AVCaptureVideoDataOutputSampleBufferDelegate,
                                AVCaptureAudioDataOutputSampleBufferDelegate> {
@public
    dispatch_queue_t _queue;
    dispatch_queue_t _cameraSetupQueue;
    dispatch_group_t _cameraWork;
    BOOL _cardPending;
    BOOL _stopRequested; // Accessed only under @synchronized(self).
    dispatch_source_t _timer;
    AVCaptureSession *_videoCapture;
    AVCaptureSession *_standbyVideoCapture;
    AVCaptureSession *_audioCapture;
    AVCaptureVideoDataOutput *_videoOutput;
    AVCaptureVideoDataOutput *_standbyVideoOutput;
    AVCaptureAudioDataOutput *_audioOutput;
    NSString *_camera, *_mic;
    NSString *_switchTarget, *_switchPrevious;
    NSString *_publishedCamera;
    SFVideoProfile _profile;
    VTPixelTransferSessionRef _previewScaler;
    CVPixelBufferRef _previewBgra;
    SFMovie *_movie;
    void *_bus;
    uint32_t _inputChannels;
    CMAudioFormatDescriptionRef _stereo;
    SFStatus _state, _published;
    SFSwitchSnapshot _publishedSwitch;
    SFSwitchStep _switchStep;
    SFProblem _switchProblem;
    NSMutableData *_small, *_rgba;
    NSMutableArray *_observers;
    id _videoErrorObserver;
    id _standbyVideoErrorObserver;
    CVPixelBufferRef _holdPicture;
    unsigned _openingAudioBlocks;
    // Raw session time is evidence. The duration of the music is determined
    // by the PCM delivered, independent of camera epochs and driver jitter.
    CMTime _audioCorrection, _lastRawVideoPts;
    double _holdCatchupUntil, _standbyCatchupUntil;
    CMTime _audioClockPts, _audioClockEnd, _nextHoldPts, _lastVideoPts, _videoPtsOffset;
    uint64_t _videoGeneration;
    uint64_t _switchGeneration;
    int64_t _testFrame;
    double _nextPatternTick;
    uint64_t _patternSkipped;
#ifdef SF_AUDIT_ENCODER
    unsigned _earlyWakeups, _lateWakeups, _catchups, _patternShed;
    double _worstArrival, _worstTurn;
#endif
    unsigned _patternReduced;
    BOOL _closing, _exerciseEncoders, _testClockFault, _testCameraLoss, _testOpeningLoss;
    BOOL _hasAudioClock, _cameraDisconnected, _reconnecting;
    BOOL _hasVideoPtsOffset, _videoNeedsRebase;
    BOOL _switchPending, _wasCameraAbsentBeforeSwitch, _switchUsedFallback;
    double _lastVideo, _lastCameraVideo, _lastAudio, _lastPreview, _lastClip;
    double _lastReconnectAttempt, _switchSessionStarted;
    BOOL _useFakeTime;
    double _fakeTime;
    SFTestAvailableBlock _testDeviceAvailable;
    SFTestCreateSessionBlock _testCreateSession;
    SFTestCreateAudioSessionBlock _testCreateAudioSession;
}
- (instancetype)initVideo:(NSString *)video audio:(NSString *)audio tone:(BOOL)tone bus:(void *)bus;
- (instancetype)initVideo:(NSString *)video
                    audio:(NSString *)audio
                     tone:(BOOL)tone
                      bus:(void *)bus
                  profile:(SFVideoProfile)profile;
- (SFVideoProfile)activeProfile;
- (void)record:(NSURL *)url relay:(SFRelay *)relay master:(void *)master;
- (void)record:(NSURL *)url
     mirrorDir:(NSURL *)mirrorDir
        config:(SFRecordConfig)config
         relay:(SFRelay *)relay
        master:(void *)master;
- (void)resetSoundcheck;
- (int64_t)switchToCamera:(NSString *)cameraID;
- (SFSwitchSnapshot)switchStatus;
- (SFSwitchSnapshot)switchSnapshotAfter:(uint64_t)knownSeq activeCamera:(char **)outCamera;
- (void)programmeTitle:(NSString *)title detail:(NSString *)detail
                  fade:(BOOL)fade tally:(SFTitleTally *)tally;
- (BOOL)cutCard:(id)card;
- (char *)activeCameraCopy;
- (void)close;
- (SFStatus)read:(uint8_t *)bytes after:(int64_t)previous;
- (BOOL)isActiveGeneration:(uint64_t)generation;
- (BOOL)isActiveSwitchGeneration:(uint64_t)generation;
- (void)connect;
- (void)observeVideoSession:(AVCaptureSession *)session;
- (void)receiveOutput:(AVCaptureOutput *)output sample:(CMSampleBufferRef)sample;
- (void)audio:(CMSampleBufferRef)sample patternLateness:(double)late;
- (void)cameraDeviceDisconnected:(NSString *)deviceID;
- (void)cameraDeviceConnected:(NSString *)deviceID;
- (void)checkContinuity;
@end

@implementation SFCamera

- (instancetype)init {
    if (!(self = [super init]))
        return nil;
    _profile = SFDefaultProfile();
    return self;
}

- (instancetype)initVideo:(NSString *)video audio:(NSString *)audio tone:(BOOL)tone bus:(void *)bus {
    return [self initVideo:video audio:audio tone:tone bus:bus profile:SFDefaultProfile()];
}

- (instancetype)initVideo:(NSString *)video
                    audio:(NSString *)audio
                     tone:(BOOL)tone
                      bus:(void *)bus
                  profile:(SFVideoProfile)profile {
    if (!(self = [super init]))
        return nil;
    if (!SFProfileValid(profile))
        profile = SFDefaultProfile();
    _profile = profile;
    _bus = bus;
    _inputChannels = 2; // The synthetic source has two pilot tones.
    _camera = [video copy];
    _publishedCamera = [_camera copy];
    _mic = [audio copy];
    _state.audio = _camera ? _mic != nil : tone;
    _published = _state;
    _small = [NSMutableData dataWithLength:SFPreviewBytes];
    _rgba = [NSMutableData dataWithLength:SFPreviewBytes];
    _observers = [NSMutableArray array];
    _audioClockPts = _audioClockEnd = _nextHoldPts = _lastVideoPts = kCMTimeInvalid;
    _videoPtsOffset = kCMTimeZero;
    _cameraWork = dispatch_group_create();
    // This serial queue receives the live mic buffers and feeds headphones.
    // Do not inherit background priority from a timer or video callback.
    // Device setup, file sinks and the network keep separate queues.
    dispatch_queue_attr_t capture = dispatch_queue_attr_make_with_qos_class(
        DISPATCH_QUEUE_SERIAL_WITH_AUTORELEASE_POOL, QOS_CLASS_USER_INTERACTIVE, 0);
    _queue = dispatch_queue_create("studio.camera", capture);
    dispatch_queue_set_specific(_queue, &kSFOwnerQueueKey, (void *)1, NULL);
    if (_camera) {
        _cameraSetupQueue = dispatch_queue_create("studio.camera.session",
                                                  DISPATCH_QUEUE_SERIAL_WITH_AUTORELEASE_POOL);
        dispatch_queue_set_specific(_cameraSetupQueue, &kSFSetupQueueKey, (void *)1, NULL);
    }
    dispatch_async(_queue, ^{
        if (self->_camera)
            [self authorise:AVMediaTypeVideo];
        else
            [self beginTimer];
    });
    return self;
}

- (SFVideoProfile)activeProfile {
    @synchronized(self) {
        return _profile;
    }
}

- (void)dealloc {
    studio_mix_end(_bus);
    if (_previewScaler) {
        VTPixelTransferSessionInvalidate(_previewScaler);
        CFRelease(_previewScaler);
        _previewScaler = NULL;
    }
    if (_previewBgra) {
        CVPixelBufferRelease(_previewBgra);
        _previewBgra = NULL;
    }
    if (_stereo)
        CFRelease(_stereo);
    if (_videoErrorObserver)
        [NSNotificationCenter.defaultCenter removeObserver:_videoErrorObserver];
    if (_standbyVideoErrorObserver)
        [NSNotificationCenter.defaultCenter removeObserver:_standbyVideoErrorObserver];
    for (id token in _observers)
        [NSNotificationCenter.defaultCenter removeObserver:token];
    if (_holdPicture)
        CVPixelBufferRelease(_holdPicture);
}

- (SFStatus)read:(uint8_t *)bytes after:(int64_t)previous {
    @synchronized(self) {
        if (bytes && _published.preview > previous)
            memcpy(bytes, _rgba.bytes, SFPreviewBytes);
        return _published;
    }
}

- (void)refreshStateFromMovie {
    _state.hardware = _movie.hardware;
    _state.movieIssue = _movie.movieIssue;
    _state.movieSkipped = _movie.skipped + _patternSkipped;
    _state.streamSkipped = _movie.relay.adaptive ? _movie.relay.skipped + _patternSkipped
                                               : (_movie.relay ? _state.movieSkipped : 0);
    _state.frames = _movie.frames;
    _state.masterFrame = _movie.masterFrame;
    _state.videoPending = _movie.videoPending;
    _state.milliseconds = _movie.milliseconds;
    _state.audioBuffers = _movie.audioBuffers;
    _state.recording = _movie && !_closing;
}

- (void)publish {
    [self refreshStateFromMovie];
    @synchronized(self) {
        _published = _state;
    }
}

- (void)publishWithSwitchOutcome:(SFSwitchOutcome)outcome problem:(SFProblem)problem {
    [self refreshStateFromMovie];
    @synchronized(self) {
        _published = _state;
        _publishedCamera = [_camera copy];
        _switchPending = (outcome == SFSwitchOutcomeSwitching);
        _publishedSwitch.outcome = outcome;
        _publishedSwitch.problem = problem;
        _publishedSwitch.seq++;
    }
}

- (void)complete {
    // Include the return trip to the capture queue and any stale-session
    // teardown. Never block that queue while the setup queue is opening a device.
    dispatch_group_notify(_cameraWork, _queue, ^{
        if (!self->_state.problem)
            self->_state.problem = self->_movie.problem;
        self->_state.done = YES;
        [self publish];
    });
}

- (double)currentTime {
    return _useFakeTime ? _fakeTime : now();
}

- (BOOL)isVideoDeviceAvailable:(NSString *)cameraID {
    if (_testDeviceAvailable)
        return _testDeviceAvailable(cameraID);
    return selected(cameraID, NO) != nil;
}

- (uint64_t)advanceVideoGeneration {
    @synchronized(self) {
        return ++_videoGeneration;
    }
}

- (BOOL)isActiveGeneration:(uint64_t)generation {
    @synchronized(self) {
        return !_stopRequested && generation == _videoGeneration;
    }
}

- (uint64_t)advanceSwitchGeneration {
    @synchronized(self) {
        return ++_switchGeneration;
    }
}

- (BOOL)isActiveSwitchGeneration:(uint64_t)generation {
    @synchronized(self) {
        return !_stopRequested && generation == _switchGeneration;
    }
}

- (BOOL)isActiveGeneration:(uint64_t)generation forSwitch:(BOOL)isSwitch {
    return isSwitch ? [self isActiveSwitchGeneration:generation]
                    : [self isActiveGeneration:generation];
}

- (SFSwitchSnapshot)switchSnapshotAfter:(uint64_t)knownSeq activeCamera:(char **)outCamera {
    @synchronized(self) {
        if (outCamera) {
            *outCamera = (_publishedSwitch.seq != knownSeq && _publishedCamera)
                             ? strdup(_publishedCamera.UTF8String)
                             : NULL;
        }
        return _publishedSwitch;
    }
}

- (SFSwitchSnapshot)switchStatus {
    @synchronized(self) {
        return _publishedSwitch;
    }
}

- (char *)activeCameraCopy {
    @synchronized(self) {
        return _publishedCamera ? strdup(_publishedCamera.UTF8String) : NULL;
    }
}

- (int64_t)switchToCamera:(NSString *)cameraID {
    if (!cameraID.length)
        return 2;
    @synchronized(self) {
        if (_stopRequested || !_publishedCamera || !_mic || !_published.audio || _published.done ||
            _published.problem || _published.preview == 0)
            return 1;
        if (_switchPending || _publishedSwitch.outcome == SFSwitchOutcomeSwitching)
            return 3;
        if ([cameraID isEqualToString:_publishedCamera])
            return 2;
        _switchPending = YES;
        _publishedSwitch.outcome = SFSwitchOutcomeSwitching;
        _publishedSwitch.problem = SFOK;
        _publishedSwitch.seq++;
    }
    NSString *requested = [cameraID copy];
    dispatch_async(_queue, ^{
        [self beginSwitchToCamera:requested];
    });
    return 0;
}

- (BOOL)cutCard:(id)card {
    @synchronized(self) {
        if (_stopRequested || _cardPending || !_published.recording ||
            (!card && (_published.cameraAbsent || _switchPending)))
            return NO;
        _cardPending = YES;
    }
    dispatch_async(_queue, ^{
        if (!self->_closing)
            [self->_movie setSceneCard:card];
        @synchronized(self) {
            self->_cardPending = NO;
        }
    });
    return YES;
}

- (void)programmeTitle:(NSString *)title detail:(NSString *)detail
                  fade:(BOOL)fade tally:(SFTitleTally *)tally {
    dispatch_async(_queue, ^{
        if (!self->_closing && self->_movie)
            [self->_movie setTitle:title detail:detail fade:fade tally:tally];
        else
            [tally update:SFTitleEnded];
    });
}

- (void)stop:(SFProblem)problem {
    if (_closing)
        return;
    _closing = YES;
    _state.problem = problem;
    [self refreshStateFromMovie];
#ifdef SF_AUDIT_ENCODER
    // Summarise generated input once, off the live path. Distinguish
    // scheduler debt from local encoder backpressure in the movie count.
    if (!_camera && _movie && _exerciseEncoders && envEnabled("STUDIO_TEST_PICTURE_CLOCK")) {
        printf("Pattern clock %llu ticks, %u early, %u late, %u catch-up, "
               "worst arrival %.3f ms, worst tick %.3f ms, %u reduced, "
               "%llu input omissions, %llu local encoder omissions\n",
               (unsigned long long)_testFrame, _earlyWakeups, _lateWakeups, _catchups,
               _worstArrival * 1000., _worstTurn * 1000., _patternShed,
               (unsigned long long)_patternSkipped, (unsigned long long)_movie.skipped);
    }
#endif
    @synchronized(self) {
        _stopRequested = YES;
        _videoGeneration++;
        _switchGeneration++;
        _switchPending = NO;
        if (_publishedSwitch.outcome == SFSwitchOutcomeSwitching) {
            _publishedSwitch.outcome = SFSwitchOutcomeIdle;
            _publishedSwitch.problem = SFOK;
            _publishedSwitch.seq++;
        }
        _published = _state;
    }
    _switchStep = SFSwitchIdle;
    _switchTarget = nil;
    _switchPrevious = nil;
    _switchUsedFallback = NO;
    _wasCameraAbsentBeforeSwitch = NO;
    _videoPtsOffset = kCMTimeZero;
    _hasVideoPtsOffset = NO;
    _videoNeedsRebase = NO;
    // No more input can arrive. Let the WAV drain independently of MP4 finalisation.
    [_movie finishMaster:problem == SFOK];
    if (_timer) {
        dispatch_source_cancel(_timer);
        _timer = nil;
    }
    if (_videoErrorObserver) {
        [NSNotificationCenter.defaultCenter removeObserver:_videoErrorObserver];
        _videoErrorObserver = nil;
    }
    if (_standbyVideoErrorObserver) {
        [NSNotificationCenter.defaultCenter removeObserver:_standbyVideoErrorObserver];
        _standbyVideoErrorObserver = nil;
    }
    for (id token in _observers)
        [NSNotificationCenter.defaultCenter removeObserver:token];
    [_observers removeAllObjects];
    [_videoOutput setSampleBufferDelegate:nil queue:NULL];
    [_standbyVideoOutput setSampleBufferDelegate:nil queue:NULL];
    [_audioOutput setSampleBufferDelegate:nil queue:NULL];
    AVCaptureSession *standbyToStop = _standbyVideoCapture;
    AVCaptureSession *videoToStop = _videoCapture;
    AVCaptureSession *audioToStop = _audioCapture;
    _videoCapture = nil;
    _standbyVideoCapture = nil;
    _audioCapture = nil;
    _videoOutput = nil;
    _standbyVideoOutput = nil;
    _audioOutput = nil;
    // Always serialise session teardown off the sample delivery queue.
    NSMutableArray<AVCaptureSession *> *sessionsToStop = [NSMutableArray arrayWithCapacity:3];
    if (standbyToStop)
        [sessionsToStop addObject:standbyToStop];
    if (videoToStop)
        [sessionsToStop addObject:videoToStop];
    if (audioToStop)
        [sessionsToStop addObject:audioToStop];
    [self stopSessionsAsync:sessionsToStop];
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
    [self record:url
        mirrorDir:nil
           config:SFDefaultRecordConfig(_profile)
            relay:relay
           master:master];
}

- (void)record:(NSURL *)url
     mirrorDir:(NSURL *)mirrorDir
        config:(SFRecordConfig)config
         relay:(SFRelay *)relay
        master:(void *)master {
    dispatch_async(_queue, ^{
        BOOL stopped;
        @synchronized(self) {
            stopped = self->_stopRequested;
        }
        if (stopped || self->_closing || self->_movie) {
            studio_pcm_end(master, false);
            return;
        }
        if (!self->_state.preview) {
            studio_pcm_end(master, false);
            [self stop:SFNoMedia];
            return;
        }
        // Only the generated fixture can inject movie faults.
        const char *test = self->_camera ? NULL : getenv("STUDIO_TEST_DRIVE");
        SFProblem fault = SFOK;
        if (test && !strcmp(test, "encoder-open"))
            fault = SFHardware;
        if (test && !strcmp(test, "writer-open"))
            fault = SFWrite;
        relay.hasAudio = self->_state.audio;
        if (relay)
            relay.profile = config.streamProfile;
        self->_movie = [[SFMovie alloc] initAt:url
                                         audio:self->_state.audio
                                         queue:self->_queue
                                  openingFault:fault
                                         relay:relay
                                       profile:self->_profile
                                        config:config
                                     mirrorDir:mirrorDir];
        self->_movie.master = master;
        self->_movie.simulateMovieFailure = test && !strcmp(test, "movie");
        if (test && !strcmp(test, "writer-start-stall"))
            self->_movie.simulateWriterStall = SFWriterStart;
        if (test && !strcmp(test, "writer-audio-stall"))
            self->_movie.simulateWriterStall = SFWriterAudio;
        if (test && !strcmp(test, "writer-video-stall"))
            self->_movie.simulateWriterStall = SFWriterVideo;
        if (test && !strcmp(test, "writer-finish-stall"))
            self->_movie.simulateWriterStall = SFWriterFinish;
        self->_movie.simulateEncoderFailure = test && !strcmp(test, "encoder");
        self->_movie.simulateEncoderStall = test && !strcmp(test, "encoder-stall");
        self->_movie.simulateLowSpace = test && !strcmp(test, "low-inflight");
        [self clearLevels];
        self->_exerciseEncoders = !self->_camera && envEnabled("STUDIO_TEST_ENCODER");
        self->_testClockFault = self->_exerciseEncoders && envEnabled("STUDIO_TEST_CLOCK_FAULT");
        self->_testOpeningLoss = !self->_camera && envEnabled("STUDIO_TEST_OPENING_LOSS");
        self->_testCameraLoss = !self->_camera && envEnabled("STUDIO_TEST_CAMERA_LOSS");
        self->_openingAudioBlocks = 0;
        self->_state.holdingFrames = 0;
        self->_state.cameraLosses = self->_state.cameraAbsent == 1 ? 1 : 0;
        self->_lastVideoPts = self->_lastRawVideoPts = kCMTimeInvalid;
        self->_audioCorrection = kCMTimeZero;
        self->_holdCatchupUntil = self->_standbyCatchupUntil = 0;
        self->_nextHoldPts = kCMTimeInvalid;
        if (self->_exerciseEncoders || self->_testCameraLoss ||
            (!self->_camera && envEnabled("STUDIO_TEST_LOSS"))) {
            self->_testFrame = 0; // Align generated faults to the take.
            self->_state.cameraAbsent = 0;
            self->_state.cameraLosses = 0;
            self->_hasAudioClock = NO;
            self->_audioClockPts = self->_audioClockEnd = kCMTimeInvalid;
            self->_lastAudio = self->_lastVideo = self->_lastCameraVideo = [self currentTime];
        }
        if (self->_movie.problem)
            [self stop:self->_movie.problem];
        else
            [self publish];
    });
}

- (void)close {
    // Invalidate setup synchronously. The owner queue may still have callbacks
    // queued ahead of stop, or be waiting for AVFoundation to return.
    @synchronized(self) {
        if (_stopRequested)
            return;
        _stopRequested = YES;
    }
    dispatch_async(_queue, ^{
        [self stop:SFOK];
    });
}

- (void)authorise:(AVMediaType)type {
    uint64_t generation = _videoGeneration;
    if (![self isActiveGeneration:generation])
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
                                     if (![self isActiveGeneration:generation])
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

- (BOOL)addDevice:(NSString *)identifier
            audio:(BOOL)audio
               to:(AVCaptureSession *)session
       generation:(uint64_t)generation
        forSwitch:(BOOL)isSwitch
  hardwareRefusal:(BOOL *)outHardwareRefusal {
    if (outHardwareRefusal)
        *outHardwareRefusal = NO;
    if (![self isActiveGeneration:generation forSwitch:isSwitch])
        return NO;
    AVCaptureDevice *device = selected(identifier, audio);
    if (!device || ![self isActiveGeneration:generation forSwitch:isSwitch])
        return NO;
    NSError *inputError = nil;
    AVCaptureDeviceInput *input = [AVCaptureDeviceInput deviceInputWithDevice:device
                                                                        error:&inputError];
    if (!input) {
        if (outHardwareRefusal)
            *outHardwareRefusal = isHardwareRefusalError(inputError);
        return NO;
    }
    if (![self isActiveGeneration:generation forSwitch:isSwitch] || ![session canAddInput:input])
        return NO;
    [session addInput:input];
    return YES;
}

- (SFProblem)createVideoSession:(AVCaptureSession **)outSession
                         output:(AVCaptureVideoDataOutput **)outOutput
                      forCamera:(NSString *)cameraID
                     generation:(uint64_t)generation
                      forSwitch:(BOOL)isSwitch
                        standby:(SFStartWatch *)watch
                hardwareRefusal:(BOOL *)outHardwareRefusal {
    BOOL isStandby = watch != nil;
    if (outHardwareRefusal)
        *outHardwareRefusal = NO;
    if (![self isActiveGeneration:generation forSwitch:isSwitch])
        return SFUnavailable;
    if (_testCreateSession) {
        id testSession = nil;
        id testOutput = nil;
        BOOL refused = NO;
        SFProblem problem =
            _testCreateSession(cameraID, isSwitch, isStandby, &testSession, &testOutput, &refused);
        if (![self isActiveGeneration:generation forSwitch:isSwitch]) {
            [testOutput setSampleBufferDelegate:nil queue:NULL];
            [testSession stopRunning];
            return SFUnavailable;
        }
        if (problem != SFOK || !testSession || !testOutput) {
            [testOutput setSampleBufferDelegate:nil queue:NULL];
            [testSession stopRunning];
            if (outHardwareRefusal)
                *outHardwareRefusal = isStandby && refused;
            return problem != SFOK ? problem : SFUnavailable;
        }
        [watch attach:testSession];
        [testOutput setSampleBufferDelegate:self queue:_queue];
        if (![testSession isRunning] || ![self isActiveGeneration:generation forSwitch:isSwitch]) {
            [testOutput setSampleBufferDelegate:nil queue:NULL];
            if ([testSession isRunning])
                [testSession stopRunning];
            if (outHardwareRefusal && [self isActiveGeneration:generation forSwitch:isSwitch])
                *outHardwareRefusal = isStandby && refused;
            return SFUnavailable;
        }
        *outSession = (AVCaptureSession *)testSession;
        *outOutput = (AVCaptureVideoDataOutput *)testOutput;
        return SFOK;
    }
    AVCaptureDevice *device = selected(cameraID, NO);
    if (!device)
        return SFUnavailable;
    double targetFps = (double)_profile.fpsNum / (double)_profile.fpsDen;
    BOOL wantsP010 = (_profile.pixelFormat == SFPixelP010 || _profile.colourSpace != SFColourRec709);
    OSType preferredSub = SFCVPixelFormat(_profile.pixelFormat);
    AVCaptureDeviceFormat *bestFormat = nil;
    BOOL bestMatchesSub = NO;
    for (AVCaptureDeviceFormat *fmt in device.formats) {
        CMFormatDescriptionRef desc = fmt.formatDescription;
        if (!desc)
            continue;
        CMVideoDimensions dims = CMVideoFormatDescriptionGetDimensions(desc);
        if ((uint32_t)dims.width != _profile.width || (uint32_t)dims.height != _profile.height)
            continue;
        FourCharCode sub = CMFormatDescriptionGetMediaSubType(desc);
        BOOL isTenBit = (sub == kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange ||
                         sub == kCVPixelFormatType_420YpCbCr10BiPlanarFullRange);
        if (wantsP010 && !isTenBit)
            continue;
        BOOL coversFps = NO;
        for (AVFrameRateRange *range in fmt.videoSupportedFrameRateRanges) {
            if (range.minFrameRate <= targetFps + 0.5 && range.maxFrameRate >= targetFps - 0.5) {
                coversFps = YES;
                break;
            }
        }
        if (!coversFps)
            continue;
        BOOL exactSub = (sub == preferredSub) ||
                        (_profile.pixelFormat == SFPixelNV12 &&
                         (sub == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange ||
                          sub == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange));
        if (!bestFormat || (!bestMatchesSub && exactSub)) {
            bestFormat = fmt;
            bestMatchesSub = exactSub;
        }
    }
    if (!bestFormat)
        return SFFormat;

    AVCaptureSession *session = [[AVCaptureSession alloc] init];
    BOOL inputRefused = NO;
    if (![self addDevice:cameraID
                   audio:NO
                      to:session
              generation:generation
               forSwitch:isSwitch
         hardwareRefusal:&inputRefused]) {
        if (outHardwareRefusal)
            *outHardwareRefusal = isStandby && inputRefused;
        return SFUnavailable;
    }
    AVCaptureVideoDataOutput *output = [[AVCaptureVideoDataOutput alloc] init];
    output.alwaysDiscardsLateVideoFrames = YES;
    NSArray<NSNumber *> *available = output.availableVideoCVPixelFormatTypes;
    OSType chosenOutput = 0;
    if (wantsP010) {
        OSType candidates[2] = {
            kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
            kCVPixelFormatType_420YpCbCr10BiPlanarFullRange,
        };
        for (int i = 0; i < 2; ++i) {
            if ([available containsObject:@(candidates[i])]) {
                chosenOutput = candidates[i];
                break;
            }
        }
        if (!chosenOutput)
            return SFFormat;
    } else {
        OSType candidates[5] = {
            preferredSub,
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            kCVPixelFormatType_32BGRA,
            kCVPixelFormatType_422YpCbCr8_yuvs,
            kCVPixelFormatType_422YpCbCr8,
        };
        for (int i = 0; i < 5; ++i) {
            if ([available containsObject:@(candidates[i])]) {
                chosenOutput = candidates[i];
                break;
            }
        }
        if (!chosenOutput)
            chosenOutput = kCVPixelFormatType_32BGRA;
    }
    output.videoSettings = @{(NSString *)kCVPixelBufferPixelFormatTypeKey : @(chosenOutput)};
    if (![session canAddOutput:output])
        return SFFormat;
    [session addOutput:output];
    NSError *lockErr = nil;
    if ([device lockForConfiguration:&lockErr]) {
        device.activeFormat = bestFormat;
        CMTime frameDur = CMTimeMake((int32_t)_profile.fpsDen, (int32_t)_profile.fpsNum);
        for (AVFrameRateRange *range in bestFormat.videoSupportedFrameRateRanges) {
            if (range.minFrameRate <= targetFps + 0.5 && range.maxFrameRate >= targetFps - 0.5) {
                device.activeVideoMinFrameDuration = frameDur;
                device.activeVideoMaxFrameDuration = frameDur;
                break;
            }
        }
        [device unlockForConfiguration];
    } else {
        return SFUnavailable;
    }
    [output setSampleBufferDelegate:self queue:_queue];
    [watch attach:session];
    if ([self isActiveGeneration:generation forSwitch:isSwitch])
        [session startRunning];
    if (!session.running || ![self isActiveGeneration:generation forSwitch:isSwitch]) {
        [output setSampleBufferDelegate:nil queue:NULL];
        if (session.running)
            [session stopRunning];
        if (outHardwareRefusal && [self isActiveGeneration:generation forSwitch:isSwitch])
            *outHardwareRefusal = [watch refused];
        return SFUnavailable;
    }
    *outSession = session;
    *outOutput = output;
    return SFOK;
}

- (SFProblem)createAudioSession:(AVCaptureSession **)outSession
                         output:(AVCaptureAudioDataOutput **)outOutput
                       channels:(uint32_t *)outChannels
                         forMic:(NSString *)micID
                     generation:(uint64_t)generation {
    if (![self isActiveGeneration:generation])
        return SFUnavailable;
    if (_testCreateAudioSession) {
        id testSession = nil;
        id testOutput = nil;
        uint32_t channels = 2;
        SFProblem problem = _testCreateAudioSession(micID, &testSession, &testOutput, &channels);
        if (![self isActiveGeneration:generation]) {
            [testOutput setSampleBufferDelegate:nil queue:NULL];
            [testSession stopRunning];
            return SFUnavailable;
        }
        if (problem != SFOK || !testSession || !testOutput) {
            [testOutput setSampleBufferDelegate:nil queue:NULL];
            [testSession stopRunning];
            return problem != SFOK ? problem : SFUnavailable;
        }
        [testOutput setSampleBufferDelegate:self queue:_queue];
        if (![testSession isRunning] || ![self isActiveGeneration:generation]) {
            [testOutput setSampleBufferDelegate:nil queue:NULL];
            if ([testSession isRunning])
                [testSession stopRunning];
            return SFUnavailable;
        }
        *outSession = (AVCaptureSession *)testSession;
        *outOutput = (AVCaptureAudioDataOutput *)testOutput;
        if (outChannels)
            *outChannels = channels ? channels : 2;
        return SFOK;
    }
    // Keep the selected mixer in its own session so camera faults never disturb audio.
    AVCaptureSession *session = [[AVCaptureSession alloc] init];
    if (![self addDevice:micID
                   audio:YES
                      to:session
              generation:generation
               forSwitch:NO
         hardwareRefusal:NULL])
        return SFUnavailable;
    // Preserve the active mixer's input count. Asking Core Audio for
    // stereo here would permanently fold the audience into the music.
    AVCaptureDeviceInput *source = session.inputs.firstObject;
    CMFormatDescriptionRef format = source.device.activeFormat.formatDescription;
    const AudioStreamBasicDescription *input =
        format ? CMAudioFormatDescriptionGetStreamBasicDescription(format) : NULL;
    if (!input || !input->mChannelsPerFrame || input->mChannelsPerFrame > 64)
        return SFFormat;
    uint32_t channels = input->mChannelsPerFrame;
    AVCaptureAudioDataOutput *output = [[AVCaptureAudioDataOutput alloc] init];
    NSMutableDictionary *settings = [@{
        AVFormatIDKey : @(kAudioFormatLinearPCM),
        AVSampleRateKey : @48000,
        AVNumberOfChannelsKey : @(channels),
        AVLinearPCMBitDepthKey : @32,
        AVLinearPCMIsFloatKey : @YES,
        AVLinearPCMIsBigEndianKey : @NO,
        AVLinearPCMIsNonInterleaved : @NO
    } mutableCopy];
    if (channels > 2) {
        size_t length = 0;
        const AudioChannelLayout *layout =
            CMAudioFormatDescriptionGetChannelLayout(format, &length);
        AudioChannelLayout discrete = {
            .mChannelLayoutTag = kAudioChannelLayoutTag_DiscreteInOrder | channels};
        settings[AVChannelLayoutKey] =
            layout && length
                ? [NSData dataWithBytes:layout length:length]
                : [NSData dataWithBytes:&discrete
                                 length:offsetof(AudioChannelLayout, mChannelDescriptions)];
    }
    // The output can reject a device layout synchronously. Never fall
    // back to a downmix containing unselected inputs.
    @try {
        output.audioSettings = settings;
    } @catch (NSException *exception) {
        return SFFormat;
    }
    if (![session canAddOutput:output])
        return SFFormat;
    [session addOutput:output];
    [output setSampleBufferDelegate:self queue:_queue];
    if ([self isActiveGeneration:generation])
        [session startRunning];
    if (!session.running || ![self isActiveGeneration:generation]) {
        [output setSampleBufferDelegate:nil queue:NULL];
        if (session.running)
            [session stopRunning];
        return SFUnavailable;
    }
    *outSession = session;
    *outOutput = output;
    if (outChannels)
        *outChannels = channels;
    return SFOK;
}

- (void)observeVideoSession:(AVCaptureSession *)session {
    if (_videoErrorObserver) {
        [NSNotificationCenter.defaultCenter removeObserver:_videoErrorObserver];
        _videoErrorObserver = nil;
    }
    if (!session)
        return;
    __weak SFCamera *weakSelf = self;
    dispatch_queue_t queue = _queue;
    _videoErrorObserver = [NSNotificationCenter.defaultCenter
        addObserverForName:AVCaptureSessionRuntimeErrorNotification
                    object:session
                     queue:nil
                usingBlock:^(NSNotification *note) {
                    (void)note;
                    dispatch_async(queue, ^{
                        [weakSelf videoSessionFailed:session hardwareRefusal:NO];
                    });
                }];
}

- (void)observeCameraNotifications {
    NSNotificationCenter *center = NSNotificationCenter.defaultCenter;
    __weak SFCamera *weakSelf = self;
    dispatch_queue_t queue = _queue;
    id disconnected = [center addObserverForName:AVCaptureDeviceWasDisconnectedNotification
                                          object:nil
                                           queue:nil
                                      usingBlock:^(NSNotification *note) {
                                          AVCaptureDevice *device = note.object;
                                          if (![device isKindOfClass:AVCaptureDevice.class])
                                              return;
                                          NSString *deviceID = [device.uniqueID copy];
                                          dispatch_async(queue, ^{
                                              [weakSelf cameraDeviceDisconnected:deviceID];
                                          });
                                      }];
    id connected = [center addObserverForName:AVCaptureDeviceWasConnectedNotification
                                       object:nil
                                        queue:nil
                                   usingBlock:^(NSNotification *note) {
                                       AVCaptureDevice *device = note.object;
                                       if (![device isKindOfClass:AVCaptureDevice.class])
                                           return;
                                       NSString *deviceID = [device.uniqueID copy];
                                       dispatch_async(queue, ^{
                                           [weakSelf cameraDeviceConnected:deviceID];
                                       });
                                   }];
    [_observers addObject:disconnected];
    [_observers addObject:connected];
}

- (void)stopSessionsAsync:(NSArray<AVCaptureSession *> *)sessions {
    if (!sessions.count)
        return;
    dispatch_queue_t targetQueue =
        _cameraSetupQueue ?: dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0);
    __block NSArray<AVCaptureSession *> *sessionsToStop = [sessions copy];
    dispatch_group_async(_cameraWork, targetQueue, ^{
        @autoreleasepool {
            for (AVCaptureSession *session in sessionsToStop)
                [session stopRunning];
            sessionsToStop = nil;
        }
    });
}

- (void)stopSessionAsync:(AVCaptureSession *)session {
    if (!session)
        return;
    [self stopSessionsAsync:@[ session ]];
}

- (AVCaptureSession *)detachVideoSession {
    [self observeVideoSession:nil];
    [_videoOutput setSampleBufferDelegate:nil queue:NULL];
    AVCaptureSession *oldSession = _videoCapture;
    _videoCapture = nil;
    _videoOutput = nil;
    _videoPtsOffset = kCMTimeZero;
    _hasVideoPtsOffset = NO;
    _videoNeedsRebase = NO;
    return oldSession;
}

- (AVCaptureSession *)detachStandbyVideoSession {
    if (_standbyVideoErrorObserver) {
        [NSNotificationCenter.defaultCenter removeObserver:_standbyVideoErrorObserver];
        _standbyVideoErrorObserver = nil;
    }
    [_standbyVideoOutput setSampleBufferDelegate:nil queue:NULL];
    AVCaptureSession *oldSession = _standbyVideoCapture;
    _standbyVideoCapture = nil;
    _standbyVideoOutput = nil;
    return oldSession;
}

- (void)teardownVideoSession {
    [self advanceVideoGeneration];
    AVCaptureSession *oldSession = [self detachVideoSession];
    [self stopSessionAsync:oldSession];
}

- (void)teardownStandbyVideoSession {
    AVCaptureSession *oldSession = [self detachStandbyVideoSession];
    [self stopSessionAsync:oldSession];
}

- (BOOL)hasRunningVideoCapture {
    return _videoCapture != nil && _videoCapture.running && !_cameraDisconnected;
}

- (void)finishSwitchStayedWithReason:(SFProblem)reason {
    if (_closing)
        return;
    BOOL stillRunning = [self hasRunningVideoCapture];
    _switchStep = SFSwitchIdle;
    _switchTarget = nil;
    _switchPrevious = nil;
    _switchUsedFallback = NO;
    double t = [self currentTime];
    if (stillRunning) {
        if (_state.cameraAbsent == 2) {
            // Keep the still-running camera alive after a brief warmup stall; convert the
            // notice out of switching mode without double-counting cameraLosses and allow
            // a grace window for frames to resume before considering starvation recovery.
            _state.cameraAbsent = (t - _lastCameraVideo > SFCameraStallTimeout) ? 1 : 0;
            if (_state.cameraAbsent == 1) {
                _lastReconnectAttempt = t;
                _nextHoldPts = kCMTimeInvalid;
                _lastPreview = 0;
            }
        }
        _wasCameraAbsentBeforeSwitch = NO;
        [self publishWithSwitchOutcome:SFSwitchOutcomeStayed problem:reason];
        if (_state.cameraAbsent == 1)
            [self emitHoldingPicture];
    } else {
        if (_state.cameraAbsent != 1) {
            if (_state.cameraAbsent == 0 && !_wasCameraAbsentBeforeSwitch)
                _state.cameraLosses++;
            _state.cameraAbsent = 1;
            _lastReconnectAttempt = t;
            _nextHoldPts = kCMTimeInvalid;
            _lastPreview = 0;
        }
        _wasCameraAbsentBeforeSwitch = NO;
        [self publishWithSwitchOutcome:SFSwitchOutcomeStayed problem:reason];
        [self checkContinuity];
    }
}

- (void)finishSwitchRollbackFailed {
    if (_closing)
        return;
    [self advanceSwitchGeneration];
    [self teardownVideoSession];
    [self teardownStandbyVideoSession];
    _switchStep = SFSwitchIdle;
    _switchTarget = nil;
    _switchPrevious = nil;
    _switchUsedFallback = NO;
    _cameraDisconnected = YES;
    _state.cameraAbsent = 1;
    if (!_wasCameraAbsentBeforeSwitch)
        _state.cameraLosses++;
    _wasCameraAbsentBeforeSwitch = NO;
    _lastReconnectAttempt = [self currentTime];
    [self publishWithSwitchOutcome:SFSwitchOutcomeRollbackFailed problem:_switchProblem];
    [self emitHoldingPicture];
}

- (void)rollbackSwitchWithReason:(SFProblem)reason {
    if (_closing ||
        (_switchStep != SFSwitchCheckingTarget && _switchStep != SFSwitchWarmingTarget &&
         _switchStep != SFSwitchAwaitingStandbyFrame && _switchStep != SFSwitchOpeningTarget &&
         _switchStep != SFSwitchAwaitingTargetFrame))
        return;
    _switchStep = SFSwitchOpeningRollback;
    _switchProblem = reason;
    _state.cameraAbsent = 2;
    _nextHoldPts = kCMTimeInvalid;
    _lastPreview = 0;
    [self publish];
    uint64_t switchGen = [self advanceSwitchGeneration];
    [self advanceVideoGeneration];
    __block AVCaptureSession *failedSession = [self detachVideoSession];
    __block AVCaptureSession *failedStandby = [self detachStandbyVideoSession];
    NSString *previousID = _switchPrevious ?: _camera;
    [self emitHoldingPicture];

    __weak SFCamera *weakSelf = self;
    dispatch_group_t work = _cameraWork;
    dispatch_queue_t queue = _queue;
    dispatch_queue_t setupQueue = _cameraSetupQueue;
    dispatch_group_async(work, setupQueue, ^{
        SFCamera *strongSelf = weakSelf;
        @autoreleasepool {
            [failedStandby stopRunning];
            failedStandby = nil;
            [failedSession stopRunning];
            failedSession = nil;
        }
        if (!strongSelf || ![strongSelf isActiveSwitchGeneration:switchGen])
            return;

        AVCaptureSession *backSession = nil;
        AVCaptureVideoDataOutput *backOutput = nil;
        SFProblem backProblem = SFUnavailable;
        @autoreleasepool {
            backProblem = [strongSelf createVideoSession:&backSession
                                                  output:&backOutput
                                               forCamera:previousID
                                              generation:switchGen
                                               forSwitch:YES
                                                 standby:nil
                                         hardwareRefusal:NULL];
        }
        if (![strongSelf isActiveSwitchGeneration:switchGen]) {
            @autoreleasepool {
                [backOutput setSampleBufferDelegate:nil queue:NULL];
                [backSession stopRunning];
                backSession = nil;
                backOutput = nil;
            }
            return;
        }
        dispatch_group_async(work, queue, ^{
            if (strongSelf->_closing || ![strongSelf isActiveSwitchGeneration:switchGen] ||
                strongSelf->_switchStep != SFSwitchOpeningRollback) {
                [backOutput setSampleBufferDelegate:nil queue:NULL];
                [strongSelf stopSessionAsync:backSession];
                return;
            }
            if (backProblem == SFOK && backSession && backSession.running) {
                strongSelf->_videoCapture = backSession;
                strongSelf->_videoOutput = backOutput;
                strongSelf->_videoPtsOffset = kCMTimeZero;
                strongSelf->_hasVideoPtsOffset = NO;
                strongSelf->_videoNeedsRebase = YES;
                strongSelf->_switchStep = SFSwitchAwaitingRollbackFrame;
                strongSelf->_switchSessionStarted = [strongSelf currentTime];
                [strongSelf observeVideoSession:backSession];
            } else {
                [backOutput setSampleBufferDelegate:nil queue:NULL];
                [strongSelf stopSessionAsync:backSession];
                [strongSelf finishSwitchRollbackFailed];
            }
        });
    });
}

- (void)startLegacySwitchOpenTarget {
    if (_closing ||
        (_switchStep != SFSwitchCheckingTarget && _switchStep != SFSwitchWarmingTarget &&
         _switchStep != SFSwitchAwaitingStandbyFrame) ||
        !_switchTarget || !_switchPrevious || !_cameraSetupQueue)
        return;
    _switchUsedFallback = YES;
    _wasCameraAbsentBeforeSwitch = _wasCameraAbsentBeforeSwitch || (_state.cameraAbsent == 1);
    _switchStep = SFSwitchOpeningTarget;
    _state.cameraAbsent = 2; // Neutral holding picture active while deliberately switching.
    if (!_movie)
        _lastVideoPts = kCMTimeInvalid;
    _nextHoldPts = kCMTimeInvalid;
    _lastPreview = 0;
    [self publish];
    [self emitHoldingPicture];

    uint64_t switchGen = [self advanceSwitchGeneration];
    [self advanceVideoGeneration];
    __block AVCaptureSession *oldSession = [self detachVideoSession];
    __block AVCaptureSession *oldStandby = [self detachStandbyVideoSession];
    NSString *targetID = _switchTarget;
    NSString *previousID = _switchPrevious;
    __weak SFCamera *weakSelf = self;
    dispatch_group_t work = _cameraWork;
    dispatch_queue_t queue = _queue;
    dispatch_queue_t setupQueue = _cameraSetupQueue;
    dispatch_group_async(work, setupQueue, ^{
        SFCamera *strongSelf = weakSelf;
        @autoreleasepool {
            [oldStandby stopRunning];
            oldStandby = nil;
            [oldSession stopRunning];
            oldSession = nil;
        }
        if (!strongSelf || ![strongSelf isActiveSwitchGeneration:switchGen])
            return;

        AVCaptureSession *targetSession = nil;
        AVCaptureVideoDataOutput *targetOutput = nil;
        SFProblem targetProblem = SFUnavailable;
        @autoreleasepool {
            targetProblem = [strongSelf createVideoSession:&targetSession
                                                    output:&targetOutput
                                                 forCamera:targetID
                                                generation:switchGen
                                                 forSwitch:YES
                                                   standby:nil
                                           hardwareRefusal:NULL];
        }
        if (![strongSelf isActiveSwitchGeneration:switchGen]) {
            @autoreleasepool {
                [targetOutput setSampleBufferDelegate:nil queue:NULL];
                [targetSession stopRunning];
                targetSession = nil;
                targetOutput = nil;
            }
            return;
        }
        if (targetProblem == SFOK) {
            dispatch_group_async(work, queue, ^{
                if (strongSelf->_closing || ![strongSelf isActiveSwitchGeneration:switchGen] ||
                    strongSelf->_switchStep != SFSwitchOpeningTarget) {
                    [targetOutput setSampleBufferDelegate:nil queue:NULL];
                    [strongSelf stopSessionAsync:targetSession];
                    return;
                }
                if (!targetSession || !targetSession.running) {
                    [targetOutput setSampleBufferDelegate:nil queue:NULL];
                    [strongSelf stopSessionAsync:targetSession];
                    [strongSelf rollbackSwitchWithReason:SFUnavailable];
                    return;
                }
                strongSelf->_videoCapture = targetSession;
                strongSelf->_videoOutput = targetOutput;
                strongSelf->_videoPtsOffset = kCMTimeZero;
                strongSelf->_hasVideoPtsOffset = NO;
                strongSelf->_videoNeedsRebase = YES;
                strongSelf->_switchStep = SFSwitchAwaitingTargetFrame;
                strongSelf->_switchSessionStarted = [strongSelf currentTime];
                [strongSelf observeVideoSession:targetSession];
            });
            return;
        }

        // Target failed to open. Release it before reopening the original camera.
        @autoreleasepool {
            [targetOutput setSampleBufferDelegate:nil queue:NULL];
            [targetSession stopRunning];
            targetSession = nil;
            targetOutput = nil;
        }
        if (![strongSelf isActiveSwitchGeneration:switchGen])
            return;

        AVCaptureSession *backSession = nil;
        AVCaptureVideoDataOutput *backOutput = nil;
        SFProblem backProblem = SFUnavailable;
        @autoreleasepool {
            backProblem = [strongSelf createVideoSession:&backSession
                                                  output:&backOutput
                                               forCamera:previousID
                                              generation:switchGen
                                               forSwitch:YES
                                                 standby:nil
                                         hardwareRefusal:NULL];
        }
        if (![strongSelf isActiveSwitchGeneration:switchGen]) {
            @autoreleasepool {
                [backOutput setSampleBufferDelegate:nil queue:NULL];
                [backSession stopRunning];
                backSession = nil;
                backOutput = nil;
            }
            return;
        }
        dispatch_group_async(work, queue, ^{
            if (strongSelf->_closing || ![strongSelf isActiveSwitchGeneration:switchGen] ||
                strongSelf->_switchStep != SFSwitchOpeningTarget) {
                [backOutput setSampleBufferDelegate:nil queue:NULL];
                [strongSelf stopSessionAsync:backSession];
                return;
            }
            strongSelf->_switchProblem = targetProblem;
            if (backProblem == SFOK && backSession && backSession.running) {
                strongSelf->_videoCapture = backSession;
                strongSelf->_videoOutput = backOutput;
                strongSelf->_videoPtsOffset = kCMTimeZero;
                strongSelf->_hasVideoPtsOffset = NO;
                strongSelf->_videoNeedsRebase = YES;
                strongSelf->_switchStep = SFSwitchAwaitingRollbackFrame;
                strongSelf->_switchSessionStarted = [strongSelf currentTime];
                [strongSelf observeVideoSession:backSession];
            } else {
                [backOutput setSampleBufferDelegate:nil queue:NULL];
                [strongSelf stopSessionAsync:backSession];
                [strongSelf finishSwitchRollbackFailed];
            }
        });
    });
}

- (void)startStandbyWarmTarget {
    if (_closing || _switchStep != SFSwitchCheckingTarget || !_switchTarget || !_switchPrevious ||
        !_cameraSetupQueue)
        return;
    _switchStep = SFSwitchWarmingTarget;
    uint64_t switchGen = [self advanceSwitchGeneration];
    NSString *targetID = _switchTarget;
    __weak SFCamera *weakSelf = self;
    dispatch_group_t work = _cameraWork;
    dispatch_queue_t queue = _queue;
    dispatch_queue_t setupQueue = _cameraSetupQueue;
    dispatch_group_async(work, setupQueue, ^{
        SFCamera *strongSelf = weakSelf;
        if (!strongSelf || ![strongSelf isActiveSwitchGeneration:switchGen])
            return;

        AVCaptureSession *standbySession = nil;
        AVCaptureVideoDataOutput *standbyOutput = nil;
        __block SFProblem standbyProblem = SFUnavailable;
        SFStartWatch *watch = [SFStartWatch new];
        BOOL hardwareRefused = NO;
        BOOL targetStillPresent = NO;
        @autoreleasepool {
            standbyProblem = [strongSelf createVideoSession:&standbySession
                                                     output:&standbyOutput
                                                  forCamera:targetID
                                                 generation:switchGen
                                                  forSwitch:YES
                                                    standby:watch
                                            hardwareRefusal:&hardwareRefused];
            if (standbyProblem != SFOK && hardwareRefused &&
                [strongSelf isActiveSwitchGeneration:switchGen])
                targetStillPresent = [strongSelf isVideoDeviceAvailable:targetID];
        }
        if (![strongSelf isActiveSwitchGeneration:switchGen]) {
            @autoreleasepool {
                [standbyOutput setSampleBufferDelegate:nil queue:NULL];
                [standbySession stopRunning];
                standbySession = nil;
                standbyOutput = nil;
            }
            return;
        }
        dispatch_group_async(work, queue, ^{
            if (strongSelf->_closing || ![strongSelf isActiveSwitchGeneration:switchGen] ||
                strongSelf->_switchStep != SFSwitchWarmingTarget) {
                [standbyOutput setSampleBufferDelegate:nil queue:NULL];
                [strongSelf stopSessionAsync:standbySession];
                return;
            }
            if (standbyProblem == SFOK && standbySession) {
                strongSelf->_standbyVideoCapture = standbySession;
                strongSelf->_standbyVideoOutput = standbyOutput;
                strongSelf->_switchStep = SFSwitchAwaitingStandbyFrame;
                strongSelf->_standbyCatchupUntil = 0;
                strongSelf->_switchSessionStarted = [strongSelf currentTime];
                strongSelf->_standbyVideoErrorObserver = watch;
                BOOL ready = [watch activate:^(BOOL refused) {
                    dispatch_async(queue, ^{
                        [weakSelf videoSessionFailed:standbySession hardwareRefusal:refused];
                    });
                }];
                if (!ready || !standbySession.running)
                    [strongSelf handleStandbySessionFailure:SFUnavailable
                                       allowLegacyFallback:watch.refused];
                return;
            }
            if (standbySession || standbyOutput) {
                [standbyOutput setSampleBufferDelegate:nil queue:NULL];
                [strongSelf stopSessionAsync:standbySession];
                if (standbyProblem == SFOK)
                    standbyProblem = SFUnavailable;
            }
            // Hardware explicitly refused a simultaneous second session while the target is still
            // connected. Fall back once to the original single-session switch.
            if (standbyProblem == SFUnavailable && hardwareRefused && targetStillPresent &&
                !strongSelf->_switchUsedFallback) {
                strongSelf->_switchUsedFallback = YES;
                [strongSelf startLegacySwitchOpenTarget];
                return;
            }
            if ([strongSelf hasRunningVideoCapture]) {
                [strongSelf finishSwitchStayedWithReason:standbyProblem];
                return;
            }
            [strongSelf rollbackSwitchWithReason:standbyProblem];
        });
    });
}

- (void)startSwitchAvailabilityCheck {
    if (_closing || !_switchTarget || !_cameraSetupQueue)
        return;
    _switchStep = SFSwitchCheckingTarget;
    NSString *targetID = _switchTarget;
    uint64_t switchGen = [self advanceSwitchGeneration];
    __weak SFCamera *weakSelf = self;
    dispatch_group_t work = _cameraWork;
    dispatch_queue_t queue = _queue;
    dispatch_group_async(work, _cameraSetupQueue, ^{
        SFCamera *strongSelf = weakSelf;
        BOOL available = NO;
        @autoreleasepool {
            available = strongSelf && [strongSelf isActiveSwitchGeneration:switchGen] &&
                        [strongSelf isVideoDeviceAvailable:targetID];
        }
        dispatch_group_async(work, queue, ^{
            if (!strongSelf || strongSelf->_closing ||
                ![strongSelf isActiveSwitchGeneration:switchGen] ||
                strongSelf->_switchStep != SFSwitchCheckingTarget ||
                ![strongSelf->_switchTarget isEqualToString:targetID])
                return;
            if (!available) {
                BOOL usedFallback = strongSelf->_switchUsedFallback;
                BOOL oldRunning = [strongSelf hasRunningVideoCapture];
                if (!oldRunning && usedFallback) {
                    [strongSelf rollbackSwitchWithReason:SFUnavailable];
                    return;
                }
                [strongSelf finishSwitchStayedWithReason:SFUnavailable];
                return;
            }
            if ([strongSelf hasRunningVideoCapture] && !strongSelf->_switchUsedFallback)
                [strongSelf startStandbyWarmTarget];
            else
                [strongSelf startLegacySwitchOpenTarget];
        });
    });
}

- (void)handleStandbySessionFailure:(SFProblem)reason allowLegacyFallback:(BOOL)allowFallback {
    if (_closing || _switchStep != SFSwitchAwaitingStandbyFrame)
        return;
    [self advanceSwitchGeneration];
    [self teardownStandbyVideoSession];
    BOOL oldRunning = [self hasRunningVideoCapture];
    if (allowFallback && !_switchUsedFallback && _switchTarget) {
        _switchUsedFallback = YES;
        if (oldRunning) {
            // Confirm the target is still attached before interrupting the live camera
            // with a single-session fallback switch.
            [self startSwitchAvailabilityCheck];
        } else {
            [self startLegacySwitchOpenTarget];
        }
        return;
    }
    if (oldRunning) {
        [self finishSwitchStayedWithReason:reason];
        return;
    }
    [self rollbackSwitchWithReason:reason];
}

- (void)beginSwitchToCamera:(NSString *)targetID {
    if (_closing || _state.done || _state.problem || !_camera || !_mic || !_audioCapture ||
        !_cameraSetupQueue || !_state.audio || _state.preview == 0 || _switchStep != SFSwitchIdle ||
        [targetID isEqualToString:_camera]) {
        if (!_closing && _switchStep == SFSwitchIdle)
            [self publishWithSwitchOutcome:SFSwitchOutcomeIdle problem:SFOK];
        return;
    }
    if (_reconnecting)
        [self advanceVideoGeneration];
    _switchTarget = [targetID copy];
    _switchPrevious = [_camera copy];
    _switchProblem = SFOK;
    _switchUsedFallback = NO;
    _wasCameraAbsentBeforeSwitch = (_state.cameraAbsent == 1);
    [self startSwitchAvailabilityCheck];
}

- (void)cameraDeviceDisconnected:(NSString *)deviceID {
    if (_closing || !_state.audio || !deviceID.length)
        return;
    if (_switchStep == SFSwitchCheckingTarget || _switchStep == SFSwitchWarmingTarget) {
        if ([deviceID isEqualToString:_switchTarget]) {
            [self advanceSwitchGeneration];
            if ([self hasRunningVideoCapture] ||
                (_switchStep == SFSwitchCheckingTarget && !_switchUsedFallback))
                [self finishSwitchStayedWithReason:SFUnavailable];
            else
                [self rollbackSwitchWithReason:SFUnavailable];
            return;
        }
        if ([deviceID isEqualToString:_camera]) {
            _cameraDisconnected = YES;
            [self teardownVideoSession];
            [self checkContinuity];
        }
        return;
    }
    if (_switchStep == SFSwitchAwaitingStandbyFrame) {
        if ([deviceID isEqualToString:_switchTarget]) {
            [self handleStandbySessionFailure:SFUnavailable allowLegacyFallback:NO];
            return;
        }
        if ([deviceID isEqualToString:_camera]) {
            _cameraDisconnected = YES;
            [self teardownVideoSession];
            [self checkContinuity];
        }
        return;
    }
    if (_switchStep == SFSwitchAwaitingTargetFrame) {
        if ([deviceID isEqualToString:_switchTarget])
            [self rollbackSwitchWithReason:SFUnavailable];
        return;
    }
    if (_switchStep == SFSwitchAwaitingRollbackFrame) {
        if ([deviceID isEqualToString:_camera])
            [self finishSwitchRollbackFailed];
        return;
    }
    if (_switchStep == SFSwitchOpeningTarget || _switchStep == SFSwitchOpeningRollback)
        return;
    if (![deviceID isEqualToString:_camera])
        return;
    _cameraDisconnected = YES;
    [self teardownVideoSession];
    [self checkContinuity];
}

- (void)videoSessionFailed:(AVCaptureSession *)session hardwareRefusal:(BOOL)hardwareRefusal {
    if (_closing || !session)
        return;
    if (session == _standbyVideoCapture) {
        if (_switchStep == SFSwitchAwaitingStandbyFrame)
            [self handleStandbySessionFailure:SFUnavailable allowLegacyFallback:hardwareRefusal];
        return;
    }
    if (session != _videoCapture)
        return;
    if (_switchStep == SFSwitchAwaitingTargetFrame) {
        [self rollbackSwitchWithReason:SFUnavailable];
        return;
    }
    if (_switchStep == SFSwitchAwaitingRollbackFrame) {
        [self finishSwitchRollbackFailed];
        return;
    }
    if (!_state.audio) {
        [self stop:SFInterrupted];
        return;
    }
    _cameraDisconnected = YES;
    [self teardownVideoSession];
    [self checkContinuity];
}

- (void)cameraDeviceConnected:(NSString *)deviceID {
    if (_closing || !_state.audio || _switchStep != SFSwitchIdle || _videoCapture || _reconnecting)
        return;
    if (![deviceID isEqualToString:_camera])
        return;
    [self reconnectCamera];
}

- (void)reconnectCamera {
    if (_closing || !_state.audio || !_camera || !_cameraSetupQueue || _videoCapture ||
        _reconnecting || _switchStep != SFSwitchIdle)
        return;
    _reconnecting = YES;
    _lastReconnectAttempt = [self currentTime];
    NSString *cameraID = _camera;
    uint64_t generation = [self advanceVideoGeneration];
    __weak SFCamera *weakSelf = self;
    dispatch_group_t work = _cameraWork;
    dispatch_queue_t queue = _queue;
    dispatch_queue_t setupQueue = _cameraSetupQueue;
    dispatch_group_async(work, setupQueue, ^{
        SFCamera *strongSelf = weakSelf;
        if (!strongSelf || ![strongSelf isActiveGeneration:generation]) {
            dispatch_group_async(work, queue, ^{
                if (strongSelf)
                    strongSelf->_reconnecting = NO;
            });
            return;
        }
        AVCaptureSession *session = nil;
        AVCaptureVideoDataOutput *output = nil;
        SFProblem problem = SFUnavailable;
        @autoreleasepool {
            problem = [strongSelf createVideoSession:&session
                                               output:&output
                                            forCamera:cameraID
                                           generation:generation
                                            forSwitch:NO
                                              standby:nil
                                      hardwareRefusal:NULL];
        }
        if (![strongSelf isActiveGeneration:generation]) {
            @autoreleasepool {
                [output setSampleBufferDelegate:nil queue:NULL];
                [session stopRunning];
                session = nil;
                output = nil;
            }
            dispatch_group_async(work, queue, ^{
                strongSelf->_reconnecting = NO;
            });
            return;
        }
        dispatch_group_async(work, queue, ^{
            strongSelf->_reconnecting = NO;
            if (problem != SFOK || !session || !session.running || strongSelf->_closing ||
                ![strongSelf isActiveGeneration:generation] || strongSelf->_videoCapture ||
                strongSelf->_switchStep != SFSwitchIdle) {
                [output setSampleBufferDelegate:nil queue:NULL];
                [strongSelf stopSessionAsync:session];
                return;
            }
            strongSelf->_videoCapture = session;
            strongSelf->_videoOutput = output;
            strongSelf->_videoPtsOffset = kCMTimeZero;
            strongSelf->_hasVideoPtsOffset = NO;
            strongSelf->_videoNeedsRebase = YES;
            strongSelf->_cameraDisconnected = NO;
            [strongSelf observeVideoSession:session];
        });
    });
}

- (void)connect {
    uint64_t generation = _videoGeneration;
    if (_closing || !_camera || !_cameraSetupQueue || ![self isActiveGeneration:generation])
        return;
    NSString *cameraID = [_camera copy];
    NSString *micID = [_mic copy];
    __weak SFCamera *weakSelf = self;
    dispatch_group_t work = _cameraWork;
    dispatch_queue_t queue = _queue;
    dispatch_queue_t setupQueue = _cameraSetupQueue;
    dispatch_group_async(work, setupQueue, ^{
        SFCamera *strongSelf = weakSelf;
        if (!strongSelf || ![strongSelf isActiveGeneration:generation])
            return;
        AVCaptureSession *audioSession = nil;
        AVCaptureAudioDataOutput *audioOutput = nil;
        uint32_t inputChannels = 2;
        AVCaptureSession *videoSession = nil;
        AVCaptureVideoDataOutput *videoOutput = nil;
        SFProblem problem = SFOK;
        @autoreleasepool {
            if (![strongSelf isVideoDeviceAvailable:cameraID]) {
                problem = SFUnavailable;
            } else {
                if (micID) {
                    problem = [strongSelf createAudioSession:&audioSession
                                                      output:&audioOutput
                                                    channels:&inputChannels
                                                      forMic:micID
                                                  generation:generation];
                }
                if (problem == SFOK) {
                    problem = [strongSelf createVideoSession:&videoSession
                                                      output:&videoOutput
                                                   forCamera:cameraID
                                                  generation:generation
                                                   forSwitch:NO
                                                     standby:nil
                                             hardwareRefusal:NULL];
                    if (problem != SFOK) {
                        [audioOutput setSampleBufferDelegate:nil queue:NULL];
                        [audioSession stopRunning];
                        audioSession = nil;
                        audioOutput = nil;
                    }
                }
            }
        }
        if (![strongSelf isActiveGeneration:generation]) {
            @autoreleasepool {
                [videoOutput setSampleBufferDelegate:nil queue:NULL];
                [audioOutput setSampleBufferDelegate:nil queue:NULL];
                [videoSession stopRunning];
                [audioSession stopRunning];
                videoSession = nil;
                videoOutput = nil;
                audioSession = nil;
                audioOutput = nil;
            }
            return;
        }
        dispatch_group_async(work, queue, ^{
            if (strongSelf->_closing || ![strongSelf isActiveGeneration:generation]) {
                [videoOutput setSampleBufferDelegate:nil queue:NULL];
                [audioOutput setSampleBufferDelegate:nil queue:NULL];
                NSMutableArray<AVCaptureSession *> *stale = [NSMutableArray arrayWithCapacity:2];
                if (videoSession)
                    [stale addObject:videoSession];
                if (audioSession)
                    [stale addObject:audioSession];
                [strongSelf stopSessionsAsync:stale];
                return;
            }
            if (problem != SFOK || !videoSession || !videoSession.running ||
                (micID && (!audioSession || !audioSession.running))) {
                [videoOutput setSampleBufferDelegate:nil queue:NULL];
                [audioOutput setSampleBufferDelegate:nil queue:NULL];
                NSMutableArray<AVCaptureSession *> *stale = [NSMutableArray arrayWithCapacity:2];
                if (videoSession)
                    [stale addObject:videoSession];
                if (audioSession)
                    [stale addObject:audioSession];
                [strongSelf stopSessionsAsync:stale];
                [strongSelf stop:problem != SFOK ? problem : SFUnavailable];
                return;
            }
            strongSelf->_inputChannels = inputChannels;
            strongSelf->_audioCapture = audioSession;
            strongSelf->_audioOutput = audioOutput;
            strongSelf->_videoCapture = videoSession;
            strongSelf->_videoOutput = videoOutput;
            strongSelf->_videoPtsOffset = kCMTimeZero;
            strongSelf->_hasVideoPtsOffset = NO;
            strongSelf->_videoNeedsRebase = YES;
            [strongSelf observeVideoSession:videoSession];
            if (strongSelf->_mic)
                [strongSelf observeCameraNotifications];
            [strongSelf beginTimer];
        });
    });
}

- (void)beginTimer {
    _lastAudio = _lastVideo = _lastCameraVideo = [self currentTime];
    _nextPatternTick = _lastAudio;
    _timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, _queue);
    BOOL patternAudio = !_camera && _state.audio;
    uint64_t periodNs =
        (uint64_t)llround(((double)NSEC_PER_SEC * (double)_profile.fpsDen) / (double)_profile.fpsNum);
    if (!periodNs)
        periodNs = NSEC_PER_SEC / 30;
    dispatch_source_set_timer(_timer, dispatch_time(DISPATCH_TIME_NOW, 0),
                              patternAudio ? DISPATCH_TIME_FOREVER : periodNs, NSEC_PER_MSEC);
    __weak SFCamera *owner = self;
    dispatch_source_set_event_handler(_timer, ^{
        SFCamera *camera = owner;
        if (!camera || !camera->_timer)
            return;
        if (patternAudio) {
            int64_t delay = [camera deliverPatternAudio];
            if (camera->_timer)
                dispatch_source_set_timer(camera->_timer, dispatch_time(DISPATCH_TIME_NOW, delay),
                                          DISPATCH_TIME_FOREVER, NSEC_PER_MSEC);
        } else {
            unsigned long ticks = camera->_camera ? 1 : dispatch_source_get_data(camera->_timer);
            for (unsigned long i = 0; i < MIN(ticks, 3ul) && !camera->_closing; ++i)
                [camera tickLateBy:0.];
        }
    });
    dispatch_resume(_timer);
}

- (void)emitHoldingPicture {
    if (_closing || !_state.audio || !_hasAudioClock)
        return;
    if (_movie && !CMTIME_IS_VALID(_movie.origin))
        return;
    if ([self currentTime] < _holdCatchupUntil ||
        (_switchStep == SFSwitchAwaitingStandbyFrame && [self currentTime] < _standbyCatchupUntil))
        return;
    if (!_holdPicture)
        _holdPicture = SFHoldingPictureForProfile(_profile);
    if (!_holdPicture)
        return;
    int64_t stepSamples = llround(48000.0 * (double)_profile.fpsDen / (double)_profile.fpsNum);
    CMTime step = CMTimeMake(MAX((int64_t)1, stepSamples), 48000);
    if (!CMTIME_IS_VALID(_nextHoldPts)) {
        CMTime start = (_movie && !CMTIME_IS_VALID(_lastVideoPts)) ? _movie.origin : _audioClockPts;
        if (_movie && CMTimeCompare(start, _movie.origin) < 0)
            start = _movie.origin;
        if (CMTIME_IS_VALID(_lastVideoPts) && CMTimeCompare(start, _lastVideoPts) <= 0)
            start = CMTimeAdd(_lastVideoPts, step);
        _nextHoldPts = start;
    }
    CMTime lagLimit = CMTimeSubtract(_audioClockPts, CMTimeMake(12000, 48000));
    // Always give the first keyframe the audio origin. Later holds can skip
    // stale picture time without trimming the opening music at the receiver.
    if (CMTIME_IS_VALID(_lastVideoPts) && CMTimeCompare(_nextHoldPts, lagLimit) < 0) {
        _nextHoldPts = _audioClockPts;
        if (CMTIME_IS_VALID(_lastVideoPts) && CMTimeCompare(_nextHoldPts, _lastVideoPts) <= 0)
            _nextHoldPts = CMTimeAdd(_lastVideoPts, step);
    }
    BOOL emitted = NO;
    for (int i = 0; i < 4 && CMTimeCompare(_nextHoldPts, _audioClockEnd) < 0; i++) {
        CMTime pts = _nextHoldPts;
        _nextHoldPts = CMTimeAdd(_nextHoldPts, step);
        _lastVideo = [self currentTime];
        if (_movie) {
            [_movie video:_holdPicture time:pts duration:step];
            if (_movie.problem) {
                [self stop:_movie.problem];
                return;
            }
            _state.holdingFrames++;
        }
        _lastVideoPts = pts;
        emitted = YES;
    }
    if (emitted)
        [self updatePreview:_holdPicture at:_lastVideo];
}

- (void)checkContinuity {
    if (_closing)
        return;
    if (_movie.problem) {
        [self stop:_movie.problem];
        return;
    }
    double t = [self currentTime];
    if (!_state.audio) {
        if ((_camera && !_videoCapture.running) || t - _lastVideo > 3)
            [self stop:SFInterrupted];
        return;
    }
    if ((_camera && !_audioCapture.running) || t - _lastAudio > 3) {
        [self stop:SFInterrupted];
        return;
    }
    if (_switchStep == SFSwitchOpeningTarget || _switchStep == SFSwitchAwaitingTargetFrame ||
        _switchStep == SFSwitchOpeningRollback || _switchStep == SFSwitchAwaitingRollbackFrame) {
        if (_switchStep == SFSwitchAwaitingTargetFrame &&
            (!_videoCapture || !_videoCapture.running ||
             t - _switchSessionStarted > SFCameraSwitchFrameTimeout)) {
            [self rollbackSwitchWithReason:SFUnavailable];
            return;
        }
        if (_switchStep == SFSwitchAwaitingRollbackFrame &&
            (!_videoCapture || !_videoCapture.running ||
             t - _switchSessionStarted > SFCameraSwitchFrameTimeout)) {
            [self finishSwitchRollbackFailed];
            return;
        }
        [self emitHoldingPicture];
        return;
    }
    if (_switchStep == SFSwitchAwaitingStandbyFrame) {
        if (!_standbyVideoCapture || !_standbyVideoCapture.running) {
            [self handleStandbySessionFailure:SFUnavailable allowLegacyFallback:NO];
            return;
        }
        if (t - _switchSessionStarted > SFCameraSwitchFrameTimeout) {
            [self handleStandbySessionFailure:SFUnavailable allowLegacyFallback:NO];
            return;
        }
    }
    if (_camera && _videoCapture && !_videoCapture.running) {
        _cameraDisconnected = YES;
        [self teardownVideoSession];
    }
    BOOL videoDown = (_camera && (_cameraDisconnected || !_videoCapture.running)) ||
                     (t - _lastCameraVideo > SFCameraStallTimeout);
    if (videoDown) {
        if (_switchStep == SFSwitchWarmingTarget ||
            _switchStep == SFSwitchAwaitingStandbyFrame) {
            if (_state.cameraAbsent == 0) {
                _state.cameraLosses++;
                _wasCameraAbsentBeforeSwitch = YES;
            }
            if (_state.cameraAbsent != 2) {
                _state.cameraAbsent = 2;
                _nextHoldPts = kCMTimeInvalid;
                _lastPreview = 0;
                [self publish];
            }
            [self emitHoldingPicture];
            return;
        }
        if (_state.cameraAbsent != 1) {
            _state.cameraAbsent = 1;
            _state.cameraLosses++;
            if (_switchStep == SFSwitchCheckingTarget)
                _wasCameraAbsentBeforeSwitch = YES;
            if (_videoCapture)
                _lastReconnectAttempt = t;
            _nextHoldPts = kCMTimeInvalid;
            _lastPreview = 0;
            [self publish];
        }
        if (_camera && _videoCapture && !_reconnecting && _switchStep == SFSwitchIdle &&
            t - _lastCameraVideo > SFCameraSwitchFrameTimeout &&
            t - _lastReconnectAttempt >= SFCameraReconnectInterval) {
            // A running session that produces zero frames past the starvation grace window
            // is wedged; recycle it via reconnect while holding picture keeps sound uninterrupted.
            _cameraDisconnected = YES;
            [self teardownVideoSession];
            [self reconnectCamera];
        } else if (_camera && !_videoCapture && !_reconnecting && _switchStep == SFSwitchIdle &&
                   t - _lastReconnectAttempt >= SFCameraReconnectInterval) {
            [self reconnectCamera];
        }
        [self emitHoldingPicture];
    }
}

// Re-arm against the next 48 kHz block. An early wake must wait only
// the remaining fraction, never a whole picture period. Limit catch-up
// to three blocks per turn so capture commands can still run. Record
// can reset the generated frame number but never this input clock.
- (int64_t)deliverPatternAudio {
    for (int i = 0; i < 3 && !_closing; ++i) {
        // Close invalidates immediately, but its owner-queue stop block
        // can only run after this turn. Never replay debt after Stop.
        @synchronized(self) {
            if (_stopRequested)
                break;
        }
        double arrival = [self currentTime];
        double late = arrival - _nextPatternTick;
#ifdef SF_AUDIT_ENCODER
        if (!i && late < -0.001)
            _earlyWakeups++;
#endif
        if (late < -0.001)
            break;
        if (late > 3.) {
            [self stop:SFInterrupted];
            return 0;
        }
        double frameSpan = (double)_profile.fpsDen / (double)_profile.fpsNum;
        _nextPatternTick += frameSpan;
        @autoreleasepool {
            [self tickLateBy:late];
        }
#ifdef SF_AUDIT_ENCODER
        if (i)
            _catchups++;
        else if (late >= frameSpan * 0.5)
            _lateWakeups++;
        _worstArrival = MAX(_worstArrival, late);
        double elapsed = [self currentTime] - arrival;
        _worstTurn = MAX(_worstTurn, elapsed);
#endif
    }
    double remaining = _nextPatternTick - [self currentTime];
    return remaining > 0. ? (int64_t)ceil(remaining * NSEC_PER_SEC) : 0;
}

- (void)tickLateBy:(double)late {
    if (_closing)
        return;
    if (_movie.problem) {
        [self stop:_movie.problem];
        return;
    }
    if (!_camera) {
        // Preserve the opening picture and always prioritise the sound.
        // When half a frame late, relieve the second encoder first. Try
        // it at least every fifth usable picture. Only omit a whole raw
        // picture when a newer one is due and we're already 50 ms behind.
        // Never move a counter, drop compressed references or hide an
        // omission from either the operator or the picture audit.
        BOOL pressure = _movie.frames > 0 && !_testCameraLoss && CMTIME_IS_NUMERIC(_lastVideoPts);
        BOOL skip = pressure && late >= 0.050;
        double frameSpan = (double)_profile.fpsDen / (double)_profile.fpsNum;
        BOOL reduce = pressure && _movie.relay.adaptive && late >= frameSpan * 0.5 &&
                      _patternReduced < 4;
#ifdef SF_AUDIT_ENCODER
        if (!skip && reduce)
            _patternShed++;
#endif
        if (!skip)
            _patternReduced = reduce ? _patternReduced + 1 : 0;
        if (_exerciseEncoders) {
            // Two distinct 200 ms windows, on the generated source only.
            _movie.simulateBusy = _testFrame >= 72 && _testFrame < 78;
        }
        _movie.relay.simulateBusy = reduce ||
                                     (_exerciseEncoders && _testFrame >= 102 && _testFrame < 108);
        int64_t fpsCycle = MAX((int64_t)1, (int64_t)llround((double)_profile.fpsNum / (double)_profile.fpsDen));
        int64_t second = _testFrame / fpsCycle;
        BOOL cameraBlackout = _testCameraLoss && _movie &&
                              (_testOpeningLoss ? second < 3 : second >= 2 && second <= 8);
        if (_state.audio) {
            CMSampleBufferRef audio = SFPulseForProfile(_testFrame, _profile);
            if (!audio) {
                [self stop:SFNoMedia];
                return;
            }
            [self audio:audio patternLateness:late];
            CFRelease(audio);
            if (_closing)
                return;
        }
        if (skip) {
            _patternSkipped++;
        } else if (!cameraBlackout) {
            CVPixelBufferRef pixel = SFPatternForProfile(_testFrame, _profile);
            if (!pixel) {
                [self stop:SFNoMedia];
                return;
            }
            CMTime pts = CMTimeMake(_testFrame * (int64_t)_profile.fpsDen, (int32_t)_profile.fpsNum);
            CMTime dur = CMTimeMake((int32_t)_profile.fpsDen, (int32_t)_profile.fpsNum);
            [self video:pixel time:pts duration:dur];
            CVPixelBufferRelease(pixel);
        }
        _testFrame++;
    }
    [self checkContinuity];
}

- (void)captureOutput:(AVCaptureOutput *)output
    didOutputSampleBuffer:(CMSampleBufferRef)sample
           fromConnection:(AVCaptureConnection *)connection {
    (void)connection;
    [self receiveOutput:output sample:sample];
}

- (void)receiveOutput:(AVCaptureOutput *)output sample:(CMSampleBufferRef)sample {
    if (_closing || !output)
        return;
    if (output == _videoOutput || output == _standbyVideoOutput) {
        BOOL isStandby = (output == _standbyVideoOutput);
        AVCaptureSession *sourceSession = isStandby ? _standbyVideoCapture : _videoCapture;
        CMTime pts = CMSampleBufferGetPresentationTimeStamp(sample);
        CMTime duration = CMSampleBufferGetDuration(sample);
        if (!CMTIME_IS_NUMERIC(duration) || duration.value <= 0)
            duration = CMTimeMake((int32_t)_profile.fpsDen, (int32_t)_profile.fpsNum);
        if (_audioCapture) {
            CMClockRef videoClock = sessionClock(sourceSession);
            CMClockRef audioClock = sessionClock(_audioCapture);
            if (videoClock && audioClock && videoClock != audioClock && CMTIME_IS_NUMERIC(pts))
                pts = CMSyncConvertTime(pts, videoClock, audioClock);
        }
        // Keep the session timestamp intact for duplicate detection.
        // Only the programme timestamp follows clock corrections.
        CVPixelBufferRef image = CMSampleBufferGetImageBuffer(sample);
        if (isStandby)
            [self standbyVideo:image time:pts duration:duration];
        else
            [self video:image time:pts duration:duration];
    } else if (output == _audioOutput) {
        [self audio:sample patternLateness:0.];
    }
}

- (void)captureOutput:(AVCaptureOutput *)output
    didDropSampleBuffer:(CMSampleBufferRef)sample
         fromConnection:(AVCaptureConnection *)connection {
    (void)sample;
    (void)connection;
    if (output == _videoOutput && _movie && !_closing) {
        _state.dropped++;
        [self publish];
    }
}

// Give the movie and stream one immutable stereo sample with the input
// timestamp. Neither can retain a pointer into the mixer's reusable storage.
- (CMSampleBufferRef)programme:(const float *)stereo frames:(size_t)frames
                         time:(CMTime)pts CF_RETURNS_RETAINED {
    if (!_stereo) {
        AudioStreamBasicDescription desc = {
            .mSampleRate = 48000, .mFormatID = kAudioFormatLinearPCM,
            .mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
            .mBytesPerPacket = 8, .mFramesPerPacket = 1, .mBytesPerFrame = 8,
            .mChannelsPerFrame = 2, .mBitsPerChannel = 32
        };
        if (CMAudioFormatDescriptionCreate(NULL, &desc, 0, NULL, 0, NULL, NULL, &_stereo))
            return NULL;
    }
    CMBlockBufferRef block = NULL;
    CMSampleBufferRef result = NULL;
    size_t bytes = frames * 8;
    if (!CMBlockBufferCreateWithMemoryBlock(NULL, NULL, bytes, NULL, NULL, 0, bytes, 0, &block)) {
        if (!CMBlockBufferReplaceDataBytes(stereo, block, 0, bytes))
            CMAudioSampleBufferCreateReadyWithPacketDescriptions(
                NULL, block, _stereo, frames, pts, NULL, &result);
        CFRelease(block);
    }
    return result;
}

- (void)audio:(CMSampleBufferRef)sample patternLateness:(double)late {
    if (_closing)
        return;
    _lastAudio = [self currentTime];
    // Read both timestamps on the microphone session clock, before any
    // programme correction. The generated source has no hardware clock.
    CMTime sourcePts = CMSampleBufferGetPresentationTimeStamp(sample);
    int64_t deliveryUs = -1;
    // Headphones need the same observation during preview and even if
    // the WAV has retired. Never use wall time or compare clock epochs.
    if (_camera && CMTIME_IS_NUMERIC(sourcePts)) {
        CMClockRef clock = sessionClock(_audioCapture);
        CMTime delivered = clock ? CMClockGetTime(clock) : kCMTimeInvalid;
        if (_useFakeTime)
            delivered = CMTimeMakeWithSeconds(_lastAudio, 1000000000);
        if (CMTIME_IS_NUMERIC(delivered) && delivered.epoch == sourcePts.epoch &&
            CMTimeCompare(delivered, sourcePts) >= 0) {
            CMTime age = CMTimeConvertScale(CMTimeSubtract(delivered, sourcePts), 1000000,
                                            kCMTimeRoundingMethod_Default);
            if (CMTIME_IS_NUMERIC(age))
                deliveryUs = age.value;
        }
    }
    const AudioStreamBasicDescription *desc =
        CMAudioFormatDescriptionGetStreamBasicDescription(CMSampleBufferGetFormatDescription(sample));
    if (!desc || desc->mFormatID != kAudioFormatLinearPCM || desc->mBitsPerChannel != 32 ||
        desc->mBytesPerFrame != 4 * _inputChannels || !(desc->mFormatFlags & kAudioFormatFlagIsFloat) ||
        (desc->mFormatFlags & (kAudioFormatFlagIsBigEndian | kAudioFormatFlagIsNonInterleaved)) ||
        desc->mChannelsPerFrame != _inputChannels || desc->mSampleRate != 48000) {
        [self stop:SFFormat];
        return;
    }
    CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sample);
    char *data = NULL;
    size_t size = 0;
    int64_t peaks[2] = {0};
    // Inspect every channel independently, including non-contiguous blocks.
    size_t length = block ? CMBlockBufferGetDataLength(block) : 0;
    CMItemCount frames = CMSampleBufferGetNumSamples(sample);
    if (frames < 1 || frames > 48000 || length != (size_t)frames * desc->mBytesPerFrame) {
        [self stop:SFFormat];
        return;
    }
    // A generated block is due when complete. Catch-up callbacks can
    // arrive long after that deadline. Age the oldest sample for the
    // headphone queue without moving the programme's 48 kHz timeline.
    if (!_camera)
        deliveryUs = llround((MAX(0., late) + (double)frames / 48000.) * 1000000.);
    __attribute__((objc_precise_lifetime)) NSMutableData *copy = nil;
    if (CMBlockBufferGetDataPointer(block, 0, &size, NULL, &data) || size < length) {
        copy = [NSMutableData dataWithLength:length];
        if (CMBlockBufferCopyDataBytes(block, 0, length, copy.mutableBytes)) {
            [self stop:SFFormat];
            return;
        }
        data = copy.mutableBytes;
    }
    bool reset = false;
    const float *mix = studio_mix(_bus, _movie.master, _movie != nil, data, _inputChannels,
                                  frames, &reset, deliveryUs);
    if (reset)
        [self clearLevels];
    if (!mix || !studio_measure(&_state.soundcheck, (const uint8_t *)mix, frames * 8, peaks)) {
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
    if (_movie && _testClockFault) {
        // Only the generated pilot. Perturb its driver timestamps without
        // changing a sample, including two blocks with no usable clock.
        if (_testFrame == 50)
            sourcePts = CMTimeAdd(sourcePts, CMTimeMake(1, 48000));
        else if (_testFrame >= 51 && _testFrame < 55)
            sourcePts = CMTimeAdd(sourcePts, CMTimeMake(4801, 48000));
        else if (_testFrame == 57 || _testFrame == 58)
            sourcePts = kCMTimeInvalid;
    }
    CMTime audioPts = sourcePts;
    if (_movie) {
        // Keep every captured frame even when a driver jumps backwards or
        // repeats a timestamp. Keep the original observation for the audit.
        if (CMTIME_IS_NUMERIC(_movie.origin) && CMTIME_IS_NUMERIC(_audioClockEnd))
            audioPts = _audioClockEnd;
        else if (!CMTIME_IS_NUMERIC(audioPts)) {
            CMClockRef clock = sessionClock(_audioCapture);
            audioPts = clock ? CMClockGetTime(clock) : kCMTimeZero;
        }
        audioPts = CMTimeConvertScale(audioPts, 48000, kCMTimeRoundingMethod_Default);
        if (CMTIME_IS_NUMERIC(sourcePts))
            _audioCorrection = CMTimeSubtract(audioPts, sourcePts);
    }
    if (CMTIME_IS_NUMERIC(audioPts)) {
        _audioClockPts = audioPts;
        _audioClockEnd = CMTimeAdd(audioPts, CMTimeMake(frames, 48000));
        _hasAudioClock = YES;
    }
    if (_movie) {
        CMSampleBufferRef programme = [self programme:mix frames:frames time:audioPts];
        if (!programme) {
            [self stop:SFFormat];
            return;
        }
        [_movie audio:programme sourceTime:sourcePts];
        CFRelease(programme);
    }
    // The relay has 16 nonblocking slots. A late opening picture otherwise
    // releases half a second of waiting sound in one burst. Prime the video
    // clock early, independently of the visible camera-loss warning.
    if (_movie && !_movie.problem && CMTIME_IS_VALID(_movie.origin) &&
        !CMTIME_IS_VALID(_lastVideoPts) &&
        (++_openingAudioBlocks >= 6 ||
         CMTimeCompare(CMTimeSubtract(audioPts, _movie.origin), CMTimeMake(1, 10)) >= 0))
        [self emitHoldingPicture];
    if (_movie.problem)
        [self stop:_movie.problem];
    else if (_lastAudio - _lastVideo > 0.1)
        [self publish]; // Keep meters moving through short picture stalls.
}

- (void)updatePreview:(CVPixelBufferRef)pixel
                   at:(double)timestamp
        commitOutcome:(BOOL)commitOutcome
              outcome:(SFSwitchOutcome)outcome
              problem:(SFProblem)problem {
    // Preview is a bounded, replaceable sample. Never queue images for the UI.
    if (!commitOutcome && _lastPreview != 0 && timestamp - _lastPreview < 1. / 16.) {
        [self publish];
        return;
    }
    _lastPreview = timestamp;
    BOOL scaledOk = SFScalePixelBufferToPreviewRGBA(&_previewScaler, &_previewBgra, pixel,
                                                    _small.mutableBytes);
    if (!scaledOk) {
        if (!_state.audio)
            [self stop:SFFormat];
        else if (commitOutcome)
            [self publishWithSwitchOutcome:outcome problem:problem];
        return;
    }
    [self refreshStateFromMovie];
    @synchronized(self) {
        memcpy(_rgba.mutableBytes, _small.bytes, SFPreviewBytes);
        _state.preview++;
        _published = _state;
        if (commitOutcome) {
            _publishedCamera = [_camera copy];
            _switchPending = (outcome == SFSwitchOutcomeSwitching);
            _publishedSwitch.outcome = outcome;
            _publishedSwitch.problem = problem;
            _publishedSwitch.seq++;
        }
    }
}

- (void)updatePreview:(CVPixelBufferRef)pixel at:(double)timestamp {
    [self updatePreview:pixel
                     at:timestamp
          commitOutcome:NO
                outcome:SFSwitchOutcomeIdle
                problem:SFOK];
}

- (BOOL)isValidVideoPixel:(CVPixelBufferRef)pixel {
    if (!pixel)
        return NO;
    if (CVPixelBufferGetWidth(pixel) != _profile.width ||
        CVPixelBufferGetHeight(pixel) != _profile.height)
        return NO;
    OSType fmt = CVPixelBufferGetPixelFormatType(pixel);
    if (!SFIsSupportedCVPixelFormat(fmt))
        return NO;
    if (_camera &&
        (_profile.pixelFormat == SFPixelP010 || _profile.colourSpace != SFColourRec709)) {
        return fmt == kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange ||
               fmt == kCVPixelFormatType_420YpCbCr10BiPlanarFullRange;
    }
    return YES;
}

- (BOOL)resolveVideoPts:(CMTime)rawPts
             newSession:(BOOL)isNewSession
                 outPts:(CMTime *)outPts
              outOffset:(CMTime *)outOffset {
    if (!CMTIME_IS_NUMERIC(rawPts))
        return NO;

    CMTime offset = isNewSession ? kCMTimeZero : _videoPtsOffset;
    BOOL hasOffset = !isNewSession && _hasVideoPtsOffset;
    CMTime pts = hasOffset
                     ? CMTimeAdd(CMTimeConvertScale(rawPts, 48000, kCMTimeRoundingMethod_Default),
                                 offset)
                     : rawPts;
    if (!hasOffset && _movie && _camera && CMTIME_IS_NUMERIC(_audioCorrection)) {
        // A manual rebase already maps the raw session into programme time.
        // Without one, follow a shared clock change, but never let an isolated
        // audio timestamp jump displace an otherwise synchronised camera.
        CMTime corrected = CMTimeAdd(rawPts, _audioCorrection);
        if (_hasAudioClock &&
            fabs(CMTimeGetSeconds(CMTimeSubtract(corrected, _audioClockPts))) > 0.25 &&
            fabs(CMTimeGetSeconds(CMTimeSubtract(rawPts, _audioClockPts))) <= 0.25)
            corrected = rawPts;
        // A nanosecond capture clock cannot express every 48 kHz boundary.
        // Compare on the programme grid so simultaneous first frames agree.
        pts = CMTimeConvertScale(corrected, 48000, kCMTimeRoundingMethod_Default);
    }
    if (!CMTIME_IS_NUMERIC(pts)) {
        offset = kCMTimeZero;
        pts = rawPts;
    }

    if (_movie && _state.audio && !CMTIME_IS_VALID(_movie.origin))
        return NO;

    BOOL canRebaseToAudio = (_camera != nil && _audioCapture != nil && _state.audio &&
                             _hasAudioClock && CMTIME_IS_NUMERIC(_audioClockPts));

    if (canRebaseToAudio) {
        double delta = CMTimeGetSeconds(CMTimeSubtract(pts, _audioClockPts));
        BOOL outOfAudioWindow = !isfinite(delta) || delta < -1.0 ||
                                delta > (isNewSession ? 0.5 : 0.75);
        BOOL beforeOrigin = (_movie != nil && CMTIME_IS_VALID(_movie.origin) &&
                             CMTimeCompare(pts, _movie.origin) < 0);
        BOOL nonMonotonic = (CMTIME_IS_VALID(_lastVideoPts) &&
                             CMTimeCompare(pts, _lastVideoPts) <= 0);

        // Do not push an already-ahead live stream even further ahead of audio.
        if (!isNewSession && isfinite(delta) && delta > 0.75 && CMTIME_IS_VALID(_lastVideoPts) &&
            CMTimeGetSeconds(CMTimeSubtract(_lastVideoPts, _audioClockPts)) > 0.5)
            return NO;

        if (_movie && !isNewSession && CMTIME_IS_NUMERIC(_lastRawVideoPts)) {
            // Always refuse duplicates. A backwards jump can only be a new
            // clock epoch if the audio correction independently restores
            // monotonic video in sync with the current programme.
            int order = CMTimeCompare(rawPts, _lastRawVideoPts);
            if (order == 0 || (order < 0 && (hasOffset || nonMonotonic || fabs(delta) > 0.25)))
                return NO;
        }
        // Keep normal callback latency out of the permanent offset. Beyond
        // that grace, even the same camera cannot overtake a moving hold.
        BOOL joining = isNewSession || (_movie && _state.cameraAbsent);
        BOOL needsRebase = outOfAudioWindow ||
                           (joining && (beforeOrigin || nonMonotonic) && fabs(delta) > 0.25);
        if (!needsRebase && _movie && nonMonotonic && fabs(delta) <= 0.25) {
            // A hold or faster old camera must stop advancing briefly for
            // the delayed camera to catch up. A stuck camera cannot extend
            // this grace by repeatedly presenting the same stale frame.
            if (_switchStep == SFSwitchAwaitingStandbyFrame && isNewSession) {
                if (!_standbyCatchupUntil)
                    _standbyCatchupUntil = [self currentTime] + 0.30;
            } else if (_state.cameraAbsent && !_holdCatchupUntil) {
                _holdCatchupUntil = [self currentTime] + 0.30;
            }
        }

        if (needsRebase) {
            int64_t stepSamples =
                llround(48000.0 * (double)_profile.fpsDen / (double)_profile.fpsNum);
            CMTime step = CMTimeMake(MAX((int64_t)1, stepSamples), 48000);
            CMTime anchor = _audioClockPts;
            if (_movie && CMTIME_IS_VALID(_movie.origin) &&
                CMTimeCompare(anchor, _movie.origin) < 0)
                anchor = _movie.origin;
            if (CMTIME_IS_VALID(_lastVideoPts) && CMTimeCompare(anchor, _lastVideoPts) <= 0)
                anchor = CMTimeAdd(_lastVideoPts, step);
            anchor = CMTimeConvertScale(anchor, 48000, kCMTimeRoundingMethod_Default);
            if (_movie && CMTIME_IS_VALID(_movie.origin) &&
                CMTimeCompare(anchor, _movie.origin) < 0)
                anchor = CMTimeAdd(anchor, CMTimeMake(1, 48000));
            if (CMTIME_IS_VALID(_lastVideoPts) && CMTimeCompare(anchor, _lastVideoPts) <= 0)
                anchor = CMTimeAdd(anchor, step);
            CMTime raw48 = CMTimeConvertScale(rawPts, 48000, kCMTimeRoundingMethod_Default);
            if (!CMTIME_IS_NUMERIC(anchor) || !CMTIME_IS_NUMERIC(raw48))
                return NO;
            CMTime newOffset = CMTimeSubtract(anchor, raw48);
            if (!CMTIME_IS_NUMERIC(newOffset))
                return NO;
            offset = newOffset;
            pts = anchor;
        }
    }

    if (_movie && _state.audio) {
        if (!CMTIME_IS_VALID(_movie.origin) || CMTimeCompare(pts, _movie.origin) < 0)
            return NO;
        if (CMTIME_IS_VALID(_lastVideoPts) && CMTimeCompare(pts, _lastVideoPts) <= 0)
            return NO;
    } else if (isNewSession && CMTIME_IS_VALID(_lastVideoPts) &&
               CMTimeCompare(pts, _lastVideoPts) <= 0) {
        return NO;
    }

    if (outPts)
        *outPts = pts;
    if (outOffset)
        *outOffset = offset;
    return YES;
}

- (void)emitLiveVideo:(CVPixelBufferRef)pixel
                 time:(CMTime)pts
             duration:(CMTime)duration
                   at:(double)t
        commitOutcome:(BOOL)commitOutcome
              outcome:(SFSwitchOutcome)outcome
              problem:(SFProblem)problem {
    if (_movie) {
        BOOL skip = _state.audio &&
                    (!CMTIME_IS_VALID(_movie.origin) || CMTimeCompare(pts, _movie.origin) < 0 ||
                     (CMTIME_IS_VALID(_lastVideoPts) && CMTimeCompare(pts, _lastVideoPts) <= 0));
        if (!skip) {
            [_movie video:pixel time:pts duration:duration];
            if (_movie.problem) {
                [self stop:_movie.problem];
                return;
            }
            _lastVideoPts = pts;
        }
    } else {
        _lastVideoPts = pts;
    }
    [self updatePreview:pixel
                     at:t
          commitOutcome:commitOutcome
                outcome:outcome
                problem:problem];
}

- (void)standbyVideo:(CVPixelBufferRef)pixel time:(CMTime)pts duration:(CMTime)duration {
    if (_closing || _switchStep != SFSwitchAwaitingStandbyFrame || !_standbyVideoCapture ||
        !_standbyVideoOutput)
        return;
    if (!_standbyVideoCapture.running) {
        [self handleStandbySessionFailure:SFUnavailable allowLegacyFallback:NO];
        return;
    }
    if (![self isValidVideoPixel:pixel]) {
        [self handleStandbySessionFailure:SFFormat allowLegacyFallback:NO];
        return;
    }
    if (!CMTIME_IS_NUMERIC(pts)) {
        [self handleStandbySessionFailure:SFTiming allowLegacyFallback:NO];
        return;
    }
    CMTime resolvedPts = kCMTimeInvalid;
    CMTime resolvedOffset = kCMTimeZero;
    if (![self resolveVideoPts:pts
                    newSession:YES
                        outPts:&resolvedPts
                     outOffset:&resolvedOffset])
        return;
    double t = [self currentTime];

    // Cut cleanly onto the first suitable, verified frame from the warmed standby session,
    // and only then tear down the previous live session off the capture queue.
    AVCaptureSession *oldSession = [self detachVideoSession];
    _videoCapture = _standbyVideoCapture;
    _videoOutput = _standbyVideoOutput;
    _videoErrorObserver = _standbyVideoErrorObserver;
    _standbyVideoCapture = nil;
    _standbyVideoOutput = nil;
    _standbyVideoErrorObserver = nil;
    _videoPtsOffset = resolvedOffset;
    _lastRawVideoPts = pts;
    _holdCatchupUntil = _standbyCatchupUntil = 0;
    _hasVideoPtsOffset = (CMTimeCompare(resolvedOffset, kCMTimeZero) != 0);
    _videoNeedsRebase = NO;
    [self advanceVideoGeneration];
    [self advanceSwitchGeneration];
    if (_switchTarget)
        _camera = _switchTarget;
    _switchStep = SFSwitchIdle;
    _switchTarget = nil;
    _switchPrevious = nil;
    _wasCameraAbsentBeforeSwitch = NO;
    _switchUsedFallback = NO;
    _cameraDisconnected = NO;
    _state.cameraAbsent = 0;
    _nextHoldPts = kCMTimeInvalid;
    _lastPreview = 0;
    _lastVideo = _lastCameraVideo = t;
    [self stopSessionAsync:oldSession];
    [self emitLiveVideo:pixel
                   time:resolvedPts
               duration:duration
                     at:t
          commitOutcome:YES
                outcome:SFSwitchOutcomeSwitched
                problem:SFOK];
}

- (void)video:(CVPixelBufferRef)pixel time:(CMTime)pts duration:(CMTime)duration {
    if (_closing)
        return;
    BOOL awaitingSwitch = (_switchStep == SFSwitchAwaitingTargetFrame ||
                           _switchStep == SFSwitchAwaitingRollbackFrame);
    if (awaitingSwitch && (!_videoCapture || !_videoCapture.running)) {
        if (_switchStep == SFSwitchAwaitingTargetFrame)
            [self rollbackSwitchWithReason:SFUnavailable];
        else
            [self finishSwitchRollbackFailed];
        return;
    }
    if (![self isValidVideoPixel:pixel]) {
        if (_switchStep == SFSwitchAwaitingTargetFrame) {
            [self rollbackSwitchWithReason:SFFormat];
            return;
        }
        if (_switchStep == SFSwitchAwaitingRollbackFrame) {
            [self finishSwitchRollbackFailed];
            return;
        }
        if (_state.audio && _state.preview) {
            if (pixel && _camera) {
                _cameraDisconnected = YES;
                [self teardownVideoSession];
                [self checkContinuity];
            }
            return;
        }
        [self stop:SFFormat];
        return;
    }
    if (!CMTIME_IS_NUMERIC(pts)) {
        if (_switchStep == SFSwitchAwaitingTargetFrame) {
            [self rollbackSwitchWithReason:SFTiming];
            return;
        }
        if (_switchStep == SFSwitchAwaitingRollbackFrame) {
            [self finishSwitchRollbackFailed];
            return;
        }
        if (!_state.audio)
            [self stop:SFTiming];
        return;
    }
    if (_switchStep == SFSwitchAwaitingStandbyFrame && [self currentTime] < _standbyCatchupUntil) {
        _state.dropped++;
        return;
    }
    BOOL isNewSession = awaitingSwitch || _videoNeedsRebase;
    CMTime resolvedPts = kCMTimeInvalid;
    CMTime resolvedOffset = _videoPtsOffset;
    BOOL resolved = [self resolveVideoPts:pts
                               newSession:isNewSession
                                   outPts:&resolvedPts
                                outOffset:&resolvedOffset];
    if (awaitingSwitch) {
        if (!resolved)
            return;
        double t = [self currentTime];
        _lastVideo = _lastCameraVideo = t;
        _videoPtsOffset = resolvedOffset;
        _lastRawVideoPts = pts;
        _holdCatchupUntil = 0;
        _hasVideoPtsOffset = (CMTimeCompare(resolvedOffset, kCMTimeZero) != 0);
        _videoNeedsRebase = NO;
        BOOL rolledBack = (_switchStep == SFSwitchAwaitingRollbackFrame);
        if (!rolledBack && _switchTarget)
            _camera = _switchTarget;
        _switchStep = SFSwitchIdle;
        _switchTarget = nil;
        _switchPrevious = nil;
        _wasCameraAbsentBeforeSwitch = NO;
        _switchUsedFallback = NO;
        _cameraDisconnected = NO;
        _state.cameraAbsent = 0;
        _nextHoldPts = kCMTimeInvalid;
        _lastPreview = 0;
        [self emitLiveVideo:pixel
                       time:resolvedPts
                   duration:duration
                         at:t
              commitOutcome:YES
                    outcome:rolledBack ? SFSwitchOutcomeRolledBack : SFSwitchOutcomeSwitched
                    problem:rolledBack ? _switchProblem : SFOK];
        return;
    }
    double t = [self currentTime];
    if (!resolved && _movie && CMTIME_IS_NUMERIC(_movie.origin)) {
        // A smooth preview must not disarm the watchdog when the recording
        // cannot use the camera. Keep the hold until a frame is accepted.
        _state.dropped++;
        [self checkContinuity];
        return;
    }
    _lastVideo = _lastCameraVideo = t;
    if (_state.cameraAbsent) {
        _state.cameraAbsent = 0;
        _wasCameraAbsentBeforeSwitch = NO;
        _nextHoldPts = kCMTimeInvalid;
        _lastPreview = 0;
    }
    if (!resolved) {
        [self updatePreview:pixel
                         at:t
              commitOutcome:NO
                    outcome:SFSwitchOutcomeIdle
                    problem:SFOK];
        return;
    }
    _lastRawVideoPts = pts;
    _holdCatchupUntil = 0;
    _videoPtsOffset = resolvedOffset;
    _hasVideoPtsOffset = (CMTimeCompare(resolvedOffset, kCMTimeZero) != 0);
    if (_videoNeedsRebase && (!_camera || !_audioCapture || !_state.audio || _hasAudioClock))
        _videoNeedsRebase = NO;
    [self emitLiveVideo:pixel
                   time:resolvedPts
               duration:duration
                     at:t
          commitOutcome:NO
                outcome:SFSwitchOutcomeIdle
                problem:SFOK];
}
@end

#include "camera-tests.inc"

// The Rust owner holds one retained object. Queued work retains its receiver
// until stop and asynchronous file finalisation are complete.
void *sf_open_profile(const char *camera, const char *mic, bool tone, void *bus,
                      SFVideoProfile profile) {
    @autoreleasepool {
        if (!SFProfileValid(profile)) {
            studio_mix_end(bus);
            return NULL;
        }
        NSString *v = camera ? [NSString stringWithUTF8String:camera] : nil;
        NSString *a = mic ? [NSString stringWithUTF8String:mic] : nil;
        SFCamera *owner = [[SFCamera alloc] initVideo:v audio:a tone:tone bus:bus profile:profile];
        if (!owner)
            studio_mix_end(bus);
        return (__bridge_retained void *)owner;
    }
}
void *sf_open(const char *camera, const char *mic, bool tone, void *bus) {
    return sf_open_profile(camera, mic, tone, bus, SFDefaultProfile());
}
void sf_record_with_config(void *session, const char *dir, const char *mirror_dir, void *owner,
                            void *master, bool adaptive, SFRecordConfig config) {
    @autoreleasepool {
        SFCamera *camera = (__bridge SFCamera *)session;
        NSURL *url = [NSURL fileURLWithPath:[NSString stringWithUTF8String:dir]];
        NSURL *mirrorUrl = mirror_dir
                               ? [NSURL fileURLWithPath:[NSString stringWithUTF8String:mirror_dir]]
                               : nil;
        SFVideoProfile streamProfile = SFProfileValid(config.streamProfile)
                                           ? config.streamProfile
                                           : [camera activeProfile];
        SFRelay *relay = owner ? [[SFRelay alloc] initWithOwner:owner profile:streamProfile] : nil;
        if (relay) {
            relay.adaptive = adaptive;
            relay.audioBitrate =
                config.streamAudioBitrateBps ? config.streamAudioBitrateBps : SFMusicRate;
            relay.preferHevc = (config.streamCodec == SFStreamHEVC);
            if (adaptive) {
                uint32_t presetMax = (config.streamPreset == SFStreamPub4G) ? 2000000u
                                     : (config.streamPreset == SFStreamStadiumMaster) ? 25000000u
                                                                                      : 10000000u;
                uint32_t profileMax = SFDefaultBitrateForProfile(streamProfile);
                relay.initialBitrate = MIN(presetMax, profileMax);
            }
        }
        [camera record:url mirrorDir:mirrorUrl config:config relay:relay master:master];
    }
}
void sf_record(void *session, const char *path, void *owner, void *master, bool adaptive) {
    @autoreleasepool {
        SFCamera *camera = (__bridge SFCamera *)session;
        SFRecordConfig config = SFDefaultRecordConfig([camera activeProfile]);
        sf_record_with_config(session, path, NULL, owner, master, adaptive, config);
    }
}
// Prepare the surface on the caller's thread. The capture queue only
// swaps a strong reference, and never waits for text shaping or a copy.
bool sf_cut_card_sized(void *session, const uint8_t *bgra, size_t width, size_t height,
                       size_t len) {
    @autoreleasepool {
        SFCamera *camera = (__bridge SFCamera *)session;
        if (!bgra)
            return len == 0 && [camera cutCard:nil];
        if (width < 640 || width > 7680 || height < 360 || height > 4320 || (width & 1) ||
            (height & 1) || len != width * height * 4)
            return false;
        CVPixelBufferRef image = NULL;
        NSDictionary *attrs = @{(NSString *)kCVPixelBufferIOSurfacePropertiesKey : @{}};
        if (CVPixelBufferCreate(NULL, width, height, kCVPixelFormatType_32BGRA,
                                (__bridge CFDictionaryRef)attrs, &image) != kCVReturnSuccess)
            return false;
        if (CVPixelBufferLockBaseAddress(image, 0) != kCVReturnSuccess) {
            CVPixelBufferRelease(image);
            return false;
        }
        uint8_t *base = CVPixelBufferGetBaseAddress(image);
        size_t stride = CVPixelBufferGetBytesPerRow(image);
        BOOL valid = base && stride >= width * 4;
        if (valid)
            for (size_t y = 0; y < height; ++y)
                memcpy(base + stride * y, bgra + width * 4 * y, width * 4);
        CVPixelBufferUnlockBaseAddress(image, 0);
        if (!valid) {
            CVPixelBufferRelease(image);
            return false;
        }
        SFApplyColourAttachments(image, SFColourRec709);
        SFVideoProfile target = [camera activeProfile];
        OSType targetFmt = SFCVPixelFormat(target.pixelFormat);
        CVPixelBufferRef ready = image;
        if (width != target.width || height != target.height ||
            targetFmt != kCVPixelFormatType_32BGRA || target.colourSpace != SFColourRec709) {
            ready = SFConvertPixelBuffer(NULL, image, target.width, target.height, targetFmt,
                                         target.colourSpace);
            CVPixelBufferRelease(image);
            if (!ready)
                return false;
        }
        id card = CFBridgingRelease(ready);
        return [camera cutCard:card];
    }
}
bool sf_cut_card(void *session, const uint8_t *bgra, size_t len) {
    return sf_cut_card_sized(session, bgra, SFDefaultWidth, SFDefaultHeight, len);
}
void sf_reset_soundcheck(void *session) { [(__bridge SFCamera *)session resetSoundcheck]; }
void sf_simulate_low_space(void *session) {
    SFCamera *camera = (__bridge SFCamera *)session;
    dispatch_async(camera->_queue, ^{
        camera->_movie.simulateLowSpace = YES;
    });
}
int64_t sf_switch_camera(void *session, const char *camera) {
    @autoreleasepool {
        if (!session || !camera)
            return 2;
        NSString *target = [NSString stringWithUTF8String:camera];
        if (!target.length)
            return 2;
        return [(__bridge SFCamera *)session switchToCamera:target];
    }
}
SFSwitchSnapshot sf_switch_snapshot(void *session, uint64_t known_seq, char **active_camera) {
    @autoreleasepool {
        if (active_camera)
            *active_camera = NULL;
        if (!session)
            return (SFSwitchSnapshot){0, 0, 0};
        return [(__bridge SFCamera *)session switchSnapshotAfter:known_seq
                                                    activeCamera:active_camera];
    }
}
SFSwitchSnapshot sf_switch_status(void *session) {
    if (!session)
        return (SFSwitchSnapshot){0, 0, 0};
    return [(__bridge SFCamera *)session switchStatus];
}
char *sf_active_camera(void *session) {
    @autoreleasepool {
        if (!session)
            return NULL;
        return [(__bridge SFCamera *)session activeCameraCopy];
    }
}
void *sf_lower_third(void *session, const char *title, const char *detail, bool fade) {
    @autoreleasepool {
        NSString *name = title ? [NSString stringWithUTF8String:title] : nil;
        NSString *line = detail ? [NSString stringWithUTF8String:detail] : nil;
        SFTitleTally *tally = title ? [SFTitleTally new] : nil;
        if (title && (!name.length || !tally || (detail && !line)))
            return NULL;
        [(__bridge SFCamera *)session programmeTitle:name detail:line fade:fade tally:tally];
        return (__bridge_retained void *)tally;
    }
}
void sf_stop(void *session) { [(__bridge SFCamera *)session close]; }
SFStatus sf_read(void *session, uint8_t *bytes, int64_t after) {
    return [(__bridge SFCamera *)session read:bytes after:after];
}
void sf_release(void *session) { [(__bridge_transfer SFCamera *)session close]; }

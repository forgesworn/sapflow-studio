#import "Studio.h"
#import <Accelerate/Accelerate.h>
#import <math.h>

static double now(void) { return NSProcessInfo.processInfo.systemUptime; }

static BOOL envEnabled(const char *name) {
    const char *value = getenv(name);
    return value && value[0] && strcmp(value, "0") != 0;
}

static CMClockRef sessionClock(AVCaptureSession *session) {
    if (!session)
        return NULL;
    if (@available(macOS 12.3, *))
        return session.synchronizationClock;
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    return session.masterClock;
#pragma clang diagnostic pop
}

static const double SFCameraStallTimeout = 0.5;
static const double SFCameraReconnectInterval = 1.5;
static const double SFCameraSwitchFrameTimeout = 3.5;

typedef NS_ENUM(int64_t, SFSwitchStep) {
    SFSwitchIdle = 0,
    SFSwitchCheckingTarget,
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

@interface SFCamera : NSObject <AVCaptureVideoDataOutputSampleBufferDelegate,
                                AVCaptureAudioDataOutputSampleBufferDelegate>
- (instancetype)initVideo:(NSString *)video audio:(NSString *)audio tone:(BOOL)tone;
- (void)record:(NSURL *)url relay:(SFRelay *)relay master:(void *)master;
- (void)resetSoundcheck;
- (int64_t)switchToCamera:(NSString *)cameraID;
- (SFSwitchSnapshot)switchStatus;
- (void)programmeTitle:(NSString *)title detail:(NSString *)detail;
- (char *)activeCameraCopy;
- (void)close;
- (SFStatus)read:(uint8_t *)bytes after:(int64_t)previous;
@end

@implementation SFCamera {
    dispatch_queue_t _queue;
    dispatch_queue_t _cameraSetupQueue;
    dispatch_source_t _timer;
    AVCaptureSession *_videoCapture;
    AVCaptureSession *_audioCapture;
    AVCaptureVideoDataOutput *_videoOutput;
    AVCaptureAudioDataOutput *_audioOutput;
    NSString *_camera, *_mic;
    NSString *_switchTarget, *_switchPrevious;
    NSString *_publishedCamera;
    SFMovie *_movie;
    SFStatus _state, _published;
    SFSwitchSnapshot _publishedSwitch;
    SFSwitchStep _switchStep;
    SFProblem _switchProblem;
    NSMutableData *_small, *_rgba;
    NSMutableArray *_observers;
    id _videoErrorObserver;
    CVPixelBufferRef _holdPicture;
    unsigned _openingAudioBlocks;
    CMTime _audioClockPts, _audioClockEnd, _nextHoldPts, _lastVideoPts;
    uint64_t _videoGeneration;
    int64_t _testFrame;
    BOOL _closing, _exerciseEncoders, _testCameraLoss, _testOpeningLoss;
    BOOL _hasAudioClock, _cameraDisconnected, _reconnecting;
    BOOL _switchPending, _wasCameraAbsentBeforeSwitch;
    double _lastVideo, _lastCameraVideo, _lastAudio, _lastPreview, _lastClip;
    double _lastReconnectAttempt, _switchSessionStarted;
}

- (instancetype)initVideo:(NSString *)video audio:(NSString *)audio tone:(BOOL)tone {
    if (!(self = [super init]))
        return nil;
    _camera = [video copy];
    _publishedCamera = [_camera copy];
    _mic = [audio copy];
    _state.audio = _camera ? _mic != nil : tone;
    _published = _state;
    _small = [NSMutableData dataWithLength:SFPreviewBytes];
    _rgba = [NSMutableData dataWithLength:SFPreviewBytes];
    _observers = [NSMutableArray array];
    _audioClockPts = _audioClockEnd = _nextHoldPts = _lastVideoPts = kCMTimeInvalid;
    _queue = dispatch_queue_create("studio.camera", DISPATCH_QUEUE_SERIAL_WITH_AUTORELEASE_POOL);
    if (_camera && _mic)
        _cameraSetupQueue = dispatch_queue_create("studio.camera.reconnect",
                                                  DISPATCH_QUEUE_SERIAL_WITH_AUTORELEASE_POOL);
    dispatch_async(_queue, ^{
        if (self->_camera)
            [self authorise:AVMediaTypeVideo];
        else
            [self beginTimer];
    });
    return self;
}

- (void)dealloc {
    if (_videoErrorObserver)
        [NSNotificationCenter.defaultCenter removeObserver:_videoErrorObserver];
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

- (uint64_t)advanceVideoGeneration {
    @synchronized(self) {
        return ++_videoGeneration;
    }
}

- (BOOL)isActiveGeneration:(uint64_t)generation {
    @synchronized(self) {
        return !_closing && generation == _videoGeneration;
    }
}

- (void)publishSwitchOutcome:(SFSwitchOutcome)outcome problem:(SFProblem)problem {
    @synchronized(self) {
        _publishedCamera = [_camera copy];
        _switchPending = (outcome == SFSwitchOutcomeSwitching);
        _publishedSwitch.outcome = outcome;
        _publishedSwitch.problem = problem;
        _publishedSwitch.seq++;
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
        if (_closing || !_publishedCamera || !_mic || !_published.audio || _published.done ||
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

- (void)programmeTitle:(NSString *)title detail:(NSString *)detail {
    dispatch_async(_queue, ^{
        if (!self->_closing)
            [self->_movie setTitle:title detail:detail];
    });
}

- (void)stop:(SFProblem)problem {
    if (_closing)
        return;
    @synchronized(self) {
        _closing = YES;
        _videoGeneration++;
        _switchPending = NO;
        if (_publishedSwitch.outcome == SFSwitchOutcomeSwitching) {
            _publishedSwitch.outcome = SFSwitchOutcomeIdle;
            _publishedSwitch.problem = SFOK;
            _publishedSwitch.seq++;
        }
    }
    _switchStep = SFSwitchIdle;
    _switchTarget = nil;
    _switchPrevious = nil;
    _state.problem = problem;
    // No more input can arrive. Let the WAV drain independently of MP4 finalisation.
    [_movie finishMaster:problem == SFOK];
    [self publish];
    if (_timer) {
        dispatch_source_cancel(_timer);
        _timer = nil;
    }
    if (_videoErrorObserver) {
        [NSNotificationCenter.defaultCenter removeObserver:_videoErrorObserver];
        _videoErrorObserver = nil;
    }
    for (id token in _observers)
        [NSNotificationCenter.defaultCenter removeObserver:token];
    [_observers removeAllObjects];
    [_videoOutput setSampleBufferDelegate:nil queue:NULL];
    [_audioOutput setSampleBufferDelegate:nil queue:NULL];
    [_videoCapture stopRunning];
    [_audioCapture stopRunning];
    _videoCapture = nil;
    _audioCapture = nil;
    _videoOutput = nil;
    _audioOutput = nil;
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
        self->_exerciseEncoders = !self->_camera && envEnabled("STUDIO_TEST_ENCODER");
        self->_testOpeningLoss = !self->_camera && envEnabled("STUDIO_TEST_OPENING_LOSS");
        self->_testCameraLoss = !self->_camera && envEnabled("STUDIO_TEST_CAMERA_LOSS");
        self->_openingAudioBlocks = 0;
        self->_state.holdingFrames = 0;
        self->_state.cameraLosses = self->_state.cameraAbsent == 1 ? 1 : 0;
        self->_lastVideoPts = kCMTimeInvalid;
        self->_nextHoldPts = kCMTimeInvalid;
        if (self->_exerciseEncoders || self->_testCameraLoss ||
            (!self->_camera && envEnabled("STUDIO_TEST_LOSS"))) {
            self->_testFrame = 0; // Align generated faults to the take.
            self->_state.cameraAbsent = 0;
            self->_state.cameraLosses = 0;
            self->_hasAudioClock = NO;
            self->_audioClockPts = self->_audioClockEnd = kCMTimeInvalid;
            self->_lastAudio = self->_lastVideo = self->_lastCameraVideo = now();
        }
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

- (BOOL)addDevice:(NSString *)identifier audio:(BOOL)audio to:(AVCaptureSession *)session {
    AVCaptureDevice *device = selected(identifier, audio);
    if (!device)
        return NO;
    AVCaptureDeviceInput *input = [AVCaptureDeviceInput deviceInputWithDevice:device error:NULL];
    if (!input || ![session canAddInput:input])
        return NO;
    [session addInput:input];
    return YES;
}

- (SFProblem)createVideoSession:(AVCaptureSession **)outSession
                         output:(AVCaptureVideoDataOutput **)outOutput
                      forCamera:(NSString *)cameraID {
    AVCaptureSession *session = [[AVCaptureSession alloc] init];
    if (![self addDevice:cameraID audio:NO to:session])
        return SFUnavailable;
    if (![session canSetSessionPreset:AVCaptureSessionPreset1280x720])
        return SFFormat;
    session.sessionPreset = AVCaptureSessionPreset1280x720;
    AVCaptureVideoDataOutput *output = [[AVCaptureVideoDataOutput alloc] init];
    output.alwaysDiscardsLateVideoFrames = YES;
    output.videoSettings =
        @{(NSString *)kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_32BGRA)};
    if (![session canAddOutput:output])
        return SFFormat;
    [session addOutput:output];
    [output setSampleBufferDelegate:self queue:_queue];
    [session startRunning];
    if (!session.running) {
        [output setSampleBufferDelegate:nil queue:NULL];
        return SFUnavailable;
    }
    *outSession = session;
    *outOutput = output;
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
                        [weakSelf videoSessionFailed:session];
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

- (AVCaptureSession *)detachVideoSession {
    [self observeVideoSession:nil];
    [_videoOutput setSampleBufferDelegate:nil queue:NULL];
    AVCaptureSession *oldSession = _videoCapture;
    _videoCapture = nil;
    _videoOutput = nil;
    return oldSession;
}

- (void)teardownVideoSession {
    [self advanceVideoGeneration];
    AVCaptureSession *oldSession = [self detachVideoSession];
    if (oldSession && _cameraSetupQueue) {
        __block AVCaptureSession *sessionToStop = oldSession;
        oldSession = nil;
        dispatch_async(_cameraSetupQueue, ^{
            @autoreleasepool {
                [sessionToStop stopRunning];
                sessionToStop = nil;
            }
        });
    } else {
        [oldSession stopRunning];
    }
}

- (void)finishSwitchRollbackFailed {
    if (_closing)
        return;
    [self teardownVideoSession];
    _switchStep = SFSwitchIdle;
    _switchTarget = nil;
    _switchPrevious = nil;
    _cameraDisconnected = YES;
    _state.cameraAbsent = 1;
    if (!_wasCameraAbsentBeforeSwitch)
        _state.cameraLosses++;
    _wasCameraAbsentBeforeSwitch = NO;
    _lastReconnectAttempt = now();
    [self publishSwitchOutcome:SFSwitchOutcomeRollbackFailed problem:_switchProblem];
    [self publish];
    [self emitHoldingPicture];
}

- (void)rollbackSwitchWithReason:(SFProblem)reason {
    if (_closing || _switchStep != SFSwitchAwaitingTargetFrame)
        return;
    _switchStep = SFSwitchOpeningRollback;
    _switchProblem = reason;
    uint64_t generation = [self advanceVideoGeneration];
    __block AVCaptureSession *failedSession = [self detachVideoSession];
    NSString *previousID = _switchPrevious ?: _camera;
    [self emitHoldingPicture];

    __weak SFCamera *weakSelf = self;
    dispatch_queue_t queue = _queue;
    dispatch_queue_t setupQueue = _cameraSetupQueue;
    dispatch_async(setupQueue, ^{
        SFCamera *strongSelf = weakSelf;
        @autoreleasepool {
            [failedSession stopRunning];
            failedSession = nil;
        }
        if (!strongSelf || ![strongSelf isActiveGeneration:generation])
            return;

        AVCaptureSession *backSession = nil;
        AVCaptureVideoDataOutput *backOutput = nil;
        SFProblem backProblem = SFUnavailable;
        @autoreleasepool {
            backProblem = [strongSelf createVideoSession:&backSession
                                                  output:&backOutput
                                               forCamera:previousID];
        }
        if (![strongSelf isActiveGeneration:generation]) {
            @autoreleasepool {
                [backOutput setSampleBufferDelegate:nil queue:NULL];
                [backSession stopRunning];
                backSession = nil;
                backOutput = nil;
            }
            return;
        }
        dispatch_async(queue, ^{
            if (strongSelf->_closing || ![strongSelf isActiveGeneration:generation] ||
                strongSelf->_switchStep != SFSwitchOpeningRollback) {
                [backOutput setSampleBufferDelegate:nil queue:NULL];
                if (backSession) {
                    __block AVCaptureSession *stale = backSession;
                    dispatch_async(setupQueue, ^{
                        @autoreleasepool {
                            [stale stopRunning];
                            stale = nil;
                        }
                    });
                }
                return;
            }
            if (backProblem == SFOK) {
                strongSelf->_videoCapture = backSession;
                strongSelf->_videoOutput = backOutput;
                strongSelf->_switchStep = SFSwitchAwaitingRollbackFrame;
                strongSelf->_switchSessionStarted = now();
                [strongSelf observeVideoSession:backSession];
            } else {
                [strongSelf finishSwitchRollbackFailed];
            }
        });
    });
}

- (void)startSwitchOpenTarget {
    if (_closing || _switchStep != SFSwitchCheckingTarget || !_switchTarget || !_switchPrevious)
        return;
    _wasCameraAbsentBeforeSwitch = (_state.cameraAbsent == 1);
    _switchStep = SFSwitchOpeningTarget;
    _state.cameraAbsent = 2; // Neutral holding picture active while deliberately switching.
    if (!_movie)
        _lastVideoPts = kCMTimeInvalid;
    _nextHoldPts = kCMTimeInvalid;
    _lastPreview = 0;
    [self publish];
    [self emitHoldingPicture];

    uint64_t generation = [self advanceVideoGeneration];
    __block AVCaptureSession *oldSession = [self detachVideoSession];
    NSString *targetID = _switchTarget;
    NSString *previousID = _switchPrevious;
    __weak SFCamera *weakSelf = self;
    dispatch_queue_t queue = _queue;
    dispatch_queue_t setupQueue = _cameraSetupQueue;
    dispatch_async(setupQueue, ^{
        SFCamera *strongSelf = weakSelf;
        @autoreleasepool {
            [oldSession stopRunning];
            oldSession = nil;
        }
        if (!strongSelf || ![strongSelf isActiveGeneration:generation])
            return;

        AVCaptureSession *targetSession = nil;
        AVCaptureVideoDataOutput *targetOutput = nil;
        SFProblem targetProblem = SFUnavailable;
        @autoreleasepool {
            targetProblem = [strongSelf createVideoSession:&targetSession
                                                    output:&targetOutput
                                                 forCamera:targetID];
        }
        if (![strongSelf isActiveGeneration:generation]) {
            @autoreleasepool {
                [targetOutput setSampleBufferDelegate:nil queue:NULL];
                [targetSession stopRunning];
                targetSession = nil;
                targetOutput = nil;
            }
            return;
        }
        if (targetProblem == SFOK) {
            dispatch_async(queue, ^{
                if (strongSelf->_closing || ![strongSelf isActiveGeneration:generation] ||
                    strongSelf->_switchStep != SFSwitchOpeningTarget) {
                    [targetOutput setSampleBufferDelegate:nil queue:NULL];
                    __block AVCaptureSession *stale = targetSession;
                    dispatch_async(setupQueue, ^{
                        @autoreleasepool {
                            [stale stopRunning];
                            stale = nil;
                        }
                    });
                    return;
                }
                strongSelf->_videoCapture = targetSession;
                strongSelf->_videoOutput = targetOutput;
                strongSelf->_switchStep = SFSwitchAwaitingTargetFrame;
                strongSelf->_switchSessionStarted = now();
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
        if (![strongSelf isActiveGeneration:generation])
            return;

        AVCaptureSession *backSession = nil;
        AVCaptureVideoDataOutput *backOutput = nil;
        SFProblem backProblem = SFUnavailable;
        @autoreleasepool {
            backProblem = [strongSelf createVideoSession:&backSession
                                                  output:&backOutput
                                               forCamera:previousID];
        }
        if (![strongSelf isActiveGeneration:generation]) {
            @autoreleasepool {
                [backOutput setSampleBufferDelegate:nil queue:NULL];
                [backSession stopRunning];
                backSession = nil;
                backOutput = nil;
            }
            return;
        }
        dispatch_async(queue, ^{
            if (strongSelf->_closing || ![strongSelf isActiveGeneration:generation] ||
                strongSelf->_switchStep != SFSwitchOpeningTarget) {
                [backOutput setSampleBufferDelegate:nil queue:NULL];
                if (backSession) {
                    __block AVCaptureSession *stale = backSession;
                    dispatch_async(setupQueue, ^{
                        @autoreleasepool {
                            [stale stopRunning];
                            stale = nil;
                        }
                    });
                }
                return;
            }
            strongSelf->_switchProblem = targetProblem;
            if (backProblem == SFOK) {
                strongSelf->_videoCapture = backSession;
                strongSelf->_videoOutput = backOutput;
                strongSelf->_switchStep = SFSwitchAwaitingRollbackFrame;
                strongSelf->_switchSessionStarted = now();
                [strongSelf observeVideoSession:backSession];
            } else {
                [strongSelf finishSwitchRollbackFailed];
            }
        });
    });
}

- (void)beginSwitchToCamera:(NSString *)targetID {
    if (_closing || _state.done || _state.problem || !_camera || !_mic || !_audioCapture ||
        !_cameraSetupQueue || !_state.audio || _state.preview == 0 || _switchStep != SFSwitchIdle ||
        [targetID isEqualToString:_camera]) {
        if (!_closing && _switchStep == SFSwitchIdle)
            [self publishSwitchOutcome:SFSwitchOutcomeIdle problem:SFOK];
        return;
    }
    _switchStep = SFSwitchCheckingTarget;
    _switchTarget = [targetID copy];
    _switchPrevious = [_camera copy];
    _switchProblem = SFOK;
    __weak SFCamera *weakSelf = self;
    dispatch_queue_t queue = _queue;
    dispatch_async(_cameraSetupQueue, ^{
        BOOL available = NO;
        @autoreleasepool {
            available = selected(targetID, NO) != nil;
        }
        dispatch_async(queue, ^{
            SFCamera *strongSelf = weakSelf;
            if (!strongSelf || strongSelf->_closing ||
                strongSelf->_switchStep != SFSwitchCheckingTarget ||
                ![strongSelf->_switchTarget isEqualToString:targetID])
                return;
            if (!available) {
                strongSelf->_switchStep = SFSwitchIdle;
                strongSelf->_switchTarget = nil;
                strongSelf->_switchPrevious = nil;
                [strongSelf publishSwitchOutcome:SFSwitchOutcomeStayed problem:SFUnavailable];
                return;
            }
            [strongSelf startSwitchOpenTarget];
        });
    });
}

- (void)cameraDeviceDisconnected:(NSString *)deviceID {
    if (_closing || !_state.audio || !deviceID.length)
        return;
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

- (void)videoSessionFailed:(AVCaptureSession *)session {
    if (_closing || session != _videoCapture)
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
    _lastReconnectAttempt = now();
    NSString *cameraID = _camera;
    uint64_t generation = [self advanceVideoGeneration];
    __weak SFCamera *weakSelf = self;
    dispatch_queue_t queue = _queue;
    dispatch_queue_t setupQueue = _cameraSetupQueue;
    dispatch_async(setupQueue, ^{
        SFCamera *strongSelf = weakSelf;
        if (!strongSelf || ![strongSelf isActiveGeneration:generation]) {
            dispatch_async(queue, ^{
                if (strongSelf)
                    strongSelf->_reconnecting = NO;
            });
            return;
        }
        AVCaptureSession *session = nil;
        AVCaptureVideoDataOutput *output = nil;
        SFProblem problem = SFUnavailable;
        @autoreleasepool {
            problem = [strongSelf createVideoSession:&session output:&output forCamera:cameraID];
        }
        if (![strongSelf isActiveGeneration:generation]) {
            @autoreleasepool {
                [output setSampleBufferDelegate:nil queue:NULL];
                [session stopRunning];
                session = nil;
                output = nil;
            }
            dispatch_async(queue, ^{
                strongSelf->_reconnecting = NO;
            });
            return;
        }
        dispatch_async(queue, ^{
            strongSelf->_reconnecting = NO;
            if (problem != SFOK || strongSelf->_closing ||
                ![strongSelf isActiveGeneration:generation] || strongSelf->_videoCapture ||
                strongSelf->_switchStep != SFSwitchIdle) {
                [output setSampleBufferDelegate:nil queue:NULL];
                if (session) {
                    __block AVCaptureSession *stale = session;
                    dispatch_async(setupQueue, ^{
                        @autoreleasepool {
                            [stale stopRunning];
                            stale = nil;
                        }
                    });
                }
                return;
            }
            strongSelf->_videoCapture = session;
            strongSelf->_videoOutput = output;
            strongSelf->_cameraDisconnected = NO;
            [strongSelf observeVideoSession:session];
        });
    });
}

- (void)connect {
    if (!selected(_camera, NO)) {
        [self stop:SFUnavailable];
        return;
    }
    if (_mic) {
        // Keep the selected mixer in its own session so camera faults never disturb audio.
        _audioCapture = [[AVCaptureSession alloc] init];
        if (![self addDevice:_mic audio:YES to:_audioCapture]) {
            [self stop:SFUnavailable];
            return;
        }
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
        if (![_audioCapture canAddOutput:_audioOutput]) {
            [self stop:SFFormat];
            return;
        }
        [_audioCapture addOutput:_audioOutput];
        [_audioOutput setSampleBufferDelegate:self queue:_queue];
        [_audioCapture startRunning];
        if (!_audioCapture.running) {
            [self stop:SFUnavailable];
            return;
        }
    }
    AVCaptureSession *videoSession = nil;
    AVCaptureVideoDataOutput *videoOutput = nil;
    SFProblem problem = [self createVideoSession:&videoSession output:&videoOutput forCamera:_camera];
    if (problem != SFOK) {
        [self stop:problem];
        return;
    }
    _videoCapture = videoSession;
    _videoOutput = videoOutput;
    [self observeVideoSession:_videoCapture];
    if (_mic)
        [self observeCameraNotifications];
    [self beginTimer];
}

- (void)beginTimer {
    _lastAudio = _lastVideo = _lastCameraVideo = now();
    _timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, _queue);
    dispatch_source_set_timer(_timer, dispatch_time(DISPATCH_TIME_NOW, 0), NSEC_PER_SEC / 30,
                              NSEC_PER_MSEC);
    __weak SFCamera *owner = self;
    dispatch_source_set_event_handler(_timer, ^{
        [owner tick];
    });
    dispatch_resume(_timer);
}

- (void)emitHoldingPicture {
    if (_closing || !_state.audio || !_hasAudioClock)
        return;
    if (_movie && !CMTIME_IS_VALID(_movie.origin))
        return;
    if (!_holdPicture)
        _holdPicture = SFHoldingPicture();
    if (!_holdPicture)
        return;
    CMTime step = CMTimeMake(1600, 48000);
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
        _lastVideo = now();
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
    double t = now();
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
    if (_camera && _videoCapture && !_videoCapture.running) {
        _cameraDisconnected = YES;
        [self teardownVideoSession];
    }
    BOOL videoDown = (_camera && (_cameraDisconnected || !_videoCapture.running)) ||
                     (t - _lastCameraVideo > SFCameraStallTimeout);
    if (videoDown) {
        if (_state.cameraAbsent != 1) {
            _state.cameraAbsent = 1;
            _state.cameraLosses++;
            _nextHoldPts = kCMTimeInvalid;
            _lastPreview = 0;
            [self publish];
        }
        if (_camera && !_videoCapture && !_reconnecting && _switchStep == SFSwitchIdle &&
            t - _lastReconnectAttempt >= SFCameraReconnectInterval)
            [self reconnectCamera];
        [self emitHoldingPicture];
    }
}

- (void)tick {
    if (_closing)
        return;
    if (_movie.problem) {
        [self stop:_movie.problem];
        return;
    }
    if (!_camera) {
        if (_exerciseEncoders) {
            // Two distinct 200 ms windows, on the generated source only.
            _movie.simulateBusy = _testFrame >= 72 && _testFrame < 78;
            _movie.relay.simulateBusy = _testFrame >= 102 && _testFrame < 108;
        }
        int64_t second = _testFrame / 30;
        BOOL cameraBlackout = _testCameraLoss && _movie &&
                              (_testOpeningLoss ? second < 3 : second >= 2 && second <= 8);
        CMSampleBufferRef audio = _state.audio ? SFPulse(_testFrame) : NULL;
        CVPixelBufferRef pixel = cameraBlackout ? NULL : SFPattern(_testFrame);
        if ((!pixel && !cameraBlackout) || (!audio && _state.audio)) {
            if (pixel)
                CVPixelBufferRelease(pixel);
            if (audio)
                CFRelease(audio);
            [self stop:SFNoMedia];
            return;
        }
        if (audio) {
            [self audio:audio];
            CFRelease(audio);
        }
        if (pixel && !_closing)
            [self video:pixel time:CMTimeMake(_testFrame, 30) duration:CMTimeMake(1, 30)];
        if (pixel)
            CVPixelBufferRelease(pixel);
        _testFrame++;
    }
    [self checkContinuity];
}

- (void)captureOutput:(AVCaptureOutput *)output
    didOutputSampleBuffer:(CMSampleBufferRef)sample
           fromConnection:(AVCaptureConnection *)connection {
    (void)connection;
    if (_closing)
        return;
    if (output == _videoOutput) {
        CMTime pts = CMSampleBufferGetPresentationTimeStamp(sample);
        CMTime duration = CMSampleBufferGetDuration(sample);
        if (!CMTIME_IS_NUMERIC(duration) || duration.value <= 0)
            duration = CMTimeMake(1, 30);
        if (_audioCapture) {
            CMClockRef videoClock = sessionClock(_videoCapture);
            CMClockRef audioClock = sessionClock(_audioCapture);
            if (videoClock && audioClock && videoClock != audioClock && CMTIME_IS_NUMERIC(pts))
                pts = CMSyncConvertTime(pts, videoClock, audioClock);
        }
        [self video:CMSampleBufferGetImageBuffer(sample) time:pts duration:duration];
    } else if (output == _audioOutput) {
        [self audio:sample];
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
    CMTime audioPts = CMSampleBufferGetPresentationTimeStamp(sample);
    if (CMTIME_IS_NUMERIC(audioPts)) {
        _audioClockPts = audioPts;
        _audioClockEnd = CMTimeAdd(audioPts, CMTimeMake((int64_t)(length / 8), 48000));
        _hasAudioClock = YES;
    }
    [_movie audio:sample];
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

- (void)updatePreview:(CVPixelBufferRef)pixel at:(double)timestamp {
    // Preview is a bounded, replaceable sample. Never queue images for the UI.
    if (timestamp - _lastPreview < 1. / 16.) {
        [self publish];
        return;
    }
    _lastPreview = timestamp;
    if (CVPixelBufferLockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly)) {
        if (!_state.audio)
            [self stop:SFFormat];
        return;
    }
    vImage_Buffer source = {CVPixelBufferGetBaseAddress(pixel), SFHeight, SFWidth,
                            CVPixelBufferGetBytesPerRow(pixel)};
    vImage_Buffer small = {_small.mutableBytes, 360, 640, 640 * 4};
    vImage_Error result = vImageScale_ARGB8888(&source, &small, NULL, kvImageNoFlags);
    CVPixelBufferUnlockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly);
    if (result) {
        if (!_state.audio)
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
    if (result && !_state.audio)
        [self stop:SFFormat];
}

- (void)video:(CVPixelBufferRef)pixel time:(CMTime)pts duration:(CMTime)duration {
    if (!pixel || CVPixelBufferGetWidth(pixel) != SFWidth || CVPixelBufferGetHeight(pixel) != SFHeight ||
        CVPixelBufferGetPixelFormatType(pixel) != kCVPixelFormatType_32BGRA) {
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
    if (_camera && _audioCapture && _hasAudioClock) {
        double delta = CMTimeGetSeconds(CMTimeSubtract(pts, _audioClockPts));
        if (!isfinite(delta) || delta < -1.0 || delta > 0.5)
            pts = _audioClockPts;
    }
    double t = now();
    _lastVideo = _lastCameraVideo = t;
    if (_switchStep == SFSwitchAwaitingTargetFrame ||
        _switchStep == SFSwitchAwaitingRollbackFrame) {
        BOOL rolledBack = (_switchStep == SFSwitchAwaitingRollbackFrame);
        if (!rolledBack && _switchTarget)
            _camera = _switchTarget;
        _switchStep = SFSwitchIdle;
        _switchTarget = nil;
        _switchPrevious = nil;
        _wasCameraAbsentBeforeSwitch = NO;
        _cameraDisconnected = NO;
        _state.cameraAbsent = 0;
        _nextHoldPts = kCMTimeInvalid;
        _lastPreview = 0;
        [self publishSwitchOutcome:rolledBack ? SFSwitchOutcomeRolledBack : SFSwitchOutcomeSwitched
                           problem:rolledBack ? _switchProblem : SFOK];
        [self publish];
    } else if (_state.cameraAbsent) {
        _state.cameraAbsent = 0;
        _nextHoldPts = kCMTimeInvalid;
        _lastPreview = 0;
    }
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
    [self updatePreview:pixel at:t];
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
void sf_lower_third(void *session, const char *title, const char *detail) {
    @autoreleasepool {
        NSString *name = title ? [NSString stringWithUTF8String:title] : nil;
        NSString *line = detail ? [NSString stringWithUTF8String:detail] : nil;
        [(__bridge SFCamera *)session programmeTitle:name detail:line];
    }
}
void sf_stop(void *session) { [(__bridge SFCamera *)session close]; }
SFStatus sf_read(void *session, uint8_t *bytes, int64_t after) {
    return [(__bridge SFCamera *)session read:bytes after:after];
}
void sf_release(void *session) { [(__bridge_transfer SFCamera *)session close]; }

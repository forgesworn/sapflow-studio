// Included by camera.m to exercise the native adapter without camera permissions.
// Lightweight, thread-safe no-device test doubles used only by native selftests.
@interface SFTestCaptureSession : NSObject
@property(nonatomic, getter=isRunning) BOOL running;
@property(nonatomic, readonly) NSInteger stopCount;
@property(nonatomic, readonly) BOOL stoppedOnOwnerQueue;
@property(nonatomic, readonly) BOOL stoppedOnSetupQueue;
@property(nonatomic, copy) NSString *cameraID;
- (instancetype)initWithCameraID:(NSString *)cameraID;
- (void)stopRunning;
@end

@implementation SFTestCaptureSession {
    atomic_bool _runningFlag;
    atomic_int _stopCounter;
    atomic_bool _stoppedOnOwnerFlag;
    atomic_bool _stoppedOnSetupFlag;
}
- (instancetype)initWithCameraID:(NSString *)cameraID {
    if (!(self = [super init]))
        return nil;
    _cameraID = [cameraID copy];
    atomic_init(&_runningFlag, true);
    atomic_init(&_stopCounter, 0);
    atomic_init(&_stoppedOnOwnerFlag, false);
    atomic_init(&_stoppedOnSetupFlag, false);
    return self;
}
- (BOOL)isRunning { return atomic_load(&_runningFlag) ? YES : NO; }
- (void)setRunning:(BOOL)running { atomic_store(&_runningFlag, running ? true : false); }
- (NSInteger)stopCount { return (NSInteger)atomic_load(&_stopCounter); }
- (BOOL)stoppedOnOwnerQueue { return atomic_load(&_stoppedOnOwnerFlag) ? YES : NO; }
- (BOOL)stoppedOnSetupQueue { return atomic_load(&_stoppedOnSetupFlag) ? YES : NO; }
- (void)stopRunning {
    if (dispatch_get_specific(&kSFOwnerQueueKey) != NULL)
        atomic_store(&_stoppedOnOwnerFlag, true);
    if (dispatch_get_specific(&kSFSetupQueueKey) != NULL)
        atomic_store(&_stoppedOnSetupFlag, true);
    atomic_store(&_runningFlag, false);
    atomic_fetch_add(&_stopCounter, 1);
}
@end

@interface SFTestVideoOutput : NSObject
@property(nonatomic, readonly) NSInteger detachCount;
- (void)setSampleBufferDelegate:(id)delegate queue:(dispatch_queue_t)queue;
@end

@implementation SFTestVideoOutput {
    __weak id _delegate;
    dispatch_queue_t _delegateQueue;
    NSInteger _detachCounter;
}
- (NSInteger)detachCount {
    @synchronized(self) {
        return _detachCounter;
    }
}
- (void)setSampleBufferDelegate:(id)delegate queue:(dispatch_queue_t)queue {
    @synchronized(self) {
        if (!delegate && _delegate)
            _detachCounter++;
        _delegate = delegate;
        _delegateQueue = queue;
    }
}
@end

// Mirrors SFMovie's audio-master origin and strict monotonic video timestamp gates
// without invoking VideoToolbox or disk writers.
@interface SFTestMovie : NSObject
@property(nonatomic, strong) SFRelay *relay;
@property(nonatomic) void *master;
@property(nonatomic, readonly) SFProblem problem;
@property(nonatomic, readonly) int64_t movieIssue;
@property(nonatomic, readonly) uint64_t skipped;
@property(nonatomic, readonly) int64_t frames, milliseconds, audioBuffers, masterFrame, videoPending;
@property(nonatomic) CMTime origin;
@property(nonatomic, readonly) BOOL hardware;
@property(nonatomic, readonly) NSInteger rejectedVideoFrames;
@property(nonatomic, readonly) CMTime lastVideoPts;
@property(nonatomic, readonly) BOOL finishMasterCalled;
@property(nonatomic, readonly) BOOL finishCleanCalled;
@property(nonatomic, readonly) BOOL finishCleanFlag;
@property(nonatomic, readonly) uint8_t lastPixelB, lastPixelG, lastPixelR;
- (instancetype)initWithQueue:(dispatch_queue_t)queue;
- (void)finishMaster:(BOOL)clean;
- (void)setSceneCard:(id)card;
- (void)setTitle:(NSString *)title detail:(NSString *)detail fade:(BOOL)fade
           tally:(SFTitleTally *)tally;
- (void)video:(CVPixelBufferRef)pixel time:(CMTime)pts duration:(CMTime)duration;
- (void)audio:(CMSampleBufferRef)sample;
- (void)finishClean:(BOOL)clean completion:(void (^)(void))done;
@end

@implementation SFTestMovie {
    dispatch_queue_t _queue;
    SFProblem _problemVal;
    CMTime _originVal, _lastVideoVal, _lastAudioVal;
    int64_t _framesVal, _audioBuffersVal;
    NSInteger _rejectedVal;
    BOOL _finishMasterCalledFlag, _finishCleanCalledFlag, _finishCleanFlagVal;
    uint8_t _lastB, _lastG, _lastR;
}
- (instancetype)initWithQueue:(dispatch_queue_t)queue {
    if (!(self = [super init]))
        return nil;
    _queue = queue;
    _originVal = _lastVideoVal = _lastAudioVal = kCMTimeInvalid;
    return self;
}
- (SFProblem)problem { @synchronized(self) { return _problemVal; } }
- (int64_t)movieIssue { return 0; }
- (uint64_t)skipped { return 0; }
- (int64_t)frames { @synchronized(self) { return _framesVal; } }
- (int64_t)milliseconds { return 0; }
- (int64_t)audioBuffers { @synchronized(self) { return _audioBuffersVal; } }
- (int64_t)masterFrame { return 0; }
- (int64_t)videoPending { return 0; }
- (BOOL)hardware { return NO; }
- (CMTime)origin { @synchronized(self) { return _originVal; } }
- (void)setOrigin:(CMTime)origin { @synchronized(self) { _originVal = origin; } }
- (NSInteger)rejectedVideoFrames { @synchronized(self) { return _rejectedVal; } }
- (CMTime)lastVideoPts { @synchronized(self) { return _lastVideoVal; } }
- (BOOL)finishMasterCalled { @synchronized(self) { return _finishMasterCalledFlag; } }
- (BOOL)finishCleanCalled { @synchronized(self) { return _finishCleanCalledFlag; } }
- (BOOL)finishCleanFlag { @synchronized(self) { return _finishCleanFlagVal; } }
- (uint8_t)lastPixelB { @synchronized(self) { return _lastB; } }
- (uint8_t)lastPixelG { @synchronized(self) { return _lastG; } }
- (uint8_t)lastPixelR { @synchronized(self) { return _lastR; } }
- (void)finishMaster:(BOOL)clean {
    (void)clean;
    @synchronized(self) {
        _finishMasterCalledFlag = YES;
    }
}
- (void)setSceneCard:(id)card { (void)card; }
- (void)setTitle:(NSString *)title detail:(NSString *)detail fade:(BOOL)fade
           tally:(SFTitleTally *)tally {
    (void)title;
    (void)detail;
    (void)fade;
    [tally update:SFTitleEnded];
}
- (void)video:(CVPixelBufferRef)pixel time:(CMTime)pts duration:(CMTime)duration {
    (void)duration;
    uint8_t b = 0, g = 0, r = 0;
    BOOL hasPixel = NO;
    if (pixel &&
        CVPixelBufferLockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly) == kCVReturnSuccess) {
        size_t w = CVPixelBufferGetWidth(pixel);
        size_t h = CVPixelBufferGetHeight(pixel);
        size_t stride = CVPixelBufferGetBytesPerRow(pixel);
        const uint8_t *base = CVPixelBufferGetBaseAddress(pixel);
        if (base && w > 0 && h > 0 && stride >= w * 4) {
            const uint8_t *p = base + (h / 2) * stride + (w / 2) * 4;
            b = p[0];
            g = p[1];
            r = p[2];
            hasPixel = YES;
        }
        CVPixelBufferUnlockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly);
    }
    @synchronized(self) {
        if (_problemVal)
            return;
        if (!CMTIME_IS_NUMERIC(pts) || !CMTIME_IS_VALID(_originVal) ||
            CMTimeCompare(pts, _originVal) < 0 ||
            (CMTIME_IS_VALID(_lastVideoVal) && CMTimeCompare(pts, _lastVideoVal) <= 0)) {
            _rejectedVal++;
            return;
        }
        _lastVideoVal = pts;
        _framesVal++;
        if (hasPixel) {
            _lastB = b;
            _lastG = g;
            _lastR = r;
        }
    }
}
- (void)audio:(CMSampleBufferRef)sample {
    CMTime pts = CMSampleBufferGetPresentationTimeStamp(sample);
    @synchronized(self) {
        if (_problemVal)
            return;
        if (!CMTIME_IS_NUMERIC(pts)) {
            _problemVal = SFTiming;
            return;
        }
        if (!CMTIME_IS_VALID(_originVal))
            _originVal = pts;
        if (CMTimeCompare(pts, _originVal) < 0)
            return;
        if (CMTIME_IS_VALID(_lastAudioVal) && CMTimeCompare(pts, _lastAudioVal) <= 0) {
            _problemVal = SFTiming;
            return;
        }
        _lastAudioVal = pts;
        _audioBuffersVal++;
    }
}
- (void)finishClean:(BOOL)clean completion:(void (^)(void))done {
    @synchronized(self) {
        _finishCleanCalledFlag = YES;
        _finishCleanFlagVal = clean;
    }
    if (done) {
        if (_queue)
            dispatch_async(_queue, done);
        else
            done();
    }
}
@end

// Native selftests live in plain static C functions (not SFCamera ObjC methods)
// so release binaries can dead-strip them when sf_*_selftest symbols are unused.
SFSwitchSnapshot sf_switch_snapshot(void *session, uint64_t known_seq, char **active_camera);
bool sf_cut_card_sized(void *session, const uint8_t *bgra, size_t width, size_t height, size_t len);

static CMSampleBufferRef makeTestVideoSample(size_t width, size_t height, uint8_t b, uint8_t g,
                                             uint8_t r, CMTime pts) CF_RETURNS_RETAINED {
    CVPixelBufferRef pixel = NULL;
    if (CVPixelBufferCreate(NULL, width, height, kCVPixelFormatType_32BGRA, NULL, &pixel) !=
        kCVReturnSuccess)
        return NULL;
    if (CVPixelBufferLockBaseAddress(pixel, 0) != kCVReturnSuccess) {
        CVPixelBufferRelease(pixel);
        return NULL;
    }
    uint8_t *base = CVPixelBufferGetBaseAddress(pixel);
    size_t stride = CVPixelBufferGetBytesPerRow(pixel);
    if (!base || stride < width * 4) {
        CVPixelBufferUnlockBaseAddress(pixel, 0);
        CVPixelBufferRelease(pixel);
        return NULL;
    }
    for (size_t y = 0; y < height; y++) {
        uint8_t *row = base + y * stride;
        for (size_t x = 0; x < width; x++) {
            row[x * 4 + 0] = b;
            row[x * 4 + 1] = g;
            row[x * 4 + 2] = r;
            row[x * 4 + 3] = 255;
        }
    }
    CVPixelBufferUnlockBaseAddress(pixel, 0);
    CMVideoFormatDescriptionRef format = NULL;
    CMSampleBufferRef sample = NULL;
    if (CMVideoFormatDescriptionCreateForImageBuffer(NULL, pixel, &format) == noErr) {
        CMSampleTimingInfo timing = {
            .duration = CMTimeMake(1, 30),
            .presentationTimeStamp = pts,
            .decodeTimeStamp = kCMTimeInvalid,
        };
        if (CMSampleBufferCreateReadyWithImageBuffer(NULL, pixel, format, &timing, &sample) !=
                noErr &&
            sample) {
            CFRelease(sample);
            sample = NULL;
        }
        CFRelease(format);
    }
    CVPixelBufferRelease(pixel);
    return sample;
}

static CMSampleBufferRef makeTestAudioSample(CMTime pts) CF_RETURNS_RETAINED {
    enum { frames = 1600 };
    float silence[frames * 2] = {0};
    AudioStreamBasicDescription stream = {.mSampleRate = 48000,
                                          .mFormatID = kAudioFormatLinearPCM,
                                          .mFormatFlags =
                                              kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
                                          .mBytesPerPacket = 8,
                                          .mFramesPerPacket = 1,
                                          .mBytesPerFrame = 8,
                                          .mChannelsPerFrame = 2,
                                          .mBitsPerChannel = 32};
    CMAudioFormatDescriptionRef format = NULL;
    CMBlockBufferRef block = NULL;
    CMSampleBufferRef sample = NULL;
    if (CMAudioFormatDescriptionCreate(NULL, &stream, 0, NULL, 0, NULL, NULL, &format))
        return NULL;
    if (!CMBlockBufferCreateWithMemoryBlock(NULL, NULL, sizeof(silence), NULL, NULL, 0,
                                            sizeof(silence), 0, &block)) {
        if (!CMBlockBufferReplaceDataBytes(silence, block, 0, sizeof(silence)))
            CMAudioSampleBufferCreateReadyWithPacketDescriptions(NULL, block, format, frames, pts,
                                                                 NULL, &sample);
        CFRelease(block);
    }
    CFRelease(format);
    return sample;
}

static BOOL isRedPixel(const uint8_t rgba[4]) {
    return rgba[0] >= 240 && rgba[1] <= 15 && rgba[2] <= 15;
}

static BOOL isBluePixel(const uint8_t rgba[4]) {
    return rgba[0] <= 15 && rgba[1] <= 15 && rgba[2] >= 240;
}

static BOOL sfTestDrain(SFCamera *fixture) {
    for (int pass = 0; pass < 3; pass++) {
        dispatch_sync(fixture->_queue, ^{});
        if (dispatch_group_wait(fixture->_cameraWork,
                                dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)))
            return NO;
    }
    return YES;
}

static BOOL sfTestActiveCameraEquals(SFCamera *fixture, const char *expected) {
    char *actual = [fixture activeCameraCopy];
    BOOL ok = actual && expected && strcmp(actual, expected) == 0;
    free(actual);
    return ok;
}

static BOOL sfTestReadPreviewPixel(SFCamera *fixture, uint8_t *outRGBA, SFStatus *outStatus) {
    NSMutableData *buf = [NSMutableData dataWithLength:SFPreviewBytes];
    SFStatus status = [fixture read:buf.mutableBytes after:0];
    if (outStatus)
        *outStatus = status;
    if (status.preview <= 0)
        return NO;
    const uint8_t *bytes = buf.bytes;
    memcpy(outRGBA, bytes + (180 * 640 + 320) * 4, 4);
    return YES;
}

// An empty dispatch group does not mean its notification has run.
// Observe the same final state a client reads, after the capture queue
// publishes it, even when setup and teardown finish on different turns.
@interface SFTestSwitchCamera : SFCamera
@property(nonatomic, strong) dispatch_semaphore_t publishedDone;
@end

@implementation SFTestSwitchCamera
- (void)publish {
    [super publish];
    if (_state.done)
        dispatch_semaphore_signal(_publishedDone);
}
@end

static BOOL sfTestClosed(SFTestSwitchCamera *fixture) {
    return sfTestDrain(fixture) &&
           !dispatch_semaphore_wait(fixture.publishedDone,
                                    dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
}

static SFTestSwitchCamera *sfTestSwitchFixture(NSString *cameraID, SFTestCaptureSession **outSession,
                                     SFTestVideoOutput **outOutput,
                                     SFTestCaptureSession **outAudio) {
    SFTestSwitchCamera *fixture = [SFTestSwitchCamera new];
    fixture.publishedDone = dispatch_semaphore_create(0);
    fixture->_queue = dispatch_queue_create("studio.test.switch.owner",
                                            DISPATCH_QUEUE_SERIAL_WITH_AUTORELEASE_POOL);
    fixture->_cameraSetupQueue = dispatch_queue_create("studio.test.switch.setup",
                                                       DISPATCH_QUEUE_SERIAL_WITH_AUTORELEASE_POOL);
    dispatch_queue_set_specific(fixture->_queue, &kSFOwnerQueueKey, (void *)1, NULL);
    dispatch_queue_set_specific(fixture->_cameraSetupQueue, &kSFSetupQueueKey, (void *)1, NULL);
    fixture->_cameraWork = dispatch_group_create();
    fixture->_small = [NSMutableData dataWithLength:SFPreviewBytes];
    fixture->_rgba = [NSMutableData dataWithLength:SFPreviewBytes];
    fixture->_observers = [NSMutableArray array];
    fixture->_camera = [cameraID copy];
    fixture->_publishedCamera = [cameraID copy];
    fixture->_profile = SFDefaultBGRAProfile();
    fixture->_mic = @"mic-1";
    fixture->_inputChannels = 2;
    fixture->_useFakeTime = YES;
    fixture->_fakeTime = 100.0;
    fixture->_lastAudio = fixture->_lastVideo = fixture->_lastCameraVideo = 100.0;
    fixture->_hasAudioClock = YES;
    fixture->_audioClockPts = CMTimeMake(100 * 48000, 48000);
    fixture->_audioClockEnd = CMTimeMake(100 * 48000 + 1600, 48000);
    fixture->_nextHoldPts = kCMTimeInvalid;
    fixture->_lastVideoPts = kCMTimeInvalid;
    fixture->_videoPtsOffset = kCMTimeZero;
    fixture->_state.audio = 1;
    fixture->_state.preview = 1;
    fixture->_published = fixture->_state;

    SFTestCaptureSession *videoSession = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
    SFTestVideoOutput *videoOutput = [SFTestVideoOutput new];
    [videoOutput setSampleBufferDelegate:fixture queue:fixture->_queue];
    SFTestCaptureSession *audioSession = [[SFTestCaptureSession alloc] initWithCameraID:@"mic-1"];

    fixture->_videoCapture = (AVCaptureSession *)(id)videoSession;
    fixture->_videoOutput = (AVCaptureVideoDataOutput *)(id)videoOutput;
    fixture->_audioCapture = (AVCaptureSession *)(id)audioSession;
    dispatch_sync(fixture->_queue, ^{
        [fixture observeVideoSession:fixture->_videoCapture];
    });

    if (outSession)
        *outSession = videoSession;
    if (outOutput)
        *outOutput = videoOutput;
    if (outAudio)
        *outAudio = audioSession;
    return fixture;
}

static BOOL sfTestDeliverFrameAtPts(SFCamera *fixture, SFTestVideoOutput *output, size_t width,
                                    size_t height, uint8_t b, uint8_t g, uint8_t r,
                                    BOOL useAudioClock, CMTime explicitPts, double advanceSeconds) {
    __block CMTime pts = explicitPts;
    dispatch_sync(fixture->_queue, ^{
        fixture->_fakeTime += advanceSeconds;
        fixture->_lastAudio = fixture->_fakeTime;
        int64_t audioSamples = (int64_t)llround(fixture->_fakeTime * 48000.0);
        fixture->_audioClockPts = CMTimeMake(audioSamples, 48000);
        fixture->_audioClockEnd = CMTimeMake(audioSamples + 1600, 48000);
        if (useAudioClock)
            pts = fixture->_audioClockPts;
    });
    CMSampleBufferRef sample = makeTestVideoSample(width, height, b, g, r, pts);
    if (!sample)
        return NO;
    dispatch_sync(fixture->_queue, ^{
        [fixture receiveOutput:(AVCaptureOutput *)(id)output sample:sample];
    });
    CFRelease(sample);
    return YES;
}

static BOOL sfTestDeliverFrame(SFCamera *fixture, SFTestVideoOutput *output, size_t width,
                               size_t height, uint8_t b, uint8_t g, uint8_t r, BOOL invalidPts,
                               double advanceSeconds) {
    return sfTestDeliverFrameAtPts(fixture, output, width, height, b, g, r, !invalidPts,
                                   kCMTimeInvalid, advanceSeconds);
}

static BOOL sfTestAdvanceAudioAndMovie(SFCamera *fixture, SFTestMovie *movie,
                                       double advanceSeconds) {
    __block CMTime audioPts = kCMTimeInvalid;
    dispatch_sync(fixture->_queue, ^{
        fixture->_fakeTime += advanceSeconds;
        fixture->_lastAudio = fixture->_fakeTime;
        int64_t audioSamples = (int64_t)llround(fixture->_fakeTime * 48000.0);
        fixture->_audioClockPts = CMTimeMake(audioSamples, 48000);
        fixture->_audioClockEnd = CMTimeMake(audioSamples + 1600, 48000);
        fixture->_hasAudioClock = YES;
        audioPts = fixture->_audioClockPts;
    });
    if (!movie)
        return YES;
    CMSampleBufferRef sample = makeTestAudioSample(audioPts);
    if (!sample)
        return NO;
    dispatch_sync(fixture->_queue, ^{
        [movie audio:sample];
    });
    CFRelease(sample);
    return YES;
}

// Exercise the real stop and completion paths with pending work on both
// queues. No permissions or capture devices are involved.
static BOOL sfTestSetupCancellation(void) {
    SFCamera *fixture = [SFCamera new];
    dispatch_queue_t owner = dispatch_queue_create("studio.test.owner", DISPATCH_QUEUE_SERIAL);
    dispatch_queue_t setup = dispatch_queue_create("studio.test.setup", DISPATCH_QUEUE_SERIAL);
    dispatch_queue_set_specific(owner, &kSFOwnerQueueKey, (void *)1, NULL);
    dispatch_queue_set_specific(setup, &kSFSetupQueueKey, (void *)1, NULL);
    dispatch_group_t work = dispatch_group_create();
    fixture->_queue = owner;
    fixture->_cameraSetupQueue = setup;
    fixture->_cameraWork = work;
    dispatch_suspend(owner);
    dispatch_suspend(setup);
    __block BOOL crossed = NO, handedBack = NO;
    dispatch_group_async(work, setup, ^{
        crossed = [fixture isActiveGeneration:0];
        dispatch_group_async(work, owner, ^{
            handedBack = YES;
        });
    });
    BOOL active = [fixture isActiveGeneration:0];
    // Record was queued, but Stop arrived before its first instruction.
    // No writer, encoder or late media may be started after cancellation.
    fixture->_state.preview = 1;
    [fixture record:nil relay:nil master:NULL];
    [fixture close];
    BOOL cancelled = ![fixture isActiveGeneration:0];
    dispatch_resume(owner);
    dispatch_sync(owner, ^{});
    SFStatus pending = [fixture read:NULL after:0];
    dispatch_semaphore_t drained = dispatch_semaphore_create(0);
    dispatch_group_notify(work, owner, ^{
        dispatch_semaphore_signal(drained);
    });
    dispatch_resume(setup);
    if (dispatch_semaphore_wait(drained, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)))
        return NO;
    SFStatus finished = [fixture read:NULL after:0];
    return active && cancelled && !pending.done && !crossed && handedBack && finished.done &&
           !fixture->_movie && !finished.problem;
}

static BOOL sfTestSwitchFirstFrameCut(void) {
    SFTestCaptureSession *sessionA = nil;
    SFTestVideoOutput *outputA = nil;
    SFTestCaptureSession *audioSession = nil;
    SFCamera *fixture = sfTestSwitchFixture(@"cam-a", &sessionA, &outputA, &audioSession);
    if (!sfTestDeliverFrame(fixture, outputA, SFWidth, SFHeight, 0, 0, 255, NO, 0.1))
        return NO;

    uint8_t px[4] = {0};
    SFStatus status = {0};
    if (!sfTestReadPreviewPixel(fixture, px, &status) || !isRedPixel(px))
        return NO;

    dispatch_semaphore_t warmEntered = dispatch_semaphore_create(0);
    dispatch_semaphore_t allowWarmFinish = dispatch_semaphore_create(0);
    __block SFTestCaptureSession *sessionB = nil;
    __block SFTestVideoOutput *outputB = nil;
    __block BOOL sawStandby = NO;
    fixture->_testDeviceAvailable = ^BOOL(NSString *cameraID) {
        return [cameraID isEqualToString:@"cam-a"] || [cameraID isEqualToString:@"cam-b"];
    };
    fixture->_testCreateSession = ^SFProblem(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                             id __autoreleasing *outSession,
                                             id __autoreleasing *outOutput,
                                             BOOL *outHardwareRefusal) {
        (void)isSwitch;
        (void)outHardwareRefusal;
        sawStandby = isStandby;
        dispatch_semaphore_signal(warmEntered);
        dispatch_semaphore_wait(allowWarmFinish,
                                dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
        SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
        SFTestVideoOutput *o = [SFTestVideoOutput new];
        sessionB = s;
        outputB = o;
        if (outSession)
            *outSession = s;
        if (outOutput)
            *outOutput = o;
        return SFOK;
    };

    BOOL ok = YES;
    if ([fixture switchToCamera:@"cam-b"] != 0)
        ok = NO;
    if (ok && dispatch_semaphore_wait(warmEntered,
                                      dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)))
        ok = NO;

    // While warming camera B on setup queue, camera A must stay running and live.
    if (ok) {
        BOOL delivered =
            sfTestDeliverFrame(fixture, outputA, SFWidth, SFHeight, 0, 0, 255, NO, 0.1);
        BOOL readOk = sfTestReadPreviewPixel(fixture, px, &status);
        SFSwitchSnapshot snap = [fixture switchStatus];
        ok = delivered && readOk && sawStandby && sessionA.running && sessionA.stopCount == 0 &&
             isRedPixel(px) && status.cameraAbsent == 0 && status.cameraLosses == 0 &&
             status.holdingFrames == 0 && snap.outcome == SFSwitchOutcomeSwitching &&
             sfTestActiveCameraEquals(fixture, "cam-a") && audioSession.running &&
             audioSession.stopCount == 0;
    }

    dispatch_semaphore_signal(allowWarmFinish);
    if (ok && !sfTestDrain(fixture))
        ok = NO;

    // Both sessions are now running; old camera A must still feed live output until B's first frame.
    if (ok) {
        BOOL delivered =
            sfTestDeliverFrame(fixture, outputA, SFWidth, SFHeight, 0, 0, 255, NO, 0.1);
        BOOL readOk = sfTestReadPreviewPixel(fixture, px, &status);
        SFSwitchSnapshot snap = [fixture switchStatus];
        ok = delivered && readOk && sessionA.running && sessionA.stopCount == 0 && sessionB &&
             sessionB.running && sessionB.stopCount == 0 && isRedPixel(px) &&
             status.cameraAbsent == 0 && snap.outcome == SFSwitchOutcomeSwitching &&
             sfTestActiveCameraEquals(fixture, "cam-a");
    }

    // First suitable frame from B cuts cleanly onto B and tears down A off the output queue.
    if (ok) {
        BOOL delivered =
            sfTestDeliverFrame(fixture, outputB, SFWidth, SFHeight, 255, 0, 0, NO, 0.1);
        ok = delivered && sfTestDrain(fixture);
    }
    if (ok) {
        BOOL readOk = sfTestReadPreviewPixel(fixture, px, &status);
        char *snapCam = NULL;
        SFSwitchSnapshot snap = sf_switch_snapshot((__bridge void *)fixture, 0, &snapCam);
        BOOL snapCamOk = snapCam && strcmp(snapCam, "cam-b") == 0;
        free(snapCam);
        snapCam = NULL;
        SFSwitchSnapshot snapAgain =
            sf_switch_snapshot((__bridge void *)fixture, snap.seq, &snapCam);
        ok = readOk && snapCamOk && snapAgain.seq == snap.seq && snapCam == NULL &&
             snap.outcome == SFSwitchOutcomeSwitched && snap.problem == SFOK &&
             sfTestActiveCameraEquals(fixture, "cam-b") && !sessionA.running &&
             sessionA.stopCount == 1 && !sessionA.stoppedOnOwnerQueue &&
             sessionA.stoppedOnSetupQueue && outputA.detachCount == 1 && sessionB.running &&
             sessionB.stopCount == 0 && isBluePixel(px) && status.cameraAbsent == 0 &&
             status.cameraLosses == 0 && status.holdingFrames == 0 && audioSession.running &&
             audioSession.stopCount == 0;
    }

    // Stale callbacks from old camera A after the cut must be ignored.
    if (ok) {
        BOOL delivered =
            sfTestDeliverFrame(fixture, outputA, SFWidth, SFHeight, 0, 0, 255, NO, 0.1);
        [NSNotificationCenter.defaultCenter
            postNotificationName:AVCaptureSessionRuntimeErrorNotification
                          object:sessionA];
        dispatch_sync(fixture->_queue, ^{
            [fixture cameraDeviceDisconnected:@"cam-a"];
        });
        ok = delivered && sfTestDrain(fixture);
    }
    if (ok) {
        BOOL readOk = sfTestReadPreviewPixel(fixture, px, &status);
        ok = readOk && isBluePixel(px) && sessionB.running && sessionB.stopCount == 0 &&
             status.cameraAbsent == 0 && status.cameraLosses == 0 &&
             sfTestActiveCameraEquals(fixture, "cam-b");
    }

    [fixture close];
    if (!sfTestDrain(fixture))
        return NO;
    SFStatus finished = [fixture read:NULL after:0];
    return ok && finished.done == 1 && finished.problem == SFOK && !sessionB.running &&
           !sessionB.stoppedOnOwnerQueue && sessionB.stoppedOnSetupQueue && !audioSession.running &&
           !audioSession.stoppedOnOwnerQueue && audioSession.stoppedOnSetupQueue;
}

static BOOL sfTestSwitchStaleAndUnsuitableFrames(void) {
    SFTestCaptureSession *sessionA = nil;
    SFTestVideoOutput *outputA = nil;
    SFTestCaptureSession *audioSession = nil;
    SFCamera *fixture = sfTestSwitchFixture(@"cam-a", &sessionA, &outputA, &audioSession);
    if (!sfTestDeliverFrame(fixture, outputA, SFWidth, SFHeight, 0, 0, 255, NO, 0.1))
        return NO;

    __block SFTestCaptureSession *lastStandbySession = nil;
    __block SFTestVideoOutput *lastStandbyOutput = nil;
    fixture->_testDeviceAvailable = ^BOOL(NSString *cameraID) {
        return [cameraID isEqualToString:@"cam-a"] || [cameraID isEqualToString:@"cam-b"];
    };
    fixture->_testCreateSession = ^SFProblem(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                             id __autoreleasing *outSession,
                                             id __autoreleasing *outOutput,
                                             BOOL *outHardwareRefusal) {
        (void)isSwitch;
        (void)isStandby;
        (void)outHardwareRefusal;
        SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
        SFTestVideoOutput *o = [SFTestVideoOutput new];
        lastStandbySession = s;
        lastStandbyOutput = o;
        if (outSession)
            *outSession = s;
        if (outOutput)
            *outOutput = o;
        return SFOK;
    };

    uint8_t px[4] = {0};
    SFStatus status = {0};
    BOOL ok = YES;

    // 1. Missing target stays on live camera A without interruption.
    if ([fixture switchToCamera:@"cam-missing"] != 0 || !sfTestDrain(fixture))
        ok = NO;
    if (ok) {
        SFSwitchSnapshot snap = [fixture switchStatus];
        ok = snap.outcome == SFSwitchOutcomeStayed && snap.problem == SFUnavailable &&
             sessionA.running && sessionA.stopCount == 0 &&
             sfTestActiveCameraEquals(fixture, "cam-a");
    }

    // 2. Unsuitable standby pixel dimensions reject cleanly, keep camera A live,
    //    and ignore subsequent stale standby callbacks.
    if (ok && ([fixture switchToCamera:@"cam-b"] != 0 || !sfTestDrain(fixture)))
        ok = NO;
    SFTestCaptureSession *badSession = lastStandbySession;
    SFTestVideoOutput *badOutput = lastStandbyOutput;
    if (ok) {
        BOOL delivered = sfTestDeliverFrame(fixture, badOutput, 640, 360, 255, 0, 0, NO, 0.1);
        ok = delivered && sfTestDrain(fixture);
    }
    if (ok) {
        BOOL readOk = sfTestReadPreviewPixel(fixture, px, &status);
        SFSwitchSnapshot snap = [fixture switchStatus];
        ok = readOk && sessionA.running && sessionA.stopCount == 0 && badSession &&
             !badSession.running && badSession.stopCount == 1 && !badSession.stoppedOnOwnerQueue &&
             badSession.stoppedOnSetupQueue && badOutput.detachCount == 1 &&
             snap.outcome == SFSwitchOutcomeStayed && snap.problem == SFFormat && isRedPixel(px) &&
             status.cameraAbsent == 0 && status.cameraLosses == 0;
    }
    if (ok) {
        BOOL delivered =
            sfTestDeliverFrame(fixture, badOutput, SFWidth, SFHeight, 255, 0, 0, NO, 0.1);
        [NSNotificationCenter.defaultCenter
            postNotificationName:AVCaptureSessionRuntimeErrorNotification
                          object:badSession];
        ok = delivered && sfTestDrain(fixture);
    }
    if (ok) {
        BOOL readOk = sfTestReadPreviewPixel(fixture, px, &status);
        SFSwitchSnapshot snap = [fixture switchStatus];
        ok = readOk && isRedPixel(px) && sessionA.running && sessionA.stopCount == 0 &&
             snap.outcome == SFSwitchOutcomeStayed && sfTestActiveCameraEquals(fixture, "cam-a");
    }

    // 3. Non-numeric PTS from standby rejects with SFTiming while camera A stays live.
    if (ok && ([fixture switchToCamera:@"cam-b"] != 0 || !sfTestDrain(fixture)))
        ok = NO;
    SFTestCaptureSession *timingSession = lastStandbySession;
    SFTestVideoOutput *timingOutput = lastStandbyOutput;
    if (ok) {
        BOOL delivered =
            sfTestDeliverFrame(fixture, timingOutput, SFWidth, SFHeight, 255, 0, 0, YES, 0.1);
        ok = delivered && sfTestDrain(fixture);
    }
    if (ok) {
        BOOL readOk = sfTestReadPreviewPixel(fixture, px, &status);
        SFSwitchSnapshot snap = [fixture switchStatus];
        ok = readOk && sessionA.running && sessionA.stopCount == 0 && timingSession &&
             !timingSession.running && timingSession.stopCount == 1 &&
             !timingSession.stoppedOnOwnerQueue && snap.outcome == SFSwitchOutcomeStayed &&
             snap.problem == SFTiming && isRedPixel(px) && status.cameraAbsent == 0;
    }

    // 4. Standby frame timeout while camera A continues sending frames stays on camera A.
    if (ok && ([fixture switchToCamera:@"cam-b"] != 0 || !sfTestDrain(fixture)))
        ok = NO;
    SFTestCaptureSession *timeoutSession = lastStandbySession;
    if (ok) {
        for (int i = 0; i < 9 && ok; i++)
            ok = sfTestDeliverFrame(fixture, outputA, SFWidth, SFHeight, 0, 0, 255, NO, 0.45);
        if (ok) {
            dispatch_sync(fixture->_queue, ^{
                [fixture checkContinuity];
            });
            ok = sfTestDrain(fixture);
        }
    }
    if (ok) {
        BOOL readOk = sfTestReadPreviewPixel(fixture, px, &status);
        SFSwitchSnapshot snap = [fixture switchStatus];
        ok = readOk && sessionA.running && sessionA.stopCount == 0 && timeoutSession &&
             !timeoutSession.running && timeoutSession.stopCount == 1 &&
             !timeoutSession.stoppedOnOwnerQueue && snap.outcome == SFSwitchOutcomeStayed &&
             snap.problem == SFUnavailable && isRedPixel(px) && status.cameraAbsent == 0 &&
             status.cameraLosses == 0 && audioSession.running;
    }

    [fixture close];
    if (!sfTestDrain(fixture))
        return NO;
    SFStatus finished = [fixture read:NULL after:0];
    return ok && finished.done == 1 && finished.problem == SFOK && !sessionA.running &&
           !sessionA.stoppedOnOwnerQueue && !audioSession.running &&
           !audioSession.stoppedOnOwnerQueue;
}

static BOOL sfTestSwitchLegacyFallbackAndRollback(void) {
    SFTestCaptureSession *sessionA = nil;
    SFTestVideoOutput *outputA = nil;
    SFTestCaptureSession *audioSession = nil;
    SFCamera *fixture = sfTestSwitchFixture(@"cam-a", &sessionA, &outputA, &audioSession);
    if (!sfTestDeliverFrame(fixture, outputA, SFWidth, SFHeight, 0, 0, 255, NO, 0.1))
        return NO;

    __block int phase = 0;
    __block NSInteger standbyFailCount = 0;
    __block NSInteger legacyOpenCount = 0;
    __block BOOL standbySawLiveA = NO;
    __block BOOL legacySawStoppedA = NO;
    __block SFTestCaptureSession *liveB = nil;
    __block SFTestVideoOutput *liveBOut = nil;
    __block SFTestCaptureSession *standbyC1 = nil;
    __block SFTestCaptureSession *legacyC2 = nil;
    __block SFTestCaptureSession *rollbackB = nil;
    __block SFTestVideoOutput *rollbackBOut = nil;
    __block SFTestCaptureSession *reconnectedB = nil;
    __block SFTestVideoOutput *reconnectedBOut = nil;

    fixture->_testDeviceAvailable = ^BOOL(NSString *cameraID) {
        return [cameraID isEqualToString:@"cam-a"] || [cameraID isEqualToString:@"cam-b"] ||
               [cameraID isEqualToString:@"cam-c"];
    };
    fixture->_testCreateSession = ^SFProblem(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                             id __autoreleasing *outSession,
                                             id __autoreleasing *outOutput,
                                             BOOL *outHardwareRefusal) {
        if (phase == 0 && [cameraID isEqualToString:@"cam-b"]) {
            if (isStandby) {
                standbySawLiveA = sessionA.running;
                standbyFailCount++;
                if (outHardwareRefusal)
                    *outHardwareRefusal = YES; // Explicit hardware refusal of dual sessions.
                return SFUnavailable;
            }
            legacySawStoppedA = !sessionA.running;
            legacyOpenCount++;
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            liveB = s;
            liveBOut = o;
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            return SFOK;
        }
        if (phase == 1) {
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            if ([cameraID isEqualToString:@"cam-c"] && isStandby) {
                standbyC1 = s;
            } else if ([cameraID isEqualToString:@"cam-c"] && !isStandby) {
                legacyC2 = s;
            } else if ([cameraID isEqualToString:@"cam-b"]) {
                rollbackB = s;
                rollbackBOut = o;
            }
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            return SFOK;
        }
        if (phase == 2) {
            if (!isSwitch && [cameraID isEqualToString:@"cam-b"]) {
                SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
                SFTestVideoOutput *o = [SFTestVideoOutput new];
                reconnectedB = s;
                reconnectedBOut = o;
                if (outSession)
                    *outSession = s;
                if (outOutput)
                    *outOutput = o;
                return SFOK;
            }
            if (isStandby && outHardwareRefusal)
                *outHardwareRefusal = YES; // Trigger single-session fallback to exercise rollback fail.
            return SFUnavailable;
        }
        return SFUnavailable;
    };

    uint8_t px[4] = {0};
    SFStatus status = {0};
    BOOL ok = YES;

    // 1. Hardware explicitly refuses dual sessions at open -> automatic fallback to legacy switch.
    if ([fixture switchToCamera:@"cam-b"] != 0 || !sfTestDrain(fixture))
        ok = NO;
    if (ok) {
        status = [fixture read:NULL after:0];
        SFSwitchSnapshot snap = [fixture switchStatus];
        ok = standbyFailCount == 1 && legacyOpenCount == 1 && standbySawLiveA &&
             legacySawStoppedA && !sessionA.running && sessionA.stopCount == 1 &&
             !sessionA.stoppedOnOwnerQueue && liveB && liveB.running && status.cameraAbsent == 2 &&
             snap.outcome == SFSwitchOutcomeSwitching;
    }
    if (ok) {
        BOOL delivered =
            sfTestDeliverFrame(fixture, liveBOut, SFWidth, SFHeight, 255, 0, 0, NO, 0.1);
        BOOL readOk = sfTestReadPreviewPixel(fixture, px, &status);
        SFSwitchSnapshot snap = [fixture switchStatus];
        ok = delivered && readOk && snap.outcome == SFSwitchOutcomeSwitched &&
             snap.problem == SFOK && sfTestActiveCameraEquals(fixture, "cam-b") &&
             status.cameraAbsent == 0 && status.cameraLosses == 0 && isBluePixel(px) &&
             audioSession.running && audioSession.stopCount == 0;
    }

    // 2. Explicit hardware-refusal standby runtime error -> legacy fallback -> timeout -> rollback.
    if (ok) {
        phase = 1;
        if ([fixture switchToCamera:@"cam-c"] != 0 || !sfTestDrain(fixture))
            ok = NO;
    }
    if (ok)
        ok = liveB.running && standbyC1 && standbyC1.running;
    if (ok) {
        NSError *refusalError = [NSError errorWithDomain:AVFoundationErrorDomain
                                                    code:AVErrorDeviceAlreadyUsedByAnotherSession
                                                userInfo:nil];
        [NSNotificationCenter.defaultCenter
            postNotificationName:AVCaptureSessionRuntimeErrorNotification
                          object:standbyC1
                        userInfo:@{AVCaptureSessionErrorKey : refusalError}];
        ok = sfTestDrain(fixture);
    }
    if (ok) {
        status = [fixture read:NULL after:0];
        ok = !standbyC1.running && standbyC1.stopCount == 1 && !standbyC1.stoppedOnOwnerQueue &&
             !liveB.running && liveB.stopCount == 1 && !liveB.stoppedOnOwnerQueue && legacyC2 &&
             legacyC2.running && status.cameraAbsent == 2;
    }
    if (ok) {
        dispatch_sync(fixture->_queue, ^{
            fixture->_fakeTime += 4.0;
            fixture->_lastAudio = fixture->_fakeTime;
            int64_t audioSamples = (int64_t)llround(fixture->_fakeTime * 48000.0);
            fixture->_audioClockPts = CMTimeMake(audioSamples, 48000);
            fixture->_audioClockEnd = CMTimeMake(audioSamples + 1600, 48000);
            [fixture checkContinuity];
        });
        ok = sfTestDrain(fixture);
    }
    if (ok) {
        status = [fixture read:NULL after:0];
        ok = !legacyC2.running && legacyC2.stopCount == 1 && !legacyC2.stoppedOnOwnerQueue &&
             rollbackB && rollbackB.running && status.cameraAbsent == 2 &&
             [fixture switchStatus].outcome == SFSwitchOutcomeSwitching;
    }
    if (ok) {
        BOOL delivered =
            sfTestDeliverFrame(fixture, rollbackBOut, SFWidth, SFHeight, 255, 0, 0, NO, 0.1);
        BOOL readOk = sfTestReadPreviewPixel(fixture, px, &status);
        SFSwitchSnapshot snap = [fixture switchStatus];
        ok = delivered && readOk && snap.outcome == SFSwitchOutcomeRolledBack &&
             snap.problem == SFUnavailable && sfTestActiveCameraEquals(fixture, "cam-b") &&
             status.cameraAbsent == 0 && status.cameraLosses == 0 && audioSession.running;
    }

    // 3. Target and rollback both fail -> RollbackFailed, audio preserved, hotplug recovers.
    if (ok) {
        phase = 2;
        if ([fixture switchToCamera:@"cam-c"] != 0 || !sfTestDrain(fixture))
            ok = NO;
    }
    if (ok) {
        status = [fixture read:NULL after:0];
        SFSwitchSnapshot snap = [fixture switchStatus];
        ok = !rollbackB.running && !rollbackB.stoppedOnOwnerQueue &&
             snap.outcome == SFSwitchOutcomeRollbackFailed && snap.problem == SFUnavailable &&
             sfTestActiveCameraEquals(fixture, "cam-b") && status.cameraAbsent == 1 &&
             status.cameraLosses == 1 && audioSession.running && audioSession.stopCount == 0;
    }
    if (ok) {
        dispatch_sync(fixture->_queue, ^{
            [fixture cameraDeviceConnected:@"cam-b"];
        });
        ok = sfTestDrain(fixture);
    }
    if (ok) {
        ok = reconnectedB && reconnectedB.running &&
             sfTestDeliverFrame(fixture, reconnectedBOut, SFWidth, SFHeight, 255, 0, 0, NO, 0.1);
    }
    if (ok) {
        status = [fixture read:NULL after:0];
        ok = status.cameraAbsent == 0 && audioSession.running;
    }

    [fixture close];
    if (!sfTestDrain(fixture))
        return NO;
    SFStatus finished = [fixture read:NULL after:0];
    return ok && finished.done == 1 && finished.problem == SFOK && !reconnectedB.running &&
           !reconnectedB.stoppedOnOwnerQueue && !audioSession.running &&
           !audioSession.stoppedOnOwnerQueue;
}

static BOOL sfTestSwitchCameraLossDuringWarmup(void) {
    SFTestCaptureSession *sessionA = nil;
    SFTestVideoOutput *outputA = nil;
    SFTestCaptureSession *audioSession = nil;
    SFCamera *fixture = sfTestSwitchFixture(@"cam-a", &sessionA, &outputA, &audioSession);
    if (!sfTestDeliverFrame(fixture, outputA, SFWidth, SFHeight, 0, 0, 255, NO, 0.1))
        return NO;

    dispatch_semaphore_t warmEntered = dispatch_semaphore_create(0);
    dispatch_semaphore_t allowWarmFinish = dispatch_semaphore_create(0);
    __block BOOL blockWarmup = YES;
    __block BOOL allowReopenB = YES;
    __block SFTestCaptureSession *sessionB = nil;
    __block SFTestVideoOutput *outputB = nil;
    __block SFTestCaptureSession *lastC = nil;

    fixture->_testDeviceAvailable = ^BOOL(NSString *cameraID) {
        return [cameraID isEqualToString:@"cam-a"] || [cameraID isEqualToString:@"cam-b"] ||
               [cameraID isEqualToString:@"cam-c"];
    };
    fixture->_testCreateSession = ^SFProblem(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                             id __autoreleasing *outSession,
                                             id __autoreleasing *outOutput,
                                             BOOL *outHardwareRefusal) {
        (void)isSwitch;
        (void)outHardwareRefusal;
        if (blockWarmup && isStandby && [cameraID isEqualToString:@"cam-b"]) {
            dispatch_semaphore_signal(warmEntered);
            dispatch_semaphore_wait(allowWarmFinish,
                                    dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
        }
        if ([cameraID isEqualToString:@"cam-b"] && !allowReopenB)
            return SFUnavailable;
        SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
        SFTestVideoOutput *o = [SFTestVideoOutput new];
        if ([cameraID isEqualToString:@"cam-b"]) {
            sessionB = s;
            outputB = o;
        } else if ([cameraID isEqualToString:@"cam-c"]) {
            lastC = s;
        }
        if (outSession)
            *outSession = s;
        if (outOutput)
            *outOutput = o;
        return SFOK;
    };

    uint8_t px[4] = {0};
    SFStatus status = {0};
    BOOL ok = YES;

    // 1. Old camera A disconnects mid-warmup -> holding picture covers gap while B finishes.
    if ([fixture switchToCamera:@"cam-b"] != 0)
        ok = NO;
    if (ok && dispatch_semaphore_wait(warmEntered,
                                      dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)))
        ok = NO;
    if (ok) {
        dispatch_sync(fixture->_queue, ^{
            [fixture cameraDeviceDisconnected:@"cam-a"];
        });
        status = [fixture read:NULL after:0];
        SFSwitchSnapshot snap = [fixture switchStatus];
        ok = status.cameraAbsent == 2 && status.cameraLosses == 1 &&
             snap.outcome == SFSwitchOutcomeSwitching && audioSession.running;
    }
    dispatch_semaphore_signal(allowWarmFinish);
    if (ok && !sfTestDrain(fixture))
        ok = NO;
    if (ok) {
        ok = !sessionA.running && sessionA.stopCount == 1 && !sessionA.stoppedOnOwnerQueue &&
             sessionB && sessionB.running &&
             sfTestDeliverFrame(fixture, outputB, SFWidth, SFHeight, 255, 0, 0, NO, 0.1) &&
             sfTestDrain(fixture);
    }
    if (ok) {
        BOOL readOk = sfTestReadPreviewPixel(fixture, px, &status);
        SFSwitchSnapshot snap = [fixture switchStatus];
        ok = readOk && snap.outcome == SFSwitchOutcomeSwitched && snap.problem == SFOK &&
             sfTestActiveCameraEquals(fixture, "cam-b") && status.cameraAbsent == 0 &&
             status.cameraLosses == 1 && isBluePixel(px) && audioSession.running;
    }

    // 2. Target disconnects while old camera B stays live -> stays on B without blackout.
    if (ok) {
        blockWarmup = NO;
        if ([fixture switchToCamera:@"cam-c"] != 0 || !sfTestDrain(fixture))
            ok = NO;
    }
    SFTestCaptureSession *standbyC1 = lastC;
    if (ok) {
        dispatch_sync(fixture->_queue, ^{
            [fixture cameraDeviceDisconnected:@"cam-c"];
        });
        ok = sfTestDrain(fixture);
    }
    if (ok) {
        status = [fixture read:NULL after:0];
        SFSwitchSnapshot snap = [fixture switchStatus];
        ok = sessionB.running && sessionB.stopCount == 0 && standbyC1 && !standbyC1.running &&
             standbyC1.stopCount == 1 && !standbyC1.stoppedOnOwnerQueue &&
             snap.outcome == SFSwitchOutcomeStayed && snap.problem == SFUnavailable &&
             status.cameraAbsent == 0 && status.cameraLosses == 1;
    }

    // 3. Active B disconnects during awaiting standby frame, then standby C also disconnects
    //    and rollback fails -> RollbackFailed without double-counting cameraLosses.
    if (ok && ([fixture switchToCamera:@"cam-c"] != 0 || !sfTestDrain(fixture)))
        ok = NO;
    SFTestCaptureSession *standbyC2 = lastC;
    if (ok) {
        dispatch_sync(fixture->_queue, ^{
            [fixture cameraDeviceDisconnected:@"cam-b"];
        });
        status = [fixture read:NULL after:0];
        ok = status.cameraAbsent == 2 && status.cameraLosses == 2;
    }
    if (ok) {
        allowReopenB = NO;
        dispatch_sync(fixture->_queue, ^{
            [fixture cameraDeviceDisconnected:@"cam-c"];
        });
        ok = sfTestDrain(fixture);
    }
    if (ok) {
        status = [fixture read:NULL after:0];
        SFSwitchSnapshot snap = [fixture switchStatus];
        ok = !sessionB.running && standbyC2 && !standbyC2.running &&
             snap.outcome == SFSwitchOutcomeRollbackFailed && snap.problem == SFUnavailable &&
             status.cameraAbsent == 1 && status.cameraLosses == 2 && audioSession.running;
    }

    [fixture close];
    if (!sfTestDrain(fixture))
        return NO;
    SFStatus finished = [fixture read:NULL after:0];
    return ok && finished.done == 1 && finished.problem == SFOK && !audioSession.running &&
           !audioSession.stoppedOnOwnerQueue;
}

static BOOL sfTestSwitchClosingMidFlight(void) {
    // 1. Close while standby createSession is blocked on setup queue: stop: must detach outputs
    //    on _queue without synchronously stopping sessions while setup queue is starting, and
    //    serialise all session stops on setup queue before done == 1.
    {
        SFTestCaptureSession *sessionA = nil;
        SFTestVideoOutput *outputA = nil;
        SFTestCaptureSession *audioSession = nil;
        SFTestSwitchCamera *fixture = sfTestSwitchFixture(@"cam-a", &sessionA, &outputA, &audioSession);
        if (!sfTestDeliverFrame(fixture, outputA, SFWidth, SFHeight, 0, 0, 255, NO, 0.1))
            return NO;

        dispatch_semaphore_t warmEntered = dispatch_semaphore_create(0);
        dispatch_semaphore_t allowWarmFinish = dispatch_semaphore_create(0);
        __block SFTestCaptureSession *lateSession = nil;
        fixture->_testDeviceAvailable = ^BOOL(NSString *cameraID) {
            return [cameraID isEqualToString:@"cam-a"] || [cameraID isEqualToString:@"cam-b"];
        };
        fixture->_testCreateSession = ^SFProblem(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                                 id __autoreleasing *outSession,
                                                 id __autoreleasing *outOutput,
                                                 BOOL *outHardwareRefusal) {
            (void)isSwitch;
            (void)isStandby;
            (void)outHardwareRefusal;
            dispatch_semaphore_signal(warmEntered);
            dispatch_semaphore_wait(allowWarmFinish,
                                    dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            lateSession = s;
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            return SFOK;
        };

        BOOL ok = ([fixture switchToCamera:@"cam-b"] == 0);
        if (ok && dispatch_semaphore_wait(warmEntered,
                                          dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)))
            ok = NO;
        __block uint64_t switchGen = 0;
        if (ok) {
            dispatch_sync(fixture->_queue, ^{
                switchGen = fixture->_switchGeneration;
            });
            BOOL wasActive = [fixture isActiveSwitchGeneration:switchGen];
            [fixture close];
            BOOL nowCancelled = ![fixture isActiveSwitchGeneration:switchGen];
            dispatch_sync(fixture->_queue, ^{});
            SFStatus pending = [fixture read:NULL after:0];
            ok = wasActive && nowCancelled && pending.done == 0 && outputA.detachCount == 1 &&
                 sessionA.running && sessionA.stopCount == 0 && audioSession.running &&
                 audioSession.stopCount == 0;
        }
        dispatch_semaphore_signal(allowWarmFinish);
        if (!sfTestClosed(fixture))
            return NO;
        SFStatus finished = [fixture read:NULL after:0];
        SFSwitchSnapshot snap = [fixture switchStatus];
        if (!(ok && finished.done == 1 && finished.problem == SFOK && !sessionA.running &&
              sessionA.stopCount == 1 && !sessionA.stoppedOnOwnerQueue &&
              sessionA.stoppedOnSetupQueue && !audioSession.running &&
              audioSession.stopCount == 1 && !audioSession.stoppedOnOwnerQueue &&
              audioSession.stoppedOnSetupQueue && lateSession && !lateSession.running &&
              lateSession.stopCount >= 1 && !lateSession.stoppedOnOwnerQueue &&
              lateSession.stoppedOnSetupQueue && snap.outcome == SFSwitchOutcomeIdle))
            return NO;
    }

    // 2. Close after standby createSession succeeds while completion is still queued on _queue.
    {
        SFTestCaptureSession *sessionA = nil;
        SFTestVideoOutput *outputA = nil;
        SFTestCaptureSession *audioSession = nil;
        SFTestSwitchCamera *fixture = sfTestSwitchFixture(@"cam-a", &sessionA, &outputA, &audioSession);
        if (!sfTestDeliverFrame(fixture, outputA, SFWidth, SFHeight, 0, 0, 255, NO, 0.1))
            return NO;

        dispatch_semaphore_t warmEntered = dispatch_semaphore_create(0);
        dispatch_semaphore_t allowWarmFinish = dispatch_semaphore_create(0);
        __block SFTestCaptureSession *queuedSession = nil;
        __block SFTestVideoOutput *queuedOutput = nil;
        fixture->_testDeviceAvailable = ^BOOL(NSString *cameraID) {
            return [cameraID isEqualToString:@"cam-a"] || [cameraID isEqualToString:@"cam-b"];
        };
        fixture->_testCreateSession = ^SFProblem(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                                 id __autoreleasing *outSession,
                                                 id __autoreleasing *outOutput,
                                                 BOOL *outHardwareRefusal) {
            (void)isSwitch;
            (void)isStandby;
            (void)outHardwareRefusal;
            dispatch_semaphore_signal(warmEntered);
            dispatch_semaphore_wait(allowWarmFinish,
                                    dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            queuedSession = s;
            queuedOutput = o;
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            return SFOK;
        };

        BOOL ok = ([fixture switchToCamera:@"cam-b"] == 0);
        if (ok && dispatch_semaphore_wait(warmEntered,
                                          dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)))
            ok = NO;
        BOOL queueSuspended = NO;
        if (ok) {
            dispatch_suspend(fixture->_queue);
            queueSuspended = YES;
        }
        dispatch_semaphore_signal(allowWarmFinish);
        if (ok) {
            dispatch_sync(fixture->_cameraSetupQueue, ^{});
            [fixture close];
        }
        if (queueSuspended)
            dispatch_resume(fixture->_queue);
        if (!sfTestClosed(fixture))
            return NO;
        SFStatus finished = [fixture read:NULL after:0];
        SFSwitchSnapshot snap = [fixture switchStatus];
        if (!(ok && finished.done == 1 && finished.problem == SFOK && queuedSession &&
              !queuedSession.running && queuedSession.stopCount == 1 &&
              !queuedSession.stoppedOnOwnerQueue && queuedSession.stoppedOnSetupQueue &&
              queuedOutput && queuedOutput.detachCount == 1 && !sessionA.running &&
              !sessionA.stoppedOnOwnerQueue && !audioSession.running &&
              !audioSession.stoppedOnOwnerQueue && snap.outcome == SFSwitchOutcomeIdle))
            return NO;
    }

    // 3. Close while both active and standby sessions are running (SFSwitchAwaitingStandbyFrame).
    {
        SFTestCaptureSession *sessionA = nil;
        SFTestVideoOutput *outputA = nil;
        SFTestCaptureSession *audioSession = nil;
        SFTestSwitchCamera *fixture = sfTestSwitchFixture(@"cam-a", &sessionA, &outputA, &audioSession);
        if (!sfTestDeliverFrame(fixture, outputA, SFWidth, SFHeight, 0, 0, 255, NO, 0.1))
            return NO;

        __block SFTestCaptureSession *sessionB = nil;
        __block SFTestVideoOutput *outputB = nil;
        fixture->_testDeviceAvailable = ^BOOL(NSString *cameraID) {
            return [cameraID isEqualToString:@"cam-a"] || [cameraID isEqualToString:@"cam-b"];
        };
        fixture->_testCreateSession = ^SFProblem(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                                 id __autoreleasing *outSession,
                                                 id __autoreleasing *outOutput,
                                                 BOOL *outHardwareRefusal) {
            (void)isSwitch;
            (void)isStandby;
            (void)outHardwareRefusal;
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            sessionB = s;
            outputB = o;
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            return SFOK;
        };

        if ([fixture switchToCamera:@"cam-b"] != 0 || !sfTestDrain(fixture))
            return NO;
        if (!sessionA.running || !sessionB || !sessionB.running)
            return NO;
        [fixture close];
        if (!sfTestClosed(fixture))
            return NO;
        SFStatus finished = [fixture read:NULL after:0];
        SFSwitchSnapshot snap = [fixture switchStatus];
        int64_t previewAfterClose = finished.preview;
        if (!sfTestDeliverFrame(fixture, outputB, SFWidth, SFHeight, 255, 0, 0, NO, 0.1))
            return NO;
        SFStatus afterLateFrame = [fixture read:NULL after:0];
        if (!(finished.done == 1 && finished.problem == SFOK && !sessionA.running &&
              sessionA.stopCount >= 1 && !sessionA.stoppedOnOwnerQueue &&
              sessionA.stoppedOnSetupQueue && outputA.detachCount >= 1 && !sessionB.running &&
              sessionB.stopCount >= 1 && !sessionB.stoppedOnOwnerQueue &&
              sessionB.stoppedOnSetupQueue && outputB.detachCount >= 1 && !audioSession.running &&
              audioSession.stopCount >= 1 && !audioSession.stoppedOnOwnerQueue &&
              audioSession.stoppedOnSetupQueue && snap.outcome == SFSwitchOutcomeIdle &&
              afterLateFrame.done == 1 && afterLateFrame.preview == previewAfterClose))
            return NO;
    }

    return YES;
}

static SFCamera *sfTestConnectFixture(NSString *cameraID, NSString *micID) {
    SFCamera *fixture = [SFCamera new];
    fixture->_queue = dispatch_queue_create("studio.test.connect.owner",
                                            DISPATCH_QUEUE_SERIAL_WITH_AUTORELEASE_POOL);
    fixture->_cameraSetupQueue = dispatch_queue_create("studio.test.connect.setup",
                                                       DISPATCH_QUEUE_SERIAL_WITH_AUTORELEASE_POOL);
    dispatch_queue_set_specific(fixture->_queue, &kSFOwnerQueueKey, (void *)1, NULL);
    dispatch_queue_set_specific(fixture->_cameraSetupQueue, &kSFSetupQueueKey, (void *)1, NULL);
    fixture->_cameraWork = dispatch_group_create();
    fixture->_small = [NSMutableData dataWithLength:SFPreviewBytes];
    fixture->_rgba = [NSMutableData dataWithLength:SFPreviewBytes];
    fixture->_observers = [NSMutableArray array];
    fixture->_camera = [cameraID copy];
    fixture->_publishedCamera = [cameraID copy];
    fixture->_profile = SFDefaultBGRAProfile();
    fixture->_mic = [micID copy];
    fixture->_state.audio = micID != nil;
    fixture->_published = fixture->_state;
    fixture->_useFakeTime = YES;
    fixture->_fakeTime = 100.0;
    fixture->_audioClockPts = fixture->_audioClockEnd = fixture->_nextHoldPts =
        fixture->_lastVideoPts = kCMTimeInvalid;
    fixture->_videoPtsOffset = kCMTimeZero;
    return fixture;
}

static BOOL sfTestConnectStopCloseSerialization(void) {
    // 1. connect runs audio and video setup strictly on _cameraSetupQueue (never _queue),
    //    adopts running sessions, and close stops both on _cameraSetupQueue.
    {
        SFCamera *fixture = sfTestConnectFixture(@"cam-a", @"mic-1");
        __block BOOL audioOnSetup = NO, audioOnOwner = NO, videoOnSetup = NO, videoOnOwner = NO;
        __block SFTestCaptureSession *audioSess = nil, *videoSess = nil;
        fixture->_testDeviceAvailable = ^BOOL(NSString *cameraID) {
            return [cameraID isEqualToString:@"cam-a"];
        };
        fixture->_testCreateAudioSession = ^SFProblem(NSString *micID,
                                                      id __autoreleasing *outSession,
                                                      id __autoreleasing *outOutput,
                                                      uint32_t *outChannels) {
            audioOnSetup = dispatch_get_specific(&kSFSetupQueueKey) != NULL;
            audioOnOwner = dispatch_get_specific(&kSFOwnerQueueKey) != NULL;
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:micID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            audioSess = s;
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            if (outChannels)
                *outChannels = 2;
            return SFOK;
        };
        fixture->_testCreateSession = ^SFProblem(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                                 id __autoreleasing *outSession,
                                                 id __autoreleasing *outOutput,
                                                 BOOL *outHardwareRefusal) {
            (void)isSwitch;
            (void)isStandby;
            (void)outHardwareRefusal;
            videoOnSetup = dispatch_get_specific(&kSFSetupQueueKey) != NULL;
            videoOnOwner = dispatch_get_specific(&kSFOwnerQueueKey) != NULL;
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            videoSess = s;
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            return SFOK;
        };
        dispatch_sync(fixture->_queue, ^{
            [fixture connect];
        });
        if (!sfTestDrain(fixture))
            return NO;
        BOOL adopted = audioOnSetup && !audioOnOwner && videoOnSetup && !videoOnOwner &&
                       audioSess && audioSess.running && videoSess && videoSess.running &&
                       fixture->_audioCapture == (id)audioSess &&
                       fixture->_videoCapture == (id)videoSess && fixture->_timer != nil;
        [fixture close];
        if (!sfTestDrain(fixture))
            return NO;
        SFStatus finished = [fixture read:NULL after:0];
        if (!(adopted && finished.done == 1 && finished.problem == SFOK && !audioSess.running &&
              !audioSess.stoppedOnOwnerQueue && audioSess.stoppedOnSetupQueue &&
              !videoSess.running && !videoSess.stoppedOnOwnerQueue && videoSess.stoppedOnSetupQueue))
            return NO;
    }

    // 2. close while connect is blocked on setup queue must not deadlock or leave running sessions.
    {
        SFCamera *fixture = sfTestConnectFixture(@"cam-a", @"mic-1");
        dispatch_semaphore_t entered = dispatch_semaphore_create(0);
        dispatch_semaphore_t allowFinish = dispatch_semaphore_create(0);
        __block SFTestCaptureSession *audioSess = nil, *videoSess = nil;
        fixture->_testDeviceAvailable = ^BOOL(NSString *cameraID) {
            return [cameraID isEqualToString:@"cam-a"];
        };
        fixture->_testCreateAudioSession = ^SFProblem(NSString *micID,
                                                      id __autoreleasing *outSession,
                                                      id __autoreleasing *outOutput,
                                                      uint32_t *outChannels) {
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:micID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            audioSess = s;
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            if (outChannels)
                *outChannels = 2;
            return SFOK;
        };
        fixture->_testCreateSession = ^SFProblem(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                                 id __autoreleasing *outSession,
                                                 id __autoreleasing *outOutput,
                                                 BOOL *outHardwareRefusal) {
            (void)isSwitch;
            (void)isStandby;
            (void)outHardwareRefusal;
            dispatch_semaphore_signal(entered);
            dispatch_semaphore_wait(allowFinish,
                                    dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            videoSess = s;
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            return SFOK;
        };
        dispatch_sync(fixture->_queue, ^{
            [fixture connect];
        });
        if (dispatch_semaphore_wait(entered, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)))
            return NO;
        [fixture close];
        dispatch_sync(fixture->_queue, ^{});
        SFStatus pending = [fixture read:NULL after:0];
        dispatch_semaphore_signal(allowFinish);
        if (!sfTestDrain(fixture))
            return NO;
        SFStatus finished = [fixture read:NULL after:0];
        if (!(pending.done == 0 && finished.done == 1 && finished.problem == SFOK && audioSess &&
              !audioSess.running && !audioSess.stoppedOnOwnerQueue &&
              audioSess.stoppedOnSetupQueue && videoSess && !videoSess.running &&
              !videoSess.stoppedOnOwnerQueue && videoSess.stoppedOnSetupQueue))
            return NO;
    }

    // 3. connect rejects adoption if a session stops running before adoption on _queue.
    {
        SFCamera *fixture = sfTestConnectFixture(@"cam-a", @"mic-1");
        dispatch_semaphore_t entered = dispatch_semaphore_create(0);
        dispatch_semaphore_t allowFinish = dispatch_semaphore_create(0);
        __block SFTestCaptureSession *audioSess = nil, *videoSess = nil;
        fixture->_testDeviceAvailable = ^BOOL(NSString *cameraID) {
            return [cameraID isEqualToString:@"cam-a"];
        };
        fixture->_testCreateAudioSession = ^SFProblem(NSString *micID,
                                                      id __autoreleasing *outSession,
                                                      id __autoreleasing *outOutput,
                                                      uint32_t *outChannels) {
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:micID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            audioSess = s;
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            if (outChannels)
                *outChannels = 2;
            return SFOK;
        };
        fixture->_testCreateSession = ^SFProblem(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                                 id __autoreleasing *outSession,
                                                 id __autoreleasing *outOutput,
                                                 BOOL *outHardwareRefusal) {
            (void)isSwitch;
            (void)isStandby;
            (void)outHardwareRefusal;
            dispatch_semaphore_signal(entered);
            dispatch_semaphore_wait(allowFinish,
                                    dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            videoSess = s;
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            return SFOK;
        };
        dispatch_sync(fixture->_queue, ^{
            [fixture connect];
        });
        if (dispatch_semaphore_wait(entered, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)))
            return NO;
        dispatch_suspend(fixture->_queue);
        dispatch_semaphore_signal(allowFinish);
        dispatch_sync(fixture->_cameraSetupQueue, ^{});
        videoSess.running = NO;
        dispatch_resume(fixture->_queue);
        if (!sfTestDrain(fixture))
            return NO;
        SFStatus finished = [fixture read:NULL after:0];
        if (!(finished.done == 1 && finished.problem == SFUnavailable &&
              fixture->_videoCapture == nil && fixture->_audioCapture == nil && audioSess &&
              !audioSess.running && !audioSess.stoppedOnOwnerQueue &&
              audioSess.stoppedOnSetupQueue && videoSess && !videoSess.running &&
              !videoSess.stoppedOnOwnerQueue))
            return NO;
    }

    // 4. stop: triggered synchronously inside audio: on _queue never waits synchronously on setup
    //    queue and stops all sessions off _queue once setup queue unblocks.
    {
        SFTestCaptureSession *sessionA = nil;
        SFTestVideoOutput *outputA = nil;
        SFTestCaptureSession *audioSession = nil;
        SFCamera *fixture = sfTestSwitchFixture(@"cam-a", &sessionA, &outputA, &audioSession);
        dispatch_semaphore_t setupBlocked = dispatch_semaphore_create(0);
        dispatch_semaphore_t allowSetup = dispatch_semaphore_create(0);
        dispatch_async(fixture->_cameraSetupQueue, ^{
            dispatch_semaphore_signal(setupBlocked);
            dispatch_semaphore_wait(allowSetup,
                                    dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
        });
        if (dispatch_semaphore_wait(setupBlocked,
                                    dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)))
            return NO;

        // A video sample buffer has no audio ASBD, so audio: synchronously triggers [self stop:SFFormat].
        CMSampleBufferRef badAudio =
            makeTestVideoSample(64, 64, 0, 0, 0, CMTimeMake(100 * 48000, 48000));
        if (!badAudio) {
            dispatch_semaphore_signal(allowSetup);
            return NO;
        }
        dispatch_sync(fixture->_queue, ^{
            [fixture audio:badAudio patternLateness:0.];
        });
        CFRelease(badAudio);
        SFStatus pending = [fixture read:NULL after:0];
        BOOL immediateOk = pending.done == 0 && pending.problem == SFFormat &&
                           outputA.detachCount == 1 && sessionA.running &&
                           sessionA.stopCount == 0 && audioSession.running &&
                           audioSession.stopCount == 0;
        dispatch_semaphore_signal(allowSetup);
        if (!sfTestDrain(fixture))
            return NO;
        SFStatus finished = [fixture read:NULL after:0];
        if (!(immediateOk && finished.done == 1 && finished.problem == SFFormat &&
              !sessionA.running && sessionA.stopCount == 1 && !sessionA.stoppedOnOwnerQueue &&
              sessionA.stoppedOnSetupQueue && !audioSession.running &&
              audioSession.stopCount == 1 && !audioSession.stoppedOnOwnerQueue &&
              audioSession.stoppedOnSetupQueue))
            return NO;
    }

    return YES;
}

// Inject expensive picture submissions without opening VideoToolbox or any
// device. Keep the ordinary stereo mixer, WAV writer and pressure counters.
@interface SFTestPressureMovie : SFMovie
@property(nonatomic, copy) void (^picture)(int64_t, BOOL);
@property(nonatomic) NSInteger shown;
@property(nonatomic) BOOL wrongClock;
@end

@implementation SFTestPressureMovie
- (int64_t)frames { return _shown; }
- (void)video:(CVPixelBufferRef)pixel time:(CMTime)pts duration:(CMTime)duration {
    int64_t n = self.masterFrame / 1600;
    _wrongClock |= CMTimeCompare(pts, CMTimeMake(n, 30)) != 0;
    if (!CVPixelBufferLockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly)) {
        // SFPattern lights exactly one cell on its 30 Hz sweep.
        const uint8_t *bytes = CVPixelBufferGetBaseAddress(pixel);
        const uint32_t *row = (const uint32_t *)(bytes + 640 * CVPixelBufferGetBytesPerRow(pixel));
        _wrongClock |= row[180 + (n % 30) * 34] != 0xffffc052;
        CVPixelBufferUnlockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly);
    } else {
        _wrongClock = YES;
    }
    BOOL reduced = self.relay.simulateBusy;
    if (reduced) // The production busy branch counts and returns before encoding.
        [self.relay video:pixel time:pts duration:duration origin:self.origin];
    _shown++;
    self.picture(n, reduced);
}
@end

// A Stop pressed from the first picture callback invalidates this very
// catch-up turn. The close block itself cannot execute until we return.
bool sf_pattern_stop_selftest(void *bus, void *master, int64_t lateUs) {
    @autoreleasepool {
        SFTestSwitchCamera *desk = sfTestSwitchFixture(nil, NULL, NULL, NULL);
        __block BOOL ok = NO;
        dispatch_sync(desk->_queue, ^{
            desk->_bus = bus;
            SFTestPressureMovie *movie = [[SFTestPressureMovie alloc]
                initAt:nil audio:YES queue:desk->_queue openingFault:SFHardware relay:nil];
            desk->_movie = movie;
            movie.master = master;
            desk->_nextPatternTick = desk->_fakeTime - (double)lateUs / 1000000.;
            __weak SFCamera *owner = desk;
            movie.picture = ^(int64_t frame, BOOL reduced) {
                if (!frame && !reduced)
                    [owner close];
            };
            [desk deliverPatternAudio];
            movie.picture = nil;
            ok = desk->_testFrame == 1 && !desk->_patternSkipped && !movie.wrongClock &&
                 movie.frames == 1 && movie.masterFrame == 0;
            // Always consume the master, including on failure. The
            // caller retains the bus through the last silent callback.
            [desk close];
            desk->_bus = NULL;
        });
        return sfTestClosed(desk) && ok;
    }
}

bool sf_pattern_clock_selftest(void *bus, void *master, bool pressure, bool paced) {
    @autoreleasepool {
        SFCamera *desk = sfTestSwitchFixture(nil, NULL, NULL, NULL);
        __block BOOL ok = YES;
        dispatch_sync(desk->_queue, ^{
            desk->_bus = bus;
            SFTestPressureMovie *movie = [[SFTestPressureMovie alloc]
                initAt:nil audio:YES queue:desk->_queue openingFault:SFHardware relay:nil];
            desk->_movie = movie;
            movie.master = master;
            movie.relay = [[SFRelay alloc] initWithOwner:NULL];
            movie.relay.adaptive = YES;
            movie.relay.hasAudio = YES;
            desk->_nextPatternTick = desk->_fakeTime;
            double start = now() + 0.040 - desk->_fakeTime;
            void (^pace)(double) = ^(double at) {
                double delay = start + at - now();
                if (paced && delay > 0.)
                    [NSThread sleepForTimeInterval:delay];
            };
            __weak SFCamera *weakDesk = desk;
            movie.picture = ^(int64_t n, BOOL reduced) {
                SFCamera *camera = weakDesk;
                if (pressure && n >= 12 && n < 102) {
                    // 48.1 ms per pair, then even the local picture alone
                    // costs 41 ms. The input still owes one block per 1/30 s.
                    camera->_fakeTime += n < 90 ? .0241 + (reduced ? 0. : .024)
                                                : .041 + (reduced ? 0. : .010);
                    pace(camera->_fakeTime);
                }
            };
            for (int i = 0; i < 120 && desk->_testFrame < 120 && !desk->_closing; ++i) {
                if (!pressure && i && i % 3 == 0) {
                    // A timer firing 2.4 ms early owes a short wait. A full
                    // 33 ms sleep would trigger a needless adaptive skip.
                    desk->_fakeTime = desk->_nextPatternTick - .0024;
                    int64_t delay = [desk deliverPatternAudio];
                    ok &= desk->_testFrame == i && delay >= 2399999 && delay <= 2400001;
                    desk->_fakeTime += (double)delay / NSEC_PER_SEC;
                }
                desk->_fakeTime = MAX(desk->_fakeTime, desk->_nextPatternTick);
                pace(desk->_fakeTime);
                int64_t delay = [desk deliverPatternAudio];
                if (desk->_fakeTime >= desk->_nextPatternTick)
                    ok &= delay == 0;
                if (!pressure)
                    ok &= delay >= 33333332 && delay <= 33333335;
            }
            movie.picture = nil;
            [desk refreshStateFromMovie];
            SFStatus state = desk->_state;
            ok &= !movie.wrongClock && !desk->_closing && desk->_testFrame == 120 &&
                 state.masterFrame == 119 * 1600 && state.dropped == 0 &&
                 state.frames == (pressure ? 117 : 120) &&
                 state.movieSkipped == (pressure ? 3 : 0) &&
                 state.streamSkipped == (pressure ? 59 : 0);
            [desk stop:SFOK];
            desk->_bus = NULL; // The Rust test retains the headphone feed through its last callback.
        });
        if (!sfTestDrain(desk) || !ok)
            return NO;
        // A long suspension cannot replay an arbitrarily old backlog.
        SFCamera *stale = sfTestSwitchFixture(nil, NULL, NULL, NULL);
        dispatch_sync(stale->_queue, ^{
            stale->_nextPatternTick = stale->_fakeTime - 3.1;
            [stale deliverPatternAudio];
        });
        return sfTestDrain(stale) && stale->_state.done && !stale->_testFrame &&
               stale->_state.problem == SFInterrupted;
    }
}

// Exercise capture callbacks, including the session clock correction that the
// timer-driven test card bypasses. The hardware opening fault keeps this fixture
// independent of VideoToolbox and leaves the real WAV writer running.
bool sf_capture_clock_selftest(void *bus, void *master, int64_t jumpNs, bool shared) {
    @autoreleasepool {
        SFTestVideoOutput *live = nil;
        SFCamera *desk = sfTestSwitchFixture(@"cam-a", NULL, &live, NULL);
        __block BOOL ok = YES;
        dispatch_sync(desk->_queue, ^{
            desk->_bus = bus;
            desk->_audioOutput = (AVCaptureAudioDataOutput *)(id)[SFTestVideoOutput new];
            desk->_movie = [[SFMovie alloc] initAt:nil audio:YES queue:desk->_queue
                                      openingFault:SFHardware relay:nil];
            desk->_movie.master = master;
            const float samples[512 * 2] = {0.25f, -0.25f};
            for (int i = 0; ok && i < 120; i++) {
                // The first source stamp falls just past half a 48 kHz frame.
                // Alternate by a single 24 MHz clock tick, rounded to ns.
                int64_t ns = 100000010417LL + i * 512LL * 1000000000LL / 48000;
                desk->_fakeTime = (double)ns / 1e9 + 0.012;
                CMTime pts = CMTimeMake(ns, 1000000000);
                CMTime observed = pts;
                if (i % 2)
                    observed.value -= 42;
                if (i == 30)
                    observed.value += jumpNs;
                CMSampleBufferRef audio = [desk programme:samples frames:512 time:observed];
                if (!audio) {
                    ok = NO;
                    break;
                }
                [desk receiveOutput:desk->_audioOutput sample:audio];
                CFRelease(audio);
                if (i % 3)
                    continue;
                CMTime videoPts = shared && i == 30 ? observed : pts;
                CMSampleBufferRef video = makeTestVideoSample(SFWidth, SFHeight, 0, 0, 255, videoPts);
                if (!video) {
                    ok = NO;
                    break;
                }
                [desk receiveOutput:(AVCaptureOutput *)(id)live sample:video];
                CFRelease(video);
                ok = !desk->_closing && !desk->_state.dropped && !desk->_state.cameraAbsent &&
                     !desk->_hasVideoPtsOffset &&
                     CMTimeCompare(desk->_lastRawVideoPts, videoPts) == 0 &&
                     fabs(CMTimeGetSeconds(CMTimeSubtract(desk->_lastVideoPts, pts))) < 1. / 48000;
            }
            [desk stop:SFOK];
        });
        return sfTestDrain(desk) && ok;
    }
}

static BOOL sfTestSwitchRecordingTimingAndSkew(void) {
    // An advancing camera clock 600 ms behind audio cannot catch a moving
    // hold by itself. Resume on the first useful image without a reconnect.
    {
        SFTestVideoOutput *live = nil;
        SFCamera *desk = sfTestSwitchFixture(@"cam-a", NULL, &live, NULL);
        SFTestMovie *movie = [[SFTestMovie alloc] initWithQueue:desk->_queue];
        dispatch_sync(desk->_queue, ^{ desk->_movie = (SFMovie *)(id)movie; });
        if (!sfTestAdvanceAudioAndMovie(desk, movie, 0.) ||
            !sfTestDeliverFrame(desk, live, SFWidth, SFHeight, 0, 0, 255, NO, 0.) ||
            !sfTestAdvanceAudioAndMovie(desk, movie, 0.9))
            return NO;
        dispatch_sync(desk->_queue, ^{ [desk checkContinuity]; });
        if (!desk->_state.cameraAbsent || !desk->_state.holdingFrames)
            return NO;
        CMTime hold = movie.lastVideoPts;
        for (int i = 1; i <= 3; i++) {
            CMTime source = CMTimeAdd(hold, CMTimeMake(i - 18, 30));
            if (!sfTestDeliverFrameAtPts(desk, live, SFWidth, SFHeight, 0, 0, 255, NO,
                                         source, 1. / 30.) ||
                desk->_state.cameraAbsent || movie.rejectedVideoFrames ||
                CMTimeCompare(movie.lastVideoPts, CMTimeAdd(hold, CMTimeMake(i, 30))))
                return NO;
        }
        [desk close];
        if (!sfTestDrain(desk))
            return NO;
    }
    // A 100 ms capture delay is not an epoch change. Never permanently
    // retime a synchronised camera to the instant of callback delivery.
    {
        SFTestVideoOutput *live = nil;
        SFCamera *desk = sfTestSwitchFixture(@"cam-a", NULL, &live, NULL);
        SFTestMovie *movie = [[SFTestMovie alloc] initWithQueue:desk->_queue];
        dispatch_sync(desk->_queue, ^{ desk->_movie = (SFMovie *)(id)movie; });
        if (!sfTestAdvanceAudioAndMovie(desk, movie, 0.0))
            return NO;
        for (int i = -2; i <= 3; i++) {
            CMTime pts = CMTimeAdd(movie.origin, CMTimeMake(i, 30));
            if (!sfTestDeliverFrameAtPts(desk, live, SFWidth, SFHeight, 0, 0, 255, NO,
                                         pts, 1.0 / 30.0))
                return NO;
            if (movie.frames != MAX(0, i + 1) || desk->_hasVideoPtsOffset ||
                (i >= 0 && CMTimeCompare(movie.lastVideoPts, pts)))
                return NO;
        }
        CMTime stale = movie.lastVideoPts;
        for (int i = 0; i < 18; i++) {
            if (!sfTestDeliverFrameAtPts(desk, live, SFWidth, SFHeight, 0, 0, 255, NO,
                                         stale, 1.0 / 30.0))
                return NO;
        }
        SFStatus stopped = [desk read:NULL after:0];
        if (!stopped.cameraAbsent || !stopped.holdingFrames || stopped.dropped < 18)
            return NO;
        // A returning delayed camera has to overtake the hold without
        // letting the hold advance faster than the video can catch up.
        CMTime hold = movie.lastVideoPts;
        for (int i = -2; i <= 1; i++) {
            CMTime pts = CMTimeAdd(hold, CMTimeMake(i, 30));
            if (!sfTestDeliverFrameAtPts(desk, live, SFWidth, SFHeight, 0, 0, 255, NO,
                                         pts, 1.0 / 30.0))
                return NO;
            dispatch_sync(desk->_queue, ^{ [desk checkContinuity]; });
        }
        if (desk->_state.cameraAbsent || desk->_hasVideoPtsOffset ||
            CMTimeCompare(movie.lastVideoPts, CMTimeAdd(hold, CMTimeMake(1,30))))
            return NO;
        [desk close];
        if (!sfTestDrain(desk))
            return NO;
    }

    // 1. Standby must not cut before movie.origin is established by audio; once audio establishes
    //    origin, standby cuts cleanly and records frame 1 without disturbing audio origin.
    {
        SFTestCaptureSession *sessionA = nil;
        SFTestVideoOutput *outputA = nil;
        SFTestCaptureSession *audioSession = nil;
        SFCamera *fixture = sfTestSwitchFixture(@"cam-a", &sessionA, &outputA, &audioSession);
        SFTestMovie *movie = [[SFTestMovie alloc] initWithQueue:fixture->_queue];
        dispatch_sync(fixture->_queue, ^{
            fixture->_movie = (SFMovie *)(id)movie;
        });

        __block SFTestCaptureSession *sessionB = nil;
        __block SFTestVideoOutput *outputB = nil;
        fixture->_testDeviceAvailable = ^BOOL(NSString *cameraID) {
            return [cameraID isEqualToString:@"cam-a"] || [cameraID isEqualToString:@"cam-b"];
        };
        fixture->_testCreateSession = ^SFProblem(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                                 id __autoreleasing *outSession,
                                                 id __autoreleasing *outOutput,
                                                 BOOL *outHardwareRefusal) {
            (void)isSwitch;
            (void)isStandby;
            (void)outHardwareRefusal;
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            sessionB = s;
            outputB = o;
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            return SFOK;
        };

        if ([fixture switchToCamera:@"cam-b"] != 0 || !sfTestDrain(fixture))
            return NO;
        // Deliver standby frame while movie.origin is still invalid -> must NOT cut.
        if (!sfTestDeliverFrame(fixture, outputB, SFWidth, SFHeight, 255, 0, 0, NO, 0.033))
            return NO;
        SFSwitchSnapshot preOriginSnap = [fixture switchStatus];
        if (!(preOriginSnap.outcome == SFSwitchOutcomeSwitching && sessionA.running &&
              sessionA.stopCount == 0 && sessionB.running && movie.frames == 0 &&
              movie.rejectedVideoFrames == 0))
            return NO;

        // Audio master establishes movie.origin.
        if (!sfTestAdvanceAudioAndMovie(fixture, movie, 0.033))
            return NO;
        CMTime expectedOrigin = movie.origin;
        if (!CMTIME_IS_VALID(expectedOrigin))
            return NO;

        // A valid but delayed standby frame from before the take cannot
        // authorise a cut or stamp a permanent capture delay on the new shot.
        if (!sfTestDeliverFrameAtPts(fixture, outputB, SFWidth, SFHeight, 255, 0, 0, NO,
                                     CMTimeSubtract(expectedOrigin, CMTimeMake(1, 10)), 0.01) ||
            movie.frames || !sessionA.running)
            return NO;
        // Now standby frame cuts cleanly and is recorded into movie.
        if (!sfTestDeliverFrame(fixture, outputB, SFWidth, SFHeight, 255, 0, 0, NO, 0.033) ||
            !sfTestDrain(fixture))
            return NO;
        SFSwitchSnapshot postCutSnap = [fixture switchStatus];
        if (!(postCutSnap.outcome == SFSwitchOutcomeSwitched && !sessionA.running &&
              !sessionA.stoppedOnOwnerQueue && sessionB.running && movie.frames == 1 &&
              movie.rejectedVideoFrames == 0 && movie.lastPixelB >= 240 &&
              CMTimeCompare(movie.origin, expectedOrigin) == 0))
            return NO;

        [fixture close];
        if (!sfTestDrain(fixture))
            return NO;
        if (!(movie.finishMasterCalled && movie.finishCleanCalled && movie.finishCleanFlag))
            return NO;
    }

    // 2. Worst-case 1.5s skew (+0.45s old live vs -0.95s target), huge negative and positive
    //    clock offsets: every frame from the target rebases onto the audio master clock and
    //    records monotonically with zero dropped frames and zero freeze.
    {
        SFTestCaptureSession *sessionA = nil;
        SFTestVideoOutput *outputA = nil;
        SFTestCaptureSession *audioSession = nil;
        SFCamera *fixture = sfTestSwitchFixture(@"cam-a", &sessionA, &outputA, &audioSession);
        SFTestMovie *movie = [[SFTestMovie alloc] initWithQueue:fixture->_queue];
        dispatch_sync(fixture->_queue, ^{
            fixture->_movie = (SFMovie *)(id)movie;
        });
        if (!sfTestAdvanceAudioAndMovie(fixture, movie, 0.0))
            return NO;
        CMTime origin = movie.origin;

        // Old live camera A is +0.45s ahead of audio (100.55s at audio 100.10s).
        if (!sfTestDeliverFrameAtPts(fixture, outputA, SFWidth, SFHeight, 0, 0, 255, NO,
                                     CMTimeMake((int64_t)llround(100.55 * 48000.0), 48000), 0.1))
            return NO;
        if (movie.frames != 1 || movie.rejectedVideoFrames != 0)
            return NO;
        CMTime beforeCutLastPts = movie.lastVideoPts;

        __block SFTestCaptureSession *lastSess = nil;
        __block SFTestVideoOutput *lastOut = nil;
        fixture->_testDeviceAvailable = ^BOOL(NSString *cameraID) {
            return [cameraID isEqualToString:@"cam-a"] || [cameraID isEqualToString:@"cam-b"] ||
                   [cameraID isEqualToString:@"cam-c"] || [cameraID isEqualToString:@"cam-d"];
        };
        fixture->_testCreateSession = ^SFProblem(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                                 id __autoreleasing *outSession,
                                                 id __autoreleasing *outOutput,
                                                 BOOL *outHardwareRefusal) {
            (void)isSwitch;
            (void)isStandby;
            (void)outHardwareRefusal;
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            lastSess = s;
            lastOut = o;
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            return SFOK;
        };

        // Switch to cam-b whose raw PTS is -0.95s behind audio (~1.4s behind _lastVideoPts).
        if ([fixture switchToCamera:@"cam-b"] != 0 || !sfTestDrain(fixture))
            return NO;
        SFTestCaptureSession *sessB = lastSess;
        SFTestVideoOutput *outB = lastOut;
        for (int i = 0; i < 10; i++) {
            double rawSec = 99.18 + i * (1.0 / 30.0);
            CMTime rawPts = CMTimeMake((int64_t)llround(rawSec * 48000.0), 48000);
            if (!sfTestDeliverFrameAtPts(fixture, outB, SFWidth, SFHeight, 255, 0, 0, NO, rawPts,
                                         1.0 / 30.0))
                return NO;
            if (movie.frames != 2 + i || movie.rejectedVideoFrames != 0)
                return NO;
        }
        if (!sfTestDrain(fixture))
            return NO;
        if (!(CMTimeCompare(movie.lastVideoPts, beforeCutLastPts) > 0 &&
              CMTimeCompare(movie.origin, origin) == 0 && movie.lastPixelB >= 240 &&
              !sessionA.running && sessB && sessB.running))
            return NO;

        // Switch to cam-c with huge negative epoch offset (raw PTS starting at 1.0s).
        if ([fixture switchToCamera:@"cam-c"] != 0 || !sfTestDrain(fixture))
            return NO;
        SFTestCaptureSession *sessC = lastSess;
        SFTestVideoOutput *outC = lastOut;
        for (int i = 0; i < 4; i++) {
            CMTime rawPts = CMTimeMake((int64_t)llround((1.0 + i * (1.0 / 30.0)) * 48000.0), 48000);
            if (!sfTestDeliverFrameAtPts(fixture, outC, SFWidth, SFHeight, 0, 0, 255, NO, rawPts,
                                         1.0 / 30.0))
                return NO;
            if (movie.frames != 12 + i || movie.rejectedVideoFrames != 0)
                return NO;
        }
        if (!sfTestDrain(fixture) || !sessC || !sessC.running || sessB.running)
            return NO;

        // Switch to cam-d with huge positive epoch offset (raw PTS starting at 250.0s).
        if ([fixture switchToCamera:@"cam-d"] != 0 || !sfTestDrain(fixture))
            return NO;
        SFTestCaptureSession *sessD = lastSess;
        SFTestVideoOutput *outD = lastOut;
        for (int i = 0; i < 4; i++) {
            CMTime rawPts =
                CMTimeMake((int64_t)llround((250.0 + i * (1.0 / 30.0)) * 48000.0), 48000);
            if (!sfTestDeliverFrameAtPts(fixture, outD, SFWidth, SFHeight, 255, 0, 0, NO, rawPts,
                                         1.0 / 30.0))
                return NO;
            if (movie.frames != 16 + i || movie.rejectedVideoFrames != 0)
                return NO;
        }
        if (!sfTestDrain(fixture) || !sessD || !sessD.running || sessC.running ||
            CMTimeCompare(movie.origin, origin) != 0)
            return NO;

        [fixture close];
        if (!sfTestDrain(fixture))
            return NO;
        SFStatus finished = [fixture read:NULL after:0];
        if (!(finished.done == 1 && finished.problem == SFOK && movie.finishMasterCalled &&
              movie.finishCleanCalled && movie.finishCleanFlag))
            return NO;
    }

    // 3. Stalled live + holding picture + skewed target cut + stale callbacks + closure.
    {
        SFTestCaptureSession *sessionA = nil;
        SFTestVideoOutput *outputA = nil;
        SFTestCaptureSession *audioSession = nil;
        SFCamera *fixture = sfTestSwitchFixture(@"cam-a", &sessionA, &outputA, &audioSession);
        SFTestMovie *movie = [[SFTestMovie alloc] initWithQueue:fixture->_queue];
        dispatch_sync(fixture->_queue, ^{
            fixture->_movie = (SFMovie *)(id)movie;
        });
        if (!sfTestAdvanceAudioAndMovie(fixture, movie, 0.0))
            return NO;
        CMTime origin = movie.origin;
        if (!sfTestDeliverFrame(fixture, outputA, SFWidth, SFHeight, 0, 0, 255, NO, 0.033))
            return NO;

        __block SFTestCaptureSession *sessionB = nil;
        __block SFTestVideoOutput *outputB = nil;
        fixture->_testDeviceAvailable = ^BOOL(NSString *cameraID) {
            return [cameraID isEqualToString:@"cam-a"] || [cameraID isEqualToString:@"cam-b"];
        };
        fixture->_testCreateSession = ^SFProblem(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                                 id __autoreleasing *outSession,
                                                 id __autoreleasing *outOutput,
                                                 BOOL *outHardwareRefusal) {
            (void)isSwitch;
            (void)isStandby;
            (void)outHardwareRefusal;
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            sessionB = s;
            outputB = o;
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            return SFOK;
        };

        if ([fixture switchToCamera:@"cam-b"] != 0 || !sfTestDrain(fixture))
            return NO;

        // Live A stalls past 0.5s -> holding picture covers the gap into movie.
        if (!sfTestAdvanceAudioAndMovie(fixture, movie, 0.65))
            return NO;
        dispatch_sync(fixture->_queue, ^{
            [fixture checkContinuity];
        });
        SFStatus stalled = [fixture read:NULL after:0];
        if (!(stalled.cameraAbsent == 2 && stalled.holdingFrames > 0 && movie.frames >= 2 &&
              movie.rejectedVideoFrames == 0))
            return NO;
        int64_t framesBeforeCut = movie.frames;
        CMTime holdLastPts = movie.lastVideoPts;

        // Skewed standby B arrives with raw PTS BEFORE movie.origin -> rebases past holding PTS.
        CMTime beforeOriginPts = CMTimeSubtract(origin, CMTimeMake(48000, 48000));
        if (!sfTestDeliverFrameAtPts(fixture, outputB, SFWidth, SFHeight, 255, 0, 0, NO,
                                     beforeOriginPts, 0.033) ||
            !sfTestDrain(fixture))
            return NO;
        SFStatus afterCut = [fixture read:NULL after:0];
        if (!(afterCut.cameraAbsent == 0 && movie.frames == framesBeforeCut + 1 &&
              movie.rejectedVideoFrames == 0 && CMTimeCompare(movie.lastVideoPts, holdLastPts) > 0 &&
              movie.lastPixelB >= 240 && CMTimeCompare(movie.origin, origin) == 0))
            return NO;

        // Stale frame, runtime error, and disconnect from old camera A must be ignored.
        int64_t framesAfterCut = movie.frames;
        if (!sfTestDeliverFrame(fixture, outputA, SFWidth, SFHeight, 0, 0, 255, NO, 0.033))
            return NO;
        [NSNotificationCenter.defaultCenter
            postNotificationName:AVCaptureSessionRuntimeErrorNotification
                          object:sessionA];
        dispatch_sync(fixture->_queue, ^{
            [fixture cameraDeviceDisconnected:@"cam-a"];
        });
        if (!sfTestDrain(fixture))
            return NO;
        if (!(movie.frames == framesAfterCut && movie.lastPixelB >= 240 && sessionB.running &&
              sfTestActiveCameraEquals(fixture, "cam-b")))
            return NO;

        [fixture close];
        if (!sfTestDrain(fixture))
            return NO;
        SFStatus finished = [fixture read:NULL after:0];
        if (!(finished.done == 1 && finished.problem == SFOK && !sessionB.running &&
              !sessionB.stoppedOnOwnerQueue && !audioSession.running &&
              !audioSession.stoppedOnOwnerQueue && movie.finishMasterCalled &&
              movie.finishCleanCalled && movie.finishCleanFlag))
            return NO;
    }

    return YES;
}

static BOOL sfTestSwitchStallStarvationRefusalAndAdoption(void) {
    // AVFoundation can post from startRunning before owner-queue adoption.
    {
        SFStartWatch *watch = [SFStartWatch new];
        SFTestCaptureSession *session = [[SFTestCaptureSession alloc] initWithCameraID:@"cam-b"];
        [watch attach:session];
        NSError *refusal = [NSError errorWithDomain:AVFoundationErrorDomain
                                              code:AVErrorDeviceAlreadyUsedByAnotherSession
                                          userInfo:nil];
        [NSNotificationCenter.defaultCenter postNotificationName:AVCaptureSessionRuntimeErrorNotification
            object:session userInfo:@{ AVCaptureSessionErrorKey: refusal }];
        if ([watch activate:^(BOOL refused) { (void)refused; }] || !watch.refused)
            return NO;
    }
    // 1. 0.5s stall (cameraAbsent == 2) during standby warmup + failed standby keeps old camera A
    //    running (no forced teardown/rollback), clears switching notice to cameraAbsent == 1
    //    without double-counting cameraLosses, and resumes smoothly when A delivers again.
    {
        SFTestCaptureSession *sessionA = nil;
        SFTestVideoOutput *outputA = nil;
        SFTestCaptureSession *audioSession = nil;
        SFCamera *fixture = sfTestSwitchFixture(@"cam-a", &sessionA, &outputA, &audioSession);
        if (!sfTestDeliverFrame(fixture, outputA, SFWidth, SFHeight, 0, 0, 255, NO, 0.1))
            return NO;

        __block SFTestCaptureSession *standbyB = nil;
        __block SFTestVideoOutput *standbyBOut = nil;
        fixture->_testDeviceAvailable = ^BOOL(NSString *cameraID) {
            return [cameraID isEqualToString:@"cam-a"] || [cameraID isEqualToString:@"cam-b"];
        };
        fixture->_testCreateSession = ^SFProblem(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                                 id __autoreleasing *outSession,
                                                 id __autoreleasing *outOutput,
                                                 BOOL *outHardwareRefusal) {
            (void)isSwitch;
            (void)isStandby;
            (void)outHardwareRefusal;
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            standbyB = s;
            standbyBOut = o;
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            return SFOK;
        };

        if ([fixture switchToCamera:@"cam-b"] != 0 || !sfTestDrain(fixture))
            return NO;
        // Stall camera A for 0.6s during standby warmup -> cameraAbsent == 2.
        if (!sfTestAdvanceAudioAndMovie(fixture, nil, 0.6))
            return NO;
        dispatch_sync(fixture->_queue, ^{
            [fixture checkContinuity];
        });
        SFStatus stalled = [fixture read:NULL after:0];
        if (!(stalled.cameraAbsent == 2 && stalled.cameraLosses == 1 && sessionA.running &&
              sessionA.stopCount == 0))
            return NO;

        // Standby fails with SFFormat -> must NOT tear down still-running sessionA.
        if (!sfTestDeliverFrame(fixture, standbyBOut, 640, 360, 255, 0, 0, NO, 0.05) ||
            !sfTestDrain(fixture))
            return NO;
        SFStatus stayed = [fixture read:NULL after:0];
        SFSwitchSnapshot snap = [fixture switchStatus];
        if (!(snap.outcome == SFSwitchOutcomeStayed && snap.problem == SFFormat &&
              sessionA.running && sessionA.stopCount == 0 && standbyB && !standbyB.running &&
              !standbyB.stoppedOnOwnerQueue && stayed.cameraAbsent == 1 &&
              stayed.cameraLosses == 1))
            return NO;

        // Camera A resumes delivering frames -> recovers immediately with zero teardown.
        uint8_t px[4] = {0};
        SFStatus resumed = {0};
        if (!sfTestDeliverFrame(fixture, outputA, SFWidth, SFHeight, 0, 0, 255, NO, 0.1) ||
            !sfTestReadPreviewPixel(fixture, px, &resumed))
            return NO;
        if (!(resumed.cameraAbsent == 0 && resumed.cameraLosses == 1 && isRedPixel(px) &&
              sessionA.running && sessionA.stopCount == 0))
            return NO;

        // 2. Permanent starvation after failed standby: grace window preserves running sessionA,
        //    then sustained starvation recycles wedged sessionA via reconnectCamera.
        __block SFTestCaptureSession *reconnectedA = nil;
        __block SFTestVideoOutput *reconnectedAOut = nil;
        fixture->_testCreateSession = ^SFProblem(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                                 id __autoreleasing *outSession,
                                                 id __autoreleasing *outOutput,
                                                 BOOL *outHardwareRefusal) {
            (void)isStandby;
            (void)outHardwareRefusal;
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            if (!isSwitch && [cameraID isEqualToString:@"cam-a"]) {
                reconnectedA = s;
                reconnectedAOut = o;
            } else {
                standbyB = s;
                standbyBOut = o;
            }
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            return SFOK;
        };
        if ([fixture switchToCamera:@"cam-b"] != 0 || !sfTestDrain(fixture))
            return NO;
        if (!sfTestAdvanceAudioAndMovie(fixture, nil, 0.6))
            return NO;
        dispatch_sync(fixture->_queue, ^{
            [fixture checkContinuity];
        });
        if (!sfTestAdvanceAudioAndMovie(fixture, nil, 3.1))
            return NO;
        dispatch_sync(fixture->_queue, ^{
            [fixture checkContinuity];
        });
        if (!sfTestDrain(fixture))
            return NO;
        SFStatus postTimeout = [fixture read:NULL after:0];
        if (!(postTimeout.cameraAbsent == 1 && postTimeout.cameraLosses == 2 && sessionA.running &&
              sessionA.stopCount == 0 && [fixture switchStatus].outcome == SFSwitchOutcomeStayed))
            return NO;

        // Inside grace window (1.0s < 1.5s): sessionA stays alive waiting for frames.
        if (!sfTestAdvanceAudioAndMovie(fixture, nil, 1.0))
            return NO;
        dispatch_sync(fixture->_queue, ^{
            [fixture checkContinuity];
        });
        if (!sfTestDrain(fixture) || !sessionA.running || sessionA.stopCount != 0)
            return NO;

        // Past grace window (1.6s >= 1.5s) and starvation threshold (> 3.5s): recycles via reconnect.
        if (!sfTestAdvanceAudioAndMovie(fixture, nil, 0.6))
            return NO;
        dispatch_sync(fixture->_queue, ^{
            [fixture checkContinuity];
        });
        if (!sfTestDrain(fixture))
            return NO;
        if (!(!sessionA.running && sessionA.stopCount == 1 && !sessionA.stoppedOnOwnerQueue &&
              reconnectedA && reconnectedA.running))
            return NO;
        if (!sfTestDeliverFrame(fixture, reconnectedAOut, SFWidth, SFHeight, 0, 0, 255, NO, 0.1))
            return NO;
        SFStatus recovered = [fixture read:NULL after:0];
        if (recovered.cameraAbsent != 0)
            return NO;

        [fixture close];
        if (!sfTestDrain(fixture))
            return NO;
    }

    // 3. Explicit hardware refusal only: generic open failure, non-refusal runtime error, and
    //    unexpected standby stop all stay on healthy live A with zero legacy fallback.
    {
        SFTestCaptureSession *sessionA = nil;
        SFTestVideoOutput *outputA = nil;
        SFTestCaptureSession *audioSession = nil;
        SFCamera *fixture = sfTestSwitchFixture(@"cam-a", &sessionA, &outputA, &audioSession);
        if (!sfTestDeliverFrame(fixture, outputA, SFWidth, SFHeight, 0, 0, 255, NO, 0.1))
            return NO;

        __block int mode = 0;
        __block NSInteger legacyAttempts = 0;
        __block SFTestCaptureSession *lastStandby = nil;
        fixture->_testDeviceAvailable = ^BOOL(NSString *cameraID) {
            return [cameraID isEqualToString:@"cam-a"] || [cameraID isEqualToString:@"cam-b"];
        };
        fixture->_testCreateSession = ^SFProblem(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                                 id __autoreleasing *outSession,
                                                 id __autoreleasing *outOutput,
                                                 BOOL *outHardwareRefusal) {
            (void)isSwitch;
            if (!isStandby)
                legacyAttempts++;
            if (mode == 0) {
                if (outHardwareRefusal)
                    *outHardwareRefusal = NO; // Generic failure, NOT hardware concurrency refusal.
                return SFUnavailable;
            }
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            lastStandby = s;
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            return SFOK;
        };

        // 3a. Generic open failure while target present -> Stayed, no legacy fallback.
        if ([fixture switchToCamera:@"cam-b"] != 0 || !sfTestDrain(fixture))
            return NO;
        if (!([fixture switchStatus].outcome == SFSwitchOutcomeStayed && legacyAttempts == 0 &&
              sessionA.running && sessionA.stopCount == 0))
            return NO;

        // 3b. Non-refusal runtime error (in use by another application) -> Stayed, no fallback.
        mode = 1;
        if ([fixture switchToCamera:@"cam-b"] != 0 || !sfTestDrain(fixture))
            return NO;
        NSError *otherAppError = [NSError errorWithDomain:AVFoundationErrorDomain
                                                     code:AVErrorDeviceInUseByAnotherApplication
                                                 userInfo:nil];
        [NSNotificationCenter.defaultCenter
            postNotificationName:AVCaptureSessionRuntimeErrorNotification
                          object:lastStandby
                        userInfo:@{AVCaptureSessionErrorKey : otherAppError}];
        if (!sfTestDrain(fixture))
            return NO;
        if (!([fixture switchStatus].outcome == SFSwitchOutcomeStayed && legacyAttempts == 0 &&
              sessionA.running && sessionA.stopCount == 0 && !lastStandby.running))
            return NO;

        // 3c. Standby stops unexpectedly without refusal error -> Stayed, no fallback.
        if ([fixture switchToCamera:@"cam-b"] != 0 || !sfTestDrain(fixture))
            return NO;
        lastStandby.running = NO;
        dispatch_sync(fixture->_queue, ^{
            [fixture checkContinuity];
        });
        if (!sfTestDrain(fixture))
            return NO;
        if (!([fixture switchStatus].outcome == SFSwitchOutcomeStayed && legacyAttempts == 0 &&
              sessionA.running && sessionA.stopCount == 0))
            return NO;

        [fixture close];
        if (!sfTestDrain(fixture))
            return NO;
    }

    // 4. Verify session.running before adoption in standby, legacy target, and rollback, plus
    //    atomic sf_switch_snapshot consistency.
    {
        SFTestCaptureSession *sessionA = nil;
        SFTestVideoOutput *outputA = nil;
        SFTestCaptureSession *audioSession = nil;
        SFCamera *fixture = sfTestSwitchFixture(@"cam-a", &sessionA, &outputA, &audioSession);
        if (!sfTestDeliverFrame(fixture, outputA, SFWidth, SFHeight, 0, 0, 255, NO, 0.1))
            return NO;

        // 4a. Standby session stops before adoption on _queue -> rejected, old A stays live.
        dispatch_semaphore_t entered = dispatch_semaphore_create(0);
        dispatch_semaphore_t allowFinish = dispatch_semaphore_create(0);
        __block SFTestCaptureSession *deadStandby = nil;
        __block SFTestVideoOutput *deadStandbyOut = nil;
        fixture->_testDeviceAvailable = ^BOOL(NSString *cameraID) {
            return [cameraID isEqualToString:@"cam-a"] || [cameraID isEqualToString:@"cam-b"];
        };
        fixture->_testCreateSession = ^SFProblem(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                                 id __autoreleasing *outSession,
                                                 id __autoreleasing *outOutput,
                                                 BOOL *outHardwareRefusal) {
            (void)isSwitch;
            (void)isStandby;
            (void)outHardwareRefusal;
            dispatch_semaphore_signal(entered);
            dispatch_semaphore_wait(allowFinish,
                                    dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            deadStandby = s;
            deadStandbyOut = o;
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            return SFOK;
        };
        if ([fixture switchToCamera:@"cam-b"] != 0 ||
            dispatch_semaphore_wait(entered, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)))
            return NO;
        dispatch_suspend(fixture->_queue);
        dispatch_semaphore_signal(allowFinish);
        dispatch_sync(fixture->_cameraSetupQueue, ^{});
        deadStandby.running = NO;
        dispatch_resume(fixture->_queue);
        if (!sfTestDrain(fixture))
            return NO;
        if (!([fixture switchStatus].outcome == SFSwitchOutcomeStayed && sessionA.running &&
              sessionA.stopCount == 0 && deadStandbyOut.detachCount == 1 &&
              fixture->_standbyVideoCapture == nil))
            return NO;

        // 4b. Legacy target stops before adoption -> rolls back cleanly to camera A.
        __block SFTestCaptureSession *deadTarget = nil;
        __block SFTestCaptureSession *rollbackA = nil;
        __block SFTestVideoOutput *rollbackAOut = nil;
        fixture->_testCreateSession = ^SFProblem(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                                 id __autoreleasing *outSession,
                                                 id __autoreleasing *outOutput,
                                                 BOOL *outHardwareRefusal) {
            (void)isSwitch;
            if (isStandby) {
                if (outHardwareRefusal)
                    *outHardwareRefusal = YES;
                return SFUnavailable;
            }
            if ([cameraID isEqualToString:@"cam-b"]) {
                dispatch_semaphore_signal(entered);
                dispatch_semaphore_wait(allowFinish,
                                        dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
                SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
                SFTestVideoOutput *o = [SFTestVideoOutput new];
                deadTarget = s;
                if (outSession)
                    *outSession = s;
                if (outOutput)
                    *outOutput = o;
                return SFOK;
            }
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            rollbackA = s;
            rollbackAOut = o;
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            return SFOK;
        };
        if ([fixture switchToCamera:@"cam-b"] != 0 ||
            dispatch_semaphore_wait(entered, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)))
            return NO;
        dispatch_suspend(fixture->_queue);
        dispatch_semaphore_signal(allowFinish);
        dispatch_sync(fixture->_cameraSetupQueue, ^{});
        deadTarget.running = NO;
        dispatch_resume(fixture->_queue);
        if (!sfTestDrain(fixture))
            return NO;
        if (!(rollbackA && rollbackA.running &&
              sfTestDeliverFrame(fixture, rollbackAOut, SFWidth, SFHeight, 0, 0, 255, NO, 0.1)))
            return NO;
        if ([fixture switchStatus].outcome != SFSwitchOutcomeRolledBack)
            return NO;

        // 4c. Rollback session stops before adoption -> RollbackFailed, cameraAbsent == 1.
        __block SFTestCaptureSession *deadRollback = nil;
        fixture->_testCreateSession = ^SFProblem(NSString *cameraID, BOOL isSwitch, BOOL isStandby,
                                                 id __autoreleasing *outSession,
                                                 id __autoreleasing *outOutput,
                                                 BOOL *outHardwareRefusal) {
            (void)isSwitch;
            if (isStandby) {
                if (outHardwareRefusal)
                    *outHardwareRefusal = YES;
                return SFUnavailable;
            }
            if ([cameraID isEqualToString:@"cam-b"])
                return SFUnavailable;
            dispatch_semaphore_signal(entered);
            dispatch_semaphore_wait(allowFinish,
                                    dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
            SFTestCaptureSession *s = [[SFTestCaptureSession alloc] initWithCameraID:cameraID];
            SFTestVideoOutput *o = [SFTestVideoOutput new];
            deadRollback = s;
            if (outSession)
                *outSession = s;
            if (outOutput)
                *outOutput = o;
            return SFOK;
        };
        if ([fixture switchToCamera:@"cam-b"] != 0 ||
            dispatch_semaphore_wait(entered, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)))
            return NO;
        dispatch_suspend(fixture->_queue);
        dispatch_semaphore_signal(allowFinish);
        dispatch_sync(fixture->_cameraSetupQueue, ^{});
        deadRollback.running = NO;
        dispatch_resume(fixture->_queue);
        if (!sfTestDrain(fixture))
            return NO;
        SFStatus failedStatus = [fixture read:NULL after:0];
        if (!([fixture switchStatus].outcome == SFSwitchOutcomeRollbackFailed &&
              failedStatus.cameraAbsent == 1 && fixture->_videoCapture == nil))
            return NO;

        // 4d. Atomic sf_switch_snapshot consistency: zero alloc on matching seq, atomic active
        //     camera + outcome + preview pixel on switch transitions.
        char *cam = NULL;
        SFSwitchSnapshot s0 = sf_switch_snapshot((__bridge void *)fixture, 0, &cam);
        BOOL snapOk = s0.outcome == SFSwitchOutcomeRollbackFailed && cam &&
                      strcmp(cam, "cam-a") == 0;
        free(cam);
        cam = NULL;
        SFSwitchSnapshot sSame = sf_switch_snapshot((__bridge void *)fixture, s0.seq, &cam);
        snapOk = snapOk && sSame.seq == s0.seq && cam == NULL;
        if (!snapOk)
            return NO;

        [fixture close];
        if (!sfTestDrain(fixture))
            return NO;
    }

    return YES;
}


bool sf_setup_cancel_selftest(void) {
    @autoreleasepool {
        return sfTestSetupCancellation();
    }
}

bool sf_switch_first_frame_cut_selftest(void) {
    @autoreleasepool {
        return sfTestSwitchFirstFrameCut();
    }
}

bool sf_switch_stale_callbacks_and_unsuitable_frames_selftest(void) {
    @autoreleasepool {
        return sfTestSwitchStaleAndUnsuitableFrames();
    }
}

bool sf_switch_legacy_fallback_and_rollback_selftest(void) {
    @autoreleasepool {
        return sfTestSwitchLegacyFallbackAndRollback();
    }
}

bool sf_switch_camera_loss_during_warmup_selftest(void) {
    @autoreleasepool {
        return sfTestSwitchCameraLossDuringWarmup();
    }
}

bool sf_switch_closing_mid_flight_selftest(void) {
    @autoreleasepool {
        return sfTestSwitchClosingMidFlight();
    }
}

bool sf_connect_stop_close_serialization_selftest(void) {
    @autoreleasepool {
        return sfTestConnectStopCloseSerialization();
    }
}

bool sf_switch_recording_timing_and_skew_selftest(void) {
    @autoreleasepool {
        return sfTestSwitchRecordingTimingAndSkew();
    }
}

bool sf_switch_stall_starvation_refusal_and_adoption_selftest(void) {
    @autoreleasepool {
        return sfTestSwitchStallStarvationRefusalAndAdoption();
    }
}

int sf_dynamic_video_selftest(void) {
    @autoreleasepool {
        const SFVideoProfile profiles[] = {
            {1280, 720, 30, 1, SFPixelNV12, SFColourRec709},
            {1920, 1080, 60, 1, SFPixelNV12, SFColourRec709},
            {3840, 2160, 60, 1, SFPixelNV12, SFColourRec709},
            {3840, 2160, 60, 1, SFPixelP010, SFColourRec2020HLG},
        };
        for (size_t i = 0; i < sizeof(profiles) / sizeof(profiles[0]); ++i) {
            SFVideoProfile profile = profiles[i];
            if (!SFProfileValid(profile))
                return (int)(10 + i);
            SFTestCaptureSession *sessA = nil;
            SFTestVideoOutput *outA = nil;
            SFTestCaptureSession *audSess = nil;
            SFTestSwitchCamera *cam = sfTestSwitchFixture(@"test-cam", &sessA, &outA, &audSess);
            if (!cam)
                return (int)(20 + i);
            cam->_profile = profile;
            SFTestMovie *movie = [[SFTestMovie alloc] initWithQueue:cam->_queue];
            dispatch_sync(cam->_queue, ^{
                cam->_movie = (SFMovie *)(id)movie;
                [cam publish];
            });

            CVPixelBufferRef frame = SFPatternForProfile((int64_t)i, profile);
            if (!frame) {
                [cam close];
                sfTestClosed(cam);
                return (int)(30 + i);
            }
            if (![cam isValidVideoPixel:frame]) {
                CVPixelBufferRelease(frame);
                [cam close];
                sfTestClosed(cam);
                return (int)(40 + i);
            }
            __block SFStatus st = {0};
            dispatch_sync(cam->_queue, ^{
                [cam emitLiveVideo:frame
                              time:kCMTimeZero
                          duration:CMTimeMake((int32_t)profile.fpsDen, (int32_t)profile.fpsNum)
                                at:100.1
                     commitOutcome:NO
                           outcome:SFSwitchOutcomeIdle
                           problem:SFOK];
                st = [cam read:NULL after:0];
            });
            CVPixelBufferRelease(frame);
            if (st.preview < 2) {
                [cam close];
                sfTestClosed(cam);
                return (int)(50 + i);
            }

            // Verify mismatched dimensions fail isValidVideoPixel.
            CVPixelBufferRef wrongSize = SFPatternForProfile(0, (SFVideoProfile){
                profile.width == 1280 ? 1920 : 1280,
                profile.height == 720 ? 1080 : 720,
                30, 1, profile.pixelFormat, profile.colourSpace
            });
            if (!wrongSize || [cam isValidVideoPixel:wrongSize]) {
                if (wrongSize) CVPixelBufferRelease(wrongSize);
                [cam close];
                sfTestClosed(cam);
                return (int)(60 + i);
            }
            CVPixelBufferRelease(wrongSize);

            // Verify HDR refuses 8-bit frames.
            if (profile.pixelFormat == SFPixelP010) {
                CVPixelBufferRef eightBit = SFPatternForProfile(0, (SFVideoProfile){
                    profile.width, profile.height, 60, 1, SFPixelNV12, SFColourRec709
                });
                if (!eightBit || [cam isValidVideoPixel:eightBit]) {
                    if (eightBit) CVPixelBufferRelease(eightBit);
                    [cam close];
                    sfTestClosed(cam);
                    return (int)(70 + i);
                }
                CVPixelBufferRelease(eightBit);
            }

            // Verify holding picture matches profile geometry and format.
            CVPixelBufferRef hold = SFHoldingPictureForProfile(profile);
            if (!hold || CVPixelBufferGetWidth(hold) != profile.width ||
                CVPixelBufferGetHeight(hold) != profile.height ||
                ![cam isValidVideoPixel:hold]) {
                if (hold) CVPixelBufferRelease(hold);
                [cam close];
                sfTestClosed(cam);
                return (int)(80 + i);
            }
            CVPixelBufferRelease(hold);

            // Verify sized card cut succeeds cleanly without blocking.
            size_t cardBytes = (size_t)profile.width * profile.height * 4;
            uint8_t *bgra = malloc(cardBytes);
            if (!bgra) {
                [cam close];
                sfTestClosed(cam);
                return (int)(90 + i);
            }
            memset(bgra, 128, cardBytes);
            bool cutOk = sf_cut_card_sized((__bridge void *)cam, bgra, profile.width,
                                           profile.height, cardBytes);
            free(bgra);
            if (!cutOk) {
                [cam close];
                sfTestClosed(cam);
                return (int)(100 + i);
            }
            [cam close];
            if (!sfTestClosed(cam))
                return (int)(110 + i);
        }
        return 0;
    }
}

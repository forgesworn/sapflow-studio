// Only this serial worker touches AVAssetWriter, its inputs or their status.
// It holds immutable compressed pictures and stereo PCM, never a reference
// to the camera, mixer, WAV or relay. The owner bounds outstanding work.
@interface SFMovieFile : NSObject
+ (BOOL)verifyClosing;
- (instancetype)initAt:(NSURL *)url audio:(BOOL)audio stall:(SFWriterStall)stall;
- (void)append:(CMSampleBufferRef)sample audio:(BOOL)audio origin:(CMTime)origin
    completion:(void (^)(SFProblem))done;
- (void)finish:(void (^)(BOOL))done;
- (void)abandon;
@end

@implementation SFMovieFile {
    dispatch_queue_t _io;
    dispatch_semaphore_t _slot, _releaseTest;
    atomic_bool _abandoned, _closing;
    NSURL *_url;
    AVAssetWriter *_writer;
    AVAssetWriterInput *_picture, *_sound;
    SFWriterStall _stall;
    BOOL _withAudio, _failed;
    int64_t _pictures;
}

- (instancetype)initAt:(NSURL *)url audio:(BOOL)audio stall:(SFWriterStall)stall {
    if (!(self = [super init]))
        return nil;
    // A hung OS call cannot be interrupted safely. Account for its worker
    // even after a timeout, across subsequent takes and camera sessions.
    static dispatch_once_t once;
    static dispatch_semaphore_t slots;
    dispatch_once(&once, ^{ slots = dispatch_semaphore_create(2); });
    if (dispatch_semaphore_wait(slots, DISPATCH_TIME_NOW))
        return nil;
    _slot = slots;
    _url = url;
    _withAudio = audio;
    _stall = stall;
    if (stall)
        _releaseTest = dispatch_semaphore_create(0);
    atomic_init(&_abandoned, false);
    atomic_init(&_closing, false);
    dispatch_queue_attr_t attr = dispatch_queue_attr_make_with_autorelease_frequency(
        DISPATCH_QUEUE_SERIAL, DISPATCH_AUTORELEASE_FREQUENCY_WORK_ITEM);
    _io = dispatch_queue_create("studio.movie.file", attr);
    return self;
}

- (void)dealloc {
    if (_slot)
        dispatch_semaphore_signal(_slot);
}

// Synthetic sessions only. Remain inside the simulated call until the
// owner has independently reached its deadline. Return a late result too.
- (BOOL)availableAt:(SFWriterStall)point {
    if (_stall == point && !atomic_load(&_abandoned)) {
        _stall = SFWriterNormal;
        dispatch_semaphore_wait(_releaseTest, dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC));
    }
    return !atomic_load(&_abandoned);
}

- (BOOL)start:(CMSampleBufferRef)sample origin:(CMTime)origin {
    _writer = [AVAssetWriter assetWriterWithURL:_url fileType:AVFileTypeMPEG4 error:NULL];
    if (!_writer || atomic_load(&_abandoned))
        return NO;
    _writer.movieFragmentInterval = CMTimeMake(2, 1);
    _picture =
        [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeVideo
                                           outputSettings:nil
                                         sourceFormatHint:CMSampleBufferGetFormatDescription(sample)];
    _picture.expectsMediaDataInRealTime = YES;
    if (![_writer canAddInput:_picture])
        return NO;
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
        if (![_writer canAddInput:_sound])
            return NO;
        [_writer addInput:_sound];
    }
    if (![self availableAt:SFWriterStart] || ![_writer startWriting])
        return NO;
    [_writer startSessionAtSourceTime:origin];
    return YES;
}

- (SFProblem)write:(CMSampleBufferRef)sample audio:(BOOL)audio origin:(CMTime)origin {
    if (_failed || atomic_load(&_abandoned))
        return SFWrite;
    if (!_writer && (audio || ![self start:sample origin:origin]))
        return SFWrite;
    AVAssetWriterInput *input = audio ? _sound : _picture;
    if (!input.readyForMoreMediaData)
        return SFOverrun;
    if (_pictures >= 30 && ![self availableAt:audio ? SFWriterAudio : SFWriterVideo])
        return SFWrite;
    if (atomic_load(&_abandoned) || ![input appendSampleBuffer:sample])
        return SFWrite;
    if (!audio)
        ++_pictures;
    return SFOK;
}

- (void)append:(CMSampleBufferRef)sample audio:(BOOL)audio origin:(CMTime)origin
    completion:(void (^)(SFProblem))done {
    // Capture the object strongly under ARC. A borrowed CMSampleBufferRef
    // would expire as soon as the encoder or microphone callback returns.
    id retained = (__bridge id)sample;
    dispatch_async(_io, ^{
        SFProblem result = [self write:(__bridge CMSampleBufferRef)retained audio:audio origin:origin];
        if (result != SFOK)
            self->_failed = YES;
        done(result);
    });
}

- (void)releaseFile:(void (^)(BOOL))done {
    BOOL complete = !_failed && _writer.status == AVAssetWriterStatusCompleted;
    _picture = nil;
    _sound = nil;
    _writer = nil;
    if (done)
        done(complete);
}

// The camera queue closes after its last sample. SFMovie may release its
// last reference on another queue. Abandonment and regular completion must
// share one claim on the same playable prefix and writer teardown.
- (void)finish:(void (^)(BOOL))done {
    if (atomic_exchange(&_closing, true))
        return;
    dispatch_async(_io, ^{
        if (self->_writer.status != AVAssetWriterStatusWriting) {
            [self releaseFile:done];
            return;
        }
        [self->_picture markAsFinished];
        [self->_sound markAsFinished];
        [self->_writer finishWritingWithCompletionHandler:^{
            dispatch_async(self->_io, ^{
                [self availableAt:SFWriterFinish];
                [self releaseFile:done];
            });
        }];
    });
}

- (void)abandon {
    atomic_store(&_abandoned, true);
    if (_releaseTest)
        dispatch_semaphore_signal(_releaseTest);
    [self finish:nil];
}

+ (BOOL)verifyClosing {
    SFMovieFile *file = [[SFMovieFile alloc] initAt:nil audio:NO stall:SFWriterNormal];
    if (!file)
        return NO;
    __block NSUInteger completions = 0;
    __block BOOL saved = NO;
    // Race the two callers with no actual writer or drive open.
    dispatch_apply(2, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^(size_t index) {
        (void)index;
        [file finish:^(BOOL complete) {
            completions++;
            saved = complete;
        }];
    });
    [file abandon];
    dispatch_sync(file->_io, ^{});
    return completions == 1 && !saved && atomic_load(&file->_abandoned);
}
@end

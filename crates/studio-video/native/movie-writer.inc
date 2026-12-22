// Only this serial worker touches AVAssetWriter, its inputs or their status.
// It holds immutable compressed pictures and stereo PCM, never a reference
// to the camera, mixer, WAV or relay. The owner bounds outstanding work.
#include <time.h>

extern bool sf_embed_mp4_timecode(const char *path, uint32_t start_frame, uint32_t fps_num,
                                  uint32_t fps_den);

static BOOL SFIsSyncSample(CMSampleBufferRef sample) {
    CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sample, false);
    if (!attachments || CFArrayGetCount(attachments) == 0)
        return YES;
    CFDictionaryRef dict = CFArrayGetValueAtIndex(attachments, 0);
    if (!dict)
        return YES;
    CFBooleanRef notSync = NULL;
    if (CFDictionaryGetValueIfPresent(dict, kCMSampleAttachmentKey_NotSync,
                                      (const void **)&notSync) &&
        notSync && CFEqual(notSync, kCFBooleanTrue))
        return NO;
    return YES;
}

@interface SFMovieFile : NSObject
@property(nonatomic) uint32_t fpsNum;
@property(nonatomic) uint32_t fpsDen;
+ (BOOL)verifyClosing;
- (instancetype)initAt:(NSURL *)url audio:(BOOL)audio stall:(SFWriterStall)stall;
- (instancetype)initInDir:(NSURL *)url
                extension:(NSString *)extension
             partMaxBytes:(uint64_t)partMaxBytes
                    audio:(BOOL)audio
                    stall:(SFWriterStall)stall;
- (void)append:(CMSampleBufferRef)sample audio:(BOOL)audio origin:(CMTime)origin
    completion:(void (^)(SFProblem))done;
- (void)finish:(void (^)(BOOL))done;
- (void)abandon;
@end

@implementation SFMovieFile {
    dispatch_queue_t _io;
    dispatch_semaphore_t _slot, _releaseTest;
    atomic_bool _abandoned, _closing;
    NSURL *_url, *_partURL;
    NSString *_extension;
    uint64_t _partMaxBytes, _partBytes;
    uint32_t _partIndex, _tcStartFrame;
    AVAssetWriter *_writer;
    AVAssetWriterInput *_picture, *_sound, *_timecode;
    SFWriterStall _stall;
    BOOL _withAudio, _failed, _isFileTarget, _wroteTimecode;
    int64_t _pictures;
}

- (instancetype)initAt:(NSURL *)url audio:(BOOL)audio stall:(SFWriterStall)stall {
    NSString *ext = url.pathExtension.lowercaseString;
    BOOL isMov = [ext isEqualToString:@"mov"];
    return [self initInDir:url
                   extension:isMov ? @"mov" : @"mp4"
                partMaxBytes:(uint64_t)3500 * 1024 * 1024
                       audio:audio
                       stall:stall];
}

- (instancetype)initInDir:(NSURL *)url
                extension:(NSString *)extension
             partMaxBytes:(uint64_t)partMaxBytes
                    audio:(BOOL)audio
                    stall:(SFWriterStall)stall {
    if (!(self = [super init]))
        return nil;
    // A hung OS call cannot be interrupted safely. Account for its worker
    // even after a timeout, across subsequent takes and camera sessions.
    static dispatch_once_t once;
    static dispatch_semaphore_t slots;
    dispatch_once(&once, ^{ slots = dispatch_semaphore_create(4); });
    if (dispatch_semaphore_wait(slots, DISPATCH_TIME_NOW))
        return nil;
    _slot = slots;
    _url = url;
    NSString *pathExt = url.pathExtension.lowercaseString;
    _isFileTarget = [pathExt isEqualToString:@"mp4"] || [pathExt isEqualToString:@"mov"];
    _extension = extension.length ? extension : @"mp4";
    _partMaxBytes = partMaxBytes;
    _partIndex = 1;
    _fpsNum = 30;
    _fpsDen = 1;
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

- (NSURL *)currentPartURL {
    if (!_url)
        return nil;
    if (_isFileTarget && _partIndex == 1)
        return _url;
    NSURL *baseDir = _isFileTarget ? [_url URLByDeletingLastPathComponent] : _url;
    NSString *name = [NSString stringWithFormat:@"Video-%03u.%@", _partIndex, _extension];
    return [baseDir URLByAppendingPathComponent:name];
}

- (BOOL)start:(CMSampleBufferRef)sample origin:(CMTime)origin {
    NSURL *partURL = [self currentPartURL];
    if (!partURL || [NSFileManager.defaultManager fileExistsAtPath:partURL.path])
        return NO;
    _partURL = partURL;
    AVFileType container =
        [_extension isEqualToString:@"mov"] ? AVFileTypeQuickTimeMovie : AVFileTypeMPEG4;
    _writer = [AVAssetWriter assetWriterWithURL:partURL fileType:container error:NULL];
    if (!_writer || atomic_load(&_abandoned))
        return NO;
    _writer.movieFragmentInterval = CMTimeMake(2, 1);
    time_t nowSec = time(NULL);
    struct tm lt = {0};
    localtime_r(&nowSec, &lt);
    uint32_t fpsNum = _fpsNum ? _fpsNum : 30;
    uint32_t fpsDen = _fpsDen ? _fpsDen : 1;
    uint32_t nomFps = (fpsNum + fpsDen / 2) / fpsDen;
    if (nomFps < 1)
        nomFps = 1;
    NSString *tcStr = [NSString stringWithFormat:@"%02d:%02d:%02d:00", lt.tm_hour, lt.tm_min, lt.tm_sec];
    _tcStartFrame = (uint32_t)((lt.tm_hour * 3600 + lt.tm_min * 60 + lt.tm_sec) * (int32_t)nomFps);
    AVMutableMetadataItem *tcItem = [AVMutableMetadataItem metadataItem];
    tcItem.keySpace = AVMetadataKeySpaceQuickTimeMetadata;
    tcItem.key = @"com.apple.quicktime.timecode";
    tcItem.value = tcStr;
    _writer.metadata = @[ tcItem ];
    _picture =
        [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeVideo
                                           outputSettings:nil
                                         sourceFormatHint:CMSampleBufferGetFormatDescription(sample)];
    _picture.expectsMediaDataInRealTime = YES;
    if (![_writer canAddInput:_picture])
        return NO;
    [_writer addInput:_picture];
    _timecode = nil;
    _wroteTimecode = NO;
    CMTimeCodeFormatDescriptionRef tcDesc = NULL;
    if (CMTimeCodeFormatDescriptionCreate(
            kCFAllocatorDefault,
            kCMTimeCodeFormatType_TimeCode32,
            CMTimeMake((int64_t)fpsDen, (int32_t)fpsNum),
            nomFps,
            0,
            NULL,
            &tcDesc) == noErr &&
        tcDesc) {
        AVAssetWriterInput *tcInput = [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeTimecode
                                                                          outputSettings:nil
                                                                        sourceFormatHint:tcDesc];
        tcInput.expectsMediaDataInRealTime = YES;
        if ([_writer canAddInput:tcInput]) {
            [_writer addInput:tcInput];
            _timecode = tcInput;
        }
        CFRelease(tcDesc);
    }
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
    if (_timecode && _timecode.readyForMoreMediaData) {
        int32_t totalSeconds = (int32_t)(lt.tm_hour * 3600 + lt.tm_min * 60 + lt.tm_sec);
        int32_t frameNum = CFSwapInt32HostToBig(totalSeconds * (int32_t)nomFps);
        CMBlockBufferRef blockBuf = NULL;
        if (CMBlockBufferCreateWithMemoryBlock(
                kCFAllocatorDefault,
                NULL,
                sizeof(int32_t),
                kCFAllocatorDefault,
                NULL,
                0,
                sizeof(int32_t),
                0,
                &blockBuf) == noErr &&
            blockBuf) {
            if (CMBlockBufferReplaceDataBytes(&frameNum, blockBuf, 0, sizeof(int32_t)) == noErr) {
                CMSampleTimingInfo timing = {
                    .duration = CMTimeMake(1, 1),
                    .presentationTimeStamp = origin,
                    .decodeTimeStamp = kCMTimeInvalid,
                };
                size_t sampleSize = sizeof(int32_t);
                CMSampleBufferRef tcSample = NULL;
                if (CMSampleBufferCreateReady(
                        kCFAllocatorDefault,
                        blockBuf,
                        _timecode.sourceFormatHint,
                        1,
                        1,
                        &timing,
                        1,
                        &sampleSize,
                        &tcSample) == noErr &&
                    tcSample) {
                    if ([_timecode appendSampleBuffer:tcSample])
                        _wroteTimecode = YES;
                    CFRelease(tcSample);
                }
            }
            CFRelease(blockBuf);
        }
    }
    _partBytes = 0;
    return YES;
}

- (BOOL)rollCurrentPart {
    if (!_writer || _writer.status != AVAssetWriterStatusWriting)
        return NO;
    [_picture markAsFinished];
    [_sound markAsFinished];
    [_timecode markAsFinished];
    dispatch_semaphore_t finished = dispatch_semaphore_create(0);
    [_writer finishWritingWithCompletionHandler:^{
        dispatch_semaphore_signal(finished);
    }];
    if (dispatch_semaphore_wait(finished, dispatch_time(DISPATCH_TIME_NOW, 4 * NSEC_PER_SEC)) ||
        _writer.status != AVAssetWriterStatusCompleted || atomic_load(&_abandoned))
        return NO;
    if (!_timecode && _partURL && [_extension isEqualToString:@"mp4"]) {
        uint32_t n = _fpsNum ? _fpsNum : 30;
        uint32_t d = _fpsDen ? _fpsDen : 1;
        sf_embed_mp4_timecode(_partURL.fileSystemRepresentation, _tcStartFrame, n, d);
    }
    _picture = nil;
    _sound = nil;
    _timecode = nil;
    _partURL = nil;
    _wroteTimecode = NO;
    _writer = nil;
    _partBytes = 0;
    if (_partIndex >= 999)
        return NO;
    _partIndex++;
    return YES;
}

- (SFProblem)write:(CMSampleBufferRef)sample audio:(BOOL)audio origin:(CMTime)origin {
    if (_failed || atomic_load(&_abandoned))
        return SFWrite;
    if (!audio && _writer && _partMaxBytes > 0 && _partBytes >= _partMaxBytes &&
        SFIsSyncSample(sample)) {
        if (![self rollCurrentPart])
            return SFWrite;
        origin = CMSampleBufferGetPresentationTimeStamp(sample);
    }
    if (!_writer && (audio || ![self start:sample origin:origin]))
        return SFWrite;
    AVAssetWriterInput *input = audio ? _sound : _picture;
    if (!input.readyForMoreMediaData)
        return SFOverrun;
    if (_pictures >= 30 && ![self availableAt:audio ? SFWriterAudio : SFWriterVideo])
        return SFWrite;
    if (atomic_load(&_abandoned) || ![input appendSampleBuffer:sample])
        return SFWrite;
    CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sample);
    _partBytes += block ? (uint64_t)CMBlockBufferGetDataLength(block) : 0;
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
    if (complete && !_timecode && _partURL && [_extension isEqualToString:@"mp4"]) {
        uint32_t n = _fpsNum ? _fpsNum : 30;
        uint32_t d = _fpsDen ? _fpsDen : 1;
        sf_embed_mp4_timecode(_partURL.fileSystemRepresentation, _tcStartFrame, n, d);
    }
    _picture = nil;
    _sound = nil;
    _timecode = nil;
    _partURL = nil;
    _wroteTimecode = NO;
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
        [self->_timecode markAsFinished];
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

#import "Studio.h"

// Read on a worker. A forced exit can leave different complete fragments for
// picture and sound. Preserve the original and copy only their common prefix.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
int64_t sf_recover(const char *source, const char *destination) {
    @autoreleasepool {
        NSURL *input = [NSURL fileURLWithPath:[NSString stringWithUTF8String:source]];
        NSURL *output = [NSURL fileURLWithPath:[NSString stringWithUTF8String:destination]];
        AVURLAsset *asset = [AVURLAsset
            URLAssetWithURL:input
                    options:@{
                        AVURLAssetPreferPreciseDurationAndTimingKey : @YES,
                        AVURLAssetReferenceRestrictionsKey : @(AVAssetReferenceRestrictionForbidAll)
                    }];
        BOOL video = NO, audio = NO;
        CMTime end = asset.duration;
        if (!CMTIME_IS_NUMERIC(end))
            return -1;
        for (AVAssetTrack *track in asset.tracks) {
            CMFormatDescriptionRef format =
                (__bridge CMFormatDescriptionRef)track.formatDescriptions.firstObject;
            if (!format)
                return -1;
            FourCharCode codec = CMFormatDescriptionGetMediaSubType(format);
            BOOL isTimecode = [track.mediaType isEqualToString:AVMediaTypeTimecode] &&
                              (codec == kCMTimeCodeFormatType_TimeCode32 || codec == 'tmcd');
            if (!video && [track.mediaType isEqualToString:AVMediaTypeVideo] &&
                (codec == kCMVideoCodecType_H264 || codec == kCMVideoCodecType_HEVC ||
                 codec == kCMVideoCodecType_AppleProRes422Proxy ||
                 codec == kCMVideoCodecType_AppleProRes422LT ||
                 codec == kCMVideoCodecType_AppleProRes422))
                video = YES;
            else if (!audio && [track.mediaType isEqualToString:AVMediaTypeAudio] &&
                     codec == kAudioFormatMPEG4AAC)
                audio = YES;
            else if (isTimecode)
                continue;
            else
                return -1;
            CMTime last = CMTimeRangeGetEnd(track.timeRange);
            if (!CMTIME_IS_NUMERIC(last))
                return -1;
            end = CMTimeMinimum(end, last);
        }
        if (!video || CMTimeCompare(end, kCMTimeZero) <= 0)
            return -1;
        AVFileType container =
            [output.pathExtension.lowercaseString isEqualToString:@"mov"]
                ? AVFileTypeQuickTimeMovie
                : AVFileTypeMPEG4;
        AVAssetExportSession *exporter =
            [[AVAssetExportSession alloc] initWithAsset:asset presetName:AVAssetExportPresetPassthrough];
        if (!exporter || ![exporter.supportedFileTypes containsObject:container])
            return -1;
        exporter.outputURL = output;
        exporter.outputFileType = container;
        exporter.timeRange = CMTimeRangeMake(kCMTimeZero, end);
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        [exporter exportAsynchronouslyWithCompletionHandler:^{
            dispatch_semaphore_signal(done);
        }];
        if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 600 * NSEC_PER_SEC))) {
            [exporter cancelExport];
            return -2;
        }
        if (exporter.status != AVAssetExportSessionStatusCompleted)
            return -2;
        return CMTimeConvertScale(end, 1000, kCMTimeRoundingMethod_Default).value;
    }
}
#pragma clang diagnostic pop

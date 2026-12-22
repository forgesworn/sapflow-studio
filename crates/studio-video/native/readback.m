#import "Studio.h"

// Decode the received file, independently of the capture preview. Inspect a
// single picture at any resolution and at most three seconds of sound without
// playing it aloud.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
static BOOL preview(CVPixelBufferRef image, uint8_t *bgra) {
    if (!image)
        return NO;
    CVPixelBufferRef scaled = SFConvertPixelBuffer(NULL, image, SFPreviewWidth, SFPreviewHeight,
                                                   kCVPixelFormatType_32BGRA, SFColourRec709);
    if (!scaled)
        return NO;
    BOOL ok = NO;
    if (CVPixelBufferLockBaseAddress(scaled, kCVPixelBufferLock_ReadOnly) == kCVReturnSuccess) {
        const uint8_t *src = CVPixelBufferGetBaseAddress(scaled);
        size_t stride = CVPixelBufferGetBytesPerRow(scaled);
        size_t rowBytes = (size_t)SFPreviewWidth * 4;
        if (src && stride >= rowBytes) {
            for (size_t y = 0; y < SFPreviewHeight; ++y)
                memcpy(bgra + y * rowBytes, src + y * stride, rowBytes);
            ok = YES;
        }
        CVPixelBufferUnlockBaseAddress(scaled, kCVPixelBufferLock_ReadOnly);
    }
    CVPixelBufferRelease(scaled);
    return ok;
}

int64_t sf_readback(const char *path, bool audio, uint8_t *bgra) {
    @autoreleasepool {
        NSURL *url = [NSURL fileURLWithPath:[NSString stringWithUTF8String:path]];
        AVURLAsset *asset = [AVURLAsset
            URLAssetWithURL:url
                    options:@{
                        AVURLAssetReferenceRestrictionsKey : @(AVAssetReferenceRestrictionForbidAll)
                    }];
        AVAssetTrack *video = [asset tracksWithMediaType:AVMediaTypeVideo].firstObject;
        AVAssetTrack *sound = [asset tracksWithMediaType:AVMediaTypeAudio].firstObject;
        if (!video || (sound != nil) != audio)
            return -1;
        AVAssetReader *reader = [AVAssetReader assetReaderWithAsset:asset error:NULL];
        reader.timeRange = CMTimeRangeMake(kCMTimeZero, CMTimeMake(3, 1));
        AVAssetReaderTrackOutput *picture =
            [AVAssetReaderTrackOutput assetReaderTrackOutputWithTrack:video
                                                       outputSettings:@{
                                                           (NSString *)kCVPixelBufferPixelFormatTypeKey :
                                                               @(kCVPixelFormatType_32BGRA)
                                                       }];
        if (![reader canAddOutput:picture])
            return -1;
        [reader addOutput:picture];
        AVAssetReaderTrackOutput *samples = nil;
        if (audio) {
            samples =
                [AVAssetReaderTrackOutput assetReaderTrackOutputWithTrack:sound
                                                           outputSettings:@{
                                                               AVFormatIDKey : @(kAudioFormatLinearPCM),
                                                               AVLinearPCMBitDepthKey : @16,
                                                               AVLinearPCMIsFloatKey : @NO,
                                                               AVLinearPCMIsBigEndianKey : @NO,
                                                               AVLinearPCMIsNonInterleaved : @NO
                                                           }];
            if (![reader canAddOutput:samples])
                return -1;
            [reader addOutput:samples];
        }
        if (![reader startReading])
            return -1;
        CMSampleBufferRef first = [picture copyNextSampleBuffer];
        if (!first)
            return -1;
        BOOL ok = preview(CMSampleBufferGetImageBuffer(first), bgra);
        CFRelease(first);
        if (!ok)
            return -1;
        int peak = audio ? -1 : 0;
        for (int i = 0; audio && i < 256; i++) {
            CMSampleBufferRef sample = [samples copyNextSampleBuffer];
            if (!sample)
                break;
            CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sample);
            int16_t values[8192];
            size_t bytes = block ? CMBlockBufferGetDataLength(block) : 0;
            if (!bytes || bytes % sizeof(int16_t) || bytes > 48000 * 4 * 4) {
                CFRelease(sample);
                return -1;
            }
            for (size_t offset = 0; offset < bytes; offset += sizeof(values)) {
                size_t chunk = MIN(sizeof(values), bytes - offset);
                if (CMBlockBufferCopyDataBytes(block, offset, chunk, values)) {
                    CFRelease(sample);
                    return -1;
                }
                for (size_t j = 0; j < chunk / sizeof(int16_t); j++)
                    peak = MAX(peak, abs((int)values[j]));
            }
            CFRelease(sample);
        }
        if (reader.status == AVAssetReaderStatusFailed)
            return -1;
        [reader cancelReading];
        return peak;
    }
}
#pragma clang diagnostic pop

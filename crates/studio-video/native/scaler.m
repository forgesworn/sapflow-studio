#import "Studio.h"
#import <Accelerate/Accelerate.h>
#import <math.h>
#import <os/lock.h>

SFVideoProfile SFDefaultProfile(void) {
    return (SFVideoProfile){
        .width = SFDefaultWidth,
        .height = SFDefaultHeight,
        .fpsNum = 30,
        .fpsDen = 1,
        .pixelFormat = SFPixelNV12,
        .colourSpace = SFColourRec709,
    };
}

SFVideoProfile SFDefaultBGRAProfile(void) {
    return (SFVideoProfile){
        .width = SFDefaultWidth,
        .height = SFDefaultHeight,
        .fpsNum = 30,
        .fpsDen = 1,
        .pixelFormat = SFPixelBGRA,
        .colourSpace = SFColourRec709,
    };
}

SFRecordConfig SFDefaultRecordConfig(SFVideoProfile profile) {
    if (!SFProfileValid(profile))
        profile = SFDefaultProfile();
    BOOL hdr = (profile.pixelFormat == SFPixelP010 || profile.colourSpace != SFColourRec709);
    SFVideoProfile stream =
        (profile.width <= 1920 && !hdr)
            ? profile
            : (SFVideoProfile){.width = 1920,
                               .height = 1080,
                               .fpsNum = 30,
                               .fpsDen = 1,
                               .pixelFormat = SFPixelNV12,
                               .colourSpace = SFColourRec709};
    return (SFRecordConfig){
        .codec = hdr ? SFArchiveHEVC10 : SFArchiveH264,
        .bitrateBps = 0,
        .partMaxBytes = (uint64_t)3500 * 1024 * 1024,
        .streamProfile = stream,
        .streamPreset = SFStreamVenueFibre,
        .streamCodec = SFStreamH264,
        .streamAudioBitrateBps = SFMusicRate,
        .avSyncOffsetMs = 0,
    };
}

BOOL SFProfileValid(SFVideoProfile profile) {
    if (profile.width < 640 || profile.width > 7680 || (profile.width & 1) != 0)
        return NO;
    if (profile.height < 360 || profile.height > 4320 || (profile.height & 1) != 0)
        return NO;
    if (profile.fpsNum == 0 || profile.fpsDen == 0)
        return NO;
    double fps = (double)profile.fpsNum / (double)profile.fpsDen;
    if (!isfinite(fps) || fps < 1.0 || fps > 120.0)
        return NO;
    if (profile.pixelFormat > SFPixelMJPEG)
        return NO;
    if (profile.colourSpace > SFColourRec2020PQ)
        return NO;
    if (profile.colourSpace != SFColourRec709 && profile.pixelFormat != SFPixelP010)
        return NO;
    return YES;
}

uint32_t SFDefaultBitrateForProfile(SFVideoProfile profile) {
    uint64_t pixels = (uint64_t)profile.width * (uint64_t)profile.height;
    double fps = profile.fpsDen ? ((double)profile.fpsNum / (double)profile.fpsDen) : 30.0;
    if (pixels <= (uint64_t)1280 * 720)
        return fps > 35.0 ? 6000000u : 4000000u;
    if (pixels <= (uint64_t)1920 * 1080)
        return fps > 35.0 ? 12000000u : 8000000u;
    return fps > 35.0 ? 35000000u : 20000000u;
}

OSType SFCVPixelFormat(uint32_t pixelFormat) {
    switch (pixelFormat) {
    case SFPixelNV12:
        return kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
    case SFPixelP010:
        return kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange;
    case SFPixelYUYV:
        return kCVPixelFormatType_422YpCbCr8_yuvs;
    case SFPixelUYVY:
        return kCVPixelFormatType_422YpCbCr8;
    case SFPixelBGRA:
    default:
        return kCVPixelFormatType_32BGRA;
    }
}

BOOL SFIsSupportedCVPixelFormat(OSType cvFormat) {
    switch (cvFormat) {
    case kCVPixelFormatType_32BGRA:
    case kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange:
    case kCVPixelFormatType_420YpCbCr8BiPlanarFullRange:
    case kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange:
    case kCVPixelFormatType_420YpCbCr10BiPlanarFullRange:
    case kCVPixelFormatType_422YpCbCr8_yuvs:
    case kCVPixelFormatType_422YpCbCr8:
        return YES;
    default:
        return NO;
    }
}

void SFApplyColourAttachments(CVBufferRef buffer, uint32_t colourSpace) {
    if (!buffer)
        return;
    CFStringRef primaries = kCVImageBufferColorPrimaries_ITU_R_709_2;
    CFStringRef transfer = kCVImageBufferTransferFunction_ITU_R_709_2;
    CFStringRef matrix = kCVImageBufferYCbCrMatrix_ITU_R_709_2;
    if (colourSpace == SFColourRec2020HLG) {
        primaries = kCVImageBufferColorPrimaries_ITU_R_2020;
        transfer = kCVImageBufferTransferFunction_ITU_R_2100_HLG;
        matrix = kCVImageBufferYCbCrMatrix_ITU_R_2020;
    } else if (colourSpace == SFColourRec2020PQ) {
        primaries = kCVImageBufferColorPrimaries_ITU_R_2020;
        transfer = kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ;
        matrix = kCVImageBufferYCbCrMatrix_ITU_R_2020;
    }
    CVBufferSetAttachment(buffer, kCVImageBufferColorPrimariesKey, primaries,
                          kCVAttachmentMode_ShouldPropagate);
    CVBufferSetAttachment(buffer, kCVImageBufferTransferFunctionKey, transfer,
                          kCVAttachmentMode_ShouldPropagate);
    CVBufferSetAttachment(buffer, kCVImageBufferYCbCrMatrixKey, matrix,
                          kCVAttachmentMode_ShouldPropagate);
}

uint32_t SFDetectColourSpace(CVBufferRef buffer) {
    if (!buffer)
        return SFColourRec709;
    CFTypeRef transfer = CVBufferCopyAttachment(buffer, kCVImageBufferTransferFunctionKey, NULL);
    if (!transfer)
        return SFColourRec709;
    uint32_t space = SFColourRec709;
    if (CFEqual(transfer, kCVImageBufferTransferFunction_ITU_R_2100_HLG))
        space = SFColourRec2020HLG;
    else if (CFEqual(transfer, kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ))
        space = SFColourRec2020PQ;
    CFRelease(transfer);
    return space;
}

static BOOL ensureTransferSession(VTPixelTransferSessionRef *sessionRef, BOOL preserveAspect) {
    if (!sessionRef)
        return NO;
    if (!*sessionRef) {
        if (VTPixelTransferSessionCreate(kCFAllocatorDefault, sessionRef) != noErr || !*sessionRef)
            return NO;
    }
    CFStringRef mode = preserveAspect ? kVTScalingMode_Letterbox : kVTScalingMode_Normal;
    VTSessionSetProperty(*sessionRef, kVTPixelTransferPropertyKey_ScalingMode, mode);
    return YES;
}

static BOOL convertBGRAtoNV12Fast(CVPixelBufferRef src, CVPixelBufferRef dst, size_t width,
                                  size_t height) {
    static vImage_ARGBToYpCbCr info709;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        vImage_YpCbCrPixelRange range = {16, 128, 235, 240, 235, 16, 240, 16};
        vImageConvert_ARGBToYpCbCr_GenerateConversion(kvImage_ARGBToYpCbCrMatrix_ITU_R_709_2,
                                                      &range, &info709, kvImageARGB8888,
                                                      kvImage420Yp8_CbCr8, kvImageNoFlags);
    });
    if (CVPixelBufferLockBaseAddress(src, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess)
        return NO;
    if (CVPixelBufferLockBaseAddress(dst, 0) != kCVReturnSuccess) {
        CVPixelBufferUnlockBaseAddress(src, kCVPixelBufferLock_ReadOnly);
        return NO;
    }
    vImage_Buffer srcBuf = {CVPixelBufferGetBaseAddress(src), (vImagePixelCount)height,
                            (vImagePixelCount)width, CVPixelBufferGetBytesPerRow(src)};
    vImage_Buffer dstY = {CVPixelBufferGetBaseAddressOfPlane(dst, 0), (vImagePixelCount)height,
                          (vImagePixelCount)width, CVPixelBufferGetBytesPerRowOfPlane(dst, 0)};
    vImage_Buffer dstUV = {CVPixelBufferGetBaseAddressOfPlane(dst, 1), (vImagePixelCount)(height / 2),
                           (vImagePixelCount)(width / 2), CVPixelBufferGetBytesPerRowOfPlane(dst, 1)};
    const uint8_t permuteBGRAtoARGB[4] = {3, 2, 1, 0};
    vImage_Error err = vImageConvert_ARGB8888To420Yp8_CbCr8(
        &srcBuf, &dstY, &dstUV, &info709, permuteBGRAtoARGB, kvImageNoFlags);
    CVPixelBufferUnlockBaseAddress(dst, 0);
    CVPixelBufferUnlockBaseAddress(src, kCVPixelBufferLock_ReadOnly);
    return err == kvImageNoError;
}

BOOL SFConvertPixelBufferInto(VTPixelTransferSessionRef *sessionRef, CVPixelBufferRef src,
                              CVPixelBufferRef dst, uint32_t colourSpace) {
    if (!src || !dst)
        return NO;
    size_t srcWidth = CVPixelBufferGetWidth(src);
    size_t srcHeight = CVPixelBufferGetHeight(src);
    OSType srcFormat = CVPixelBufferGetPixelFormatType(src);
    size_t dstWidth = CVPixelBufferGetWidth(dst);
    size_t dstHeight = CVPixelBufferGetHeight(dst);
    OSType dstFormat = CVPixelBufferGetPixelFormatType(dst);
    if (!srcWidth || !srcHeight || !dstWidth || !dstHeight)
        return NO;

    // In-process SIMD fast path avoids cold VideoToolbox transfer daemon stalls.
    if (srcFormat == kCVPixelFormatType_32BGRA &&
        (dstFormat == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange ||
         dstFormat == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange) &&
        colourSpace == SFColourRec709 && srcWidth == dstWidth && srcHeight == dstHeight &&
        convertBGRAtoNV12Fast(src, dst, dstWidth, dstHeight)) {
        SFApplyColourAttachments(dst, colourSpace);
        return YES;
    }

    VTPixelTransferSessionRef localSession = NULL;
    VTPixelTransferSessionRef *targetSession = sessionRef ? sessionRef : &localSession;
    BOOL diffAspect = (uint64_t)srcWidth * dstHeight != (uint64_t)dstWidth * srcHeight;
    if (!ensureTransferSession(targetSession,
                               diffAspect || srcWidth != dstWidth || srcHeight != dstHeight)) {
        if (localSession) {
            VTPixelTransferSessionInvalidate(localSession);
            CFRelease(localSession);
        }
        return NO;
    }
    OSStatus err = VTPixelTransferSessionTransferImage(*targetSession, src, dst);
    if (localSession) {
        VTPixelTransferSessionInvalidate(localSession);
        CFRelease(localSession);
    }
    if (err != noErr)
        return NO;
    SFApplyColourAttachments(dst, colourSpace);
    return YES;
}

CVPixelBufferRef SFConvertPixelBuffer(VTPixelTransferSessionRef *sessionRef, CVPixelBufferRef src,
                                      size_t dstWidth, size_t dstHeight, OSType dstFormat,
                                      uint32_t colourSpace) {
    if (!src || !dstWidth || !dstHeight)
        return NULL;
    size_t srcWidth = CVPixelBufferGetWidth(src);
    size_t srcHeight = CVPixelBufferGetHeight(src);
    OSType srcFormat = CVPixelBufferGetPixelFormatType(src);
    if (srcWidth == dstWidth && srcHeight == dstHeight && srcFormat == dstFormat) {
        CVPixelBufferRetain(src);
        return src;
    }

    CVPixelBufferRef dst = NULL;
    NSDictionary *attrs = @{(NSString *)kCVPixelBufferIOSurfacePropertiesKey : @{}};
    if (CVPixelBufferCreate(kCFAllocatorDefault, dstWidth, dstHeight, dstFormat,
                            (__bridge CFDictionaryRef)attrs, &dst) != kCVReturnSuccess ||
        !dst)
        return NULL;
    if (!SFConvertPixelBufferInto(sessionRef, src, dst, colourSpace)) {
        CVPixelBufferRelease(dst);
        return NULL;
    }
    return dst;
}

static const vImage_YpCbCrToARGB *yuvInfo709(BOOL fullRange) {
    static vImage_YpCbCrToARGB videoInfo, fullInfo;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        vImage_YpCbCrPixelRange vr = {16, 128, 235, 240, 255, 0, 255, 1};
        vImage_YpCbCrPixelRange fr = {0, 128, 255, 255, 255, 1, 255, 0};
        vImageConvert_YpCbCrToARGB_GenerateConversion(kvImage_YpCbCrToARGBMatrix_ITU_R_709_2, &vr,
                                                      &videoInfo, kvImage420Yp8_CbCr8,
                                                      kvImageARGB8888, kvImageNoFlags);
        vImageConvert_YpCbCrToARGB_GenerateConversion(kvImage_YpCbCrToARGBMatrix_ITU_R_709_2, &fr,
                                                      &fullInfo, kvImage420Yp8_CbCr8,
                                                      kvImageARGB8888, kvImageNoFlags);
    });
    return fullRange ? &fullInfo : &videoInfo;
}

static BOOL scaleBgraToPreviewRGBA(const void *base, size_t w, size_t h, size_t stride,
                                   uint8_t *dstRgba) {
    if (!base || stride < w * 4)
        return NO;
    vImage_Buffer srcBuf = {(void *)base, (vImagePixelCount)h, (vImagePixelCount)w, stride};
    vImage_Buffer dstBuf = {dstRgba, SFPreviewHeight, SFPreviewWidth, (size_t)SFPreviewWidth * 4};
    if (w != SFPreviewWidth || h != SFPreviewHeight) {
        if (vImageScale_ARGB8888(&srcBuf, &dstBuf, NULL, kvImageNoFlags) != kvImageNoError)
            return NO;
        srcBuf = dstBuf;
    }
    const uint8_t order[4] = {2, 1, 0, 3};
    return vImagePermuteChannels_ARGB8888(&srcBuf, &dstBuf, order, kvImageNoFlags) == kvImageNoError;
}

static BOOL scaleYuvFastToPreviewRGBA(CVPixelBufferRef src, size_t srcW, size_t srcH, OSType srcFmt,
                                      uint8_t *dstRgba) {
    if (CVPixelBufferLockBaseAddress(src, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess)
        return NO;
    BOOL ok = NO;
    const uint8_t permuteARGBtoBGRA[4] = {3, 2, 1, 0};

    // Reuse one scratch BGRA buffer matching source size via static lock (never leaks on capture queue).
    if (srcFmt == kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange ||
        srcFmt == kCVPixelFormatType_420YpCbCr10BiPlanarFullRange) {
        const uint8_t *yPlane = CVPixelBufferGetBaseAddressOfPlane(src, 0);
        const uint8_t *uvPlane = CVPixelBufferGetBaseAddressOfPlane(src, 1);
        size_t yStride = CVPixelBufferGetBytesPerRowOfPlane(src, 0);
        size_t uvStride = CVPixelBufferGetBytesPerRowOfPlane(src, 1);
        if (yPlane && uvPlane) {
            uint32_t space = SFDetectColourSpace(src);
            BOOL bt2020 = (space != SFColourRec709);
            const double kr = bt2020 ? 0.2627 : 0.2126;
            const double kg = bt2020 ? 0.6780 : 0.7152;
            const double kb = bt2020 ? 0.0593 : 0.0722;
            const double rCr = 2.0 * (1.0 - kr);
            const double bCb = 2.0 * (1.0 - kb);
            for (size_t dy = 0; dy < SFPreviewHeight; ++dy) {
                size_t sy = (dy * srcH) / SFPreviewHeight;
                const uint16_t *yRow = (const uint16_t *)(yPlane + sy * yStride);
                const uint16_t *uvRow = (const uint16_t *)(uvPlane + (sy / 2) * uvStride);
                uint8_t *out = dstRgba + dy * SFPreviewWidth * 4;
                for (size_t dx = 0; dx < SFPreviewWidth; ++dx) {
                    size_t sx = (dx * srcW) / SFPreviewWidth;
                    size_t uvx = sx & ~(size_t)1;
                    double yv = ((double)(yRow[sx] >> 6) - 64.0) / 876.0;
                    double cb = ((double)(uvRow[uvx] >> 6) - 512.0) / 896.0;
                    double cr = ((double)(uvRow[uvx + 1] >> 6) - 512.0) / 896.0;
                    double rf = yv + rCr * cr;
                    double bf = yv + bCb * cb;
                    double gf = (yv - kr * rf - kb * bf) / kg;
                    int r = (int)llround(rf * 255.0);
                    int g = (int)llround(gf * 255.0);
                    int b = (int)llround(bf * 255.0);
                    out[dx * 4 + 0] = (uint8_t)(r < 0 ? 0 : (r > 255 ? 255 : r));
                    out[dx * 4 + 1] = (uint8_t)(g < 0 ? 0 : (g > 255 ? 255 : g));
                    out[dx * 4 + 2] = (uint8_t)(b < 0 ? 0 : (b > 255 ? 255 : b));
                    out[dx * 4 + 3] = 255;
                }
            }
            ok = YES;
        }
        CVPixelBufferUnlockBaseAddress(src, kCVPixelBufferLock_ReadOnly);
        return ok;
    }

    static NSMutableData *scratchBgra = nil;
    static os_unfair_lock lock = OS_UNFAIR_LOCK_INIT;
    os_unfair_lock_lock(&lock);
    size_t need = srcW * srcH * 4;
    if (!scratchBgra || scratchBgra.length < need)
        scratchBgra = [NSMutableData dataWithLength:need];
    uint8_t *bufBytes = scratchBgra.mutableBytes;
    if (bufBytes) {
        vImage_Buffer destBgra = {bufBytes, (vImagePixelCount)srcH, (vImagePixelCount)srcW,
                                  srcW * 4};
        vImage_Error err = kvImageInvalidParameter;
        if (srcFmt == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange ||
            srcFmt == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange) {
            vImage_Buffer srcY = {CVPixelBufferGetBaseAddressOfPlane(src, 0),
                                  (vImagePixelCount)srcH, (vImagePixelCount)srcW,
                                  CVPixelBufferGetBytesPerRowOfPlane(src, 0)};
            vImage_Buffer srcUV = {CVPixelBufferGetBaseAddressOfPlane(src, 1),
                                   (vImagePixelCount)(srcH / 2), (vImagePixelCount)(srcW / 2),
                                   CVPixelBufferGetBytesPerRowOfPlane(src, 1)};
            BOOL full = (srcFmt == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange);
            err = vImageConvert_420Yp8_CbCr8ToARGB8888(&srcY, &srcUV, &destBgra, yuvInfo709(full),
                                                       permuteARGBtoBGRA, 255, kvImageNoFlags);
        } else if (srcFmt == kCVPixelFormatType_422YpCbCr8_yuvs) {
            vImage_Buffer src422 = {CVPixelBufferGetBaseAddress(src), (vImagePixelCount)srcH,
                                    (vImagePixelCount)srcW, CVPixelBufferGetBytesPerRow(src)};
            err = vImageConvert_422YpCbYpCr8ToARGB8888(&src422, &destBgra, yuvInfo709(NO),
                                                       permuteARGBtoBGRA, 255, kvImageNoFlags);
        } else if (srcFmt == kCVPixelFormatType_422YpCbCr8) {
            vImage_Buffer src422 = {CVPixelBufferGetBaseAddress(src), (vImagePixelCount)srcH,
                                    (vImagePixelCount)srcW, CVPixelBufferGetBytesPerRow(src)};
            err = vImageConvert_422CbYpCrYp8ToARGB8888(&src422, &destBgra, yuvInfo709(NO),
                                                       permuteARGBtoBGRA, 255, kvImageNoFlags);
        }
        if (err == kvImageNoError)
            ok = scaleBgraToPreviewRGBA(bufBytes, srcW, srcH, srcW * 4, dstRgba);
    }
    os_unfair_lock_unlock(&lock);
    CVPixelBufferUnlockBaseAddress(src, kCVPixelBufferLock_ReadOnly);
    return ok;
}

BOOL SFScalePixelBufferToPreviewRGBA(VTPixelTransferSessionRef *sessionRef,
                                     CVPixelBufferRef *scratchBgra, CVPixelBufferRef src,
                                     uint8_t *dstRgba) {
    (void)sessionRef;
    (void)scratchBgra;
    if (!src || !dstRgba)
        return NO;
    size_t srcW = CVPixelBufferGetWidth(src);
    size_t srcH = CVPixelBufferGetHeight(src);
    OSType srcFmt = CVPixelBufferGetPixelFormatType(src);
    if (!srcW || !srcH || !SFIsSupportedCVPixelFormat(srcFmt))
        return NO;
    if (srcFmt == kCVPixelFormatType_32BGRA && !CVPixelBufferIsPlanar(src)) {
        if (CVPixelBufferLockBaseAddress(src, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess)
            return NO;
        BOOL ok = scaleBgraToPreviewRGBA(CVPixelBufferGetBaseAddress(src), srcW, srcH,
                                         CVPixelBufferGetBytesPerRow(src), dstRgba);
        CVPixelBufferUnlockBaseAddress(src, kCVPixelBufferLock_ReadOnly);
        return ok;
    }
    return scaleYuvFastToPreviewRGBA(src, srcW, srcH, srcFmt, dstRgba);
}

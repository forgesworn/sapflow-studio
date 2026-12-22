#import "Studio.h"
#import <os/lock.h>
#import <string.h>

static os_unfair_lock gPatternLock = OS_UNFAIR_LOCK_INIT;
static uint32_t gCachedWidth = 0;
static uint32_t gCachedHeight = 0;
static NSMutableData *gCachedBaseBGRA = nil;
static VTPixelTransferSessionRef gPatternTransfer = NULL;
static CVPixelBufferPoolRef gBgraPool = NULL;
static uint32_t gBgraPoolWidth = 0;
static uint32_t gBgraPoolHeight = 0;
static CVPixelBufferPoolRef gOutPool = NULL;
static uint32_t gOutPoolWidth = 0;
static uint32_t gOutPoolHeight = 0;
static OSType gOutPoolFormat = 0;

static NSData *basePlateForSize(uint32_t width, uint32_t height) {
    if (gCachedBaseBGRA && gCachedWidth == width && gCachedHeight == height)
        return gCachedBaseBGRA;
    size_t rowBytes = (size_t)width * 4;
    NSMutableData *plate = [NSMutableData dataWithLength:rowBytes * height];
    if (!plate)
        return nil;
    const uint32_t bars[] = {0xffe9edf4, 0xffffc052, 0xff59e7d1, 0xff32b77c,
                             0xffc58aff, 0xffed6c75, 0xff5c7cde, 0xff232b3d};
    uint8_t *base = plate.mutableBytes;
    uint32_t barBottom = (uint32_t)((uint64_t)510 * height / 720);
    for (uint32_t y = 0; y < height; ++y) {
        uint32_t *row = (uint32_t *)(base + (size_t)y * rowBytes);
        if (y < barBottom) {
            for (uint32_t x = 0; x < width; ++x)
                row[x] = bars[(x * 8) / width];
        } else {
            for (uint32_t x = 0; x < width; ++x)
                row[x] = 0xff171e2e;
        }
    }
    gCachedWidth = width;
    gCachedHeight = height;
    gCachedBaseBGRA = plate;
    return plate;
}

static CVPixelBufferRef acquirePooledBuffer(CVPixelBufferPoolRef *poolRef, uint32_t *poolW,
                                            uint32_t *poolH, OSType *poolFmt, uint32_t width,
                                            uint32_t height, OSType format) {
    if (!*poolRef || *poolW != width || *poolH != height || (poolFmt && *poolFmt != format)) {
        if (*poolRef) {
            CVPixelBufferPoolFlush(*poolRef, kCVPixelBufferPoolFlushExcessBuffers);
            CVPixelBufferPoolRelease(*poolRef);
            *poolRef = NULL;
        }
        NSDictionary *poolAttrs = @{
            (__bridge NSString *)kCVPixelBufferPoolMinimumBufferCountKey : @0,
            (__bridge NSString *)kCVPixelBufferPoolMaximumBufferAgeKey : @2.0,
        };
        NSDictionary *pixAttrs = @{
            (NSString *)kCVPixelBufferPixelFormatTypeKey : @(format),
            (NSString *)kCVPixelBufferWidthKey : @(width),
            (NSString *)kCVPixelBufferHeightKey : @(height),
            (NSString *)kCVPixelBufferIOSurfacePropertiesKey : @{},
        };
        if (CVPixelBufferPoolCreate(kCFAllocatorDefault, (__bridge CFDictionaryRef)poolAttrs,
                                    (__bridge CFDictionaryRef)pixAttrs, poolRef) != kCVReturnSuccess) {
            *poolRef = NULL;
            return NULL;
        }
        *poolW = width;
        *poolH = height;
        if (poolFmt)
            *poolFmt = format;
    }
    CVPixelBufferRef buffer = NULL;
    if (CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, *poolRef, &buffer) != kCVReturnSuccess)
        return NULL;
    return buffer;
}

CVPixelBufferRef SFPatternForProfile(int64_t frame, SFVideoProfile profile) {
    if (!SFProfileValid(profile))
        profile = SFDefaultBGRAProfile();
    const uint32_t width = profile.width;
    const uint32_t height = profile.height;
    const int fpsRound = (int)llround((double)profile.fpsNum / (double)profile.fpsDen);
    const int cycleFrames = fpsRound > 0 ? fpsRound : 30;
    const int flashFrames = MAX(1, cycleFrames / 10);

    bool stress = getenv("STUDIO_STRESS_PATTERN") != NULL;
#ifdef SF_AUDIT_ENCODER
    bool clockBits = stress && getenv("STUDIO_TEST_PICTURE_CLOCK") != NULL;
#else
    bool clockBits = false;
#endif

    CVPixelBufferRef bgra = NULL;
    NSData *basePlate = nil;
    os_unfair_lock_lock(&gPatternLock);
    basePlate = basePlateForSize(width, height);
    bgra = acquirePooledBuffer(&gBgraPool, &gBgraPoolWidth, &gBgraPoolHeight, NULL, width, height,
                               kCVPixelFormatType_32BGRA);
    os_unfair_lock_unlock(&gPatternLock);

    if (!basePlate || !bgra) {
        if (bgra)
            CVPixelBufferRelease(bgra);
        return NULL;
    }
    if (CVPixelBufferLockBaseAddress(bgra, 0) != kCVReturnSuccess) {
        CVPixelBufferRelease(bgra);
        return NULL;
    }

    const size_t srcRow = (size_t)width * 4;
    const size_t stride = CVPixelBufferGetBytesPerRow(bgra);
    uint8_t *base = CVPixelBufferGetBaseAddress(bgra);
    const uint8_t *plateBytes = basePlate.bytes;
    if (stride == srcRow) {
        memcpy(base, plateBytes, srcRow * height);
    } else {
        for (uint32_t y = 0; y < height; ++y)
            memcpy(base + (size_t)y * stride, plateBytes + (size_t)y * srcRow, srcRow);
    }

    const int sweepCycle = cycleFrames * 3;
    int pos = (int)(((frame % sweepCycle) * (int64_t)width) / sweepCycle);
    uint32_t ySweep0 = (uint32_t)((uint64_t)530 * height / 720);
    uint32_t ySweep1 = (uint32_t)((uint64_t)590 * height / 720);
    for (uint32_t y = ySweep0; y < ySweep1; ++y) {
        uint32_t *row = (uint32_t *)(base + (size_t)y * stride);
        for (int x = 0; x < pos && x < (int)width; ++x)
            row[x] = 0xff59e7d1;
    }

    uint32_t yFlash0 = (uint32_t)((uint64_t)610 * height / 720);
    uint32_t xFlash1 = (uint32_t)((uint64_t)128 * width / 1280);
    uint32_t flashColour = (frame % cycleFrames) < flashFrames ? 0xffffffff : 0xff000000;
    for (uint32_t y = yFlash0; y < height; ++y) {
        uint32_t *row = (uint32_t *)(base + (size_t)y * stride);
        for (uint32_t x = 0; x < xFlash1; ++x)
            row[x] = flashColour;
    }

    uint32_t yTick0 = (uint32_t)((uint64_t)630 * height / 720);
    uint32_t yTick1 = (uint32_t)((uint64_t)674 * height / 720);
    uint32_t xTick0 = (uint32_t)((uint64_t)180 * width / 1280);
    uint32_t xTick1 = (uint32_t)((uint64_t)1200 * width / 1280);
    uint32_t step = MAX(2u, (uint32_t)((uint64_t)34 * width / 1280));
    uint32_t fill = MAX(1u, (uint32_t)((uint64_t)26 * width / 1280));
    uint32_t activeSlot = (uint32_t)(frame % 30);
    for (uint32_t y = yTick0; y < yTick1; ++y) {
        uint32_t *row = (uint32_t *)(base + (size_t)y * stride);
        for (uint32_t x = xTick0; x < xTick1; ++x) {
            if ((x - xTick0) % step < fill)
                row[x] = ((x - xTick0) / step) == activeSlot ? 0xffffc052 : 0xff48526a;
        }
    }

    if (stress) {
        uint32_t noise = (uint32_t)frame + 1;
        uint32_t yNoise0 = (uint32_t)((uint64_t)160 * height / 720);
        uint32_t yNoise1 = (uint32_t)((uint64_t)400 * height / 720);
        for (uint32_t y = yNoise0; y < yNoise1; ++y) {
            uint32_t *row = (uint32_t *)(base + (size_t)y * stride);
            for (uint32_t x = 0; x < width; ++x) {
                noise ^= noise << 13;
                noise ^= noise >> 17;
                noise ^= noise << 5;
                row[x] = 0xff000000 | (noise & 0xffffff);
            }
        }
    }

    if (clockBits) {
        uint32_t yClock0 = (uint32_t)((uint64_t)64 * height / 720);
        uint32_t yClock1 = (uint32_t)((uint64_t)128 * height / 720);
        for (uint32_t y = yClock0; y < yClock1; ++y) {
            uint32_t *row = (uint32_t *)(base + (size_t)y * stride);
            for (uint32_t x = 0; x < width; ++x) {
                unsigned cell = (x * 40u) / width;
                bool bit = (((uint64_t)frame >> (cell / 2)) ^ cell) & 1u;
                row[x] = bit ? 0xffffffff : 0xff000000;
            }
        }
    }

    CVPixelBufferUnlockBaseAddress(bgra, 0);
    SFApplyColourAttachments(bgra, SFColourRec709);

    if (profile.pixelFormat == SFPixelBGRA || profile.pixelFormat == SFPixelMJPEG)
        return bgra;

    OSType dstFmt = SFCVPixelFormat(profile.pixelFormat);
    CVPixelBufferRef out = NULL;
    os_unfair_lock_lock(&gPatternLock);
    out = acquirePooledBuffer(&gOutPool, &gOutPoolWidth, &gOutPoolHeight, &gOutPoolFormat, width,
                              height, dstFmt);
    os_unfair_lock_unlock(&gPatternLock);
    if (!out) {
        CVPixelBufferRelease(bgra);
        return NULL;
    }

    BOOL ok = NO;
    if (profile.pixelFormat == SFPixelNV12 && profile.colourSpace == SFColourRec709) {
        ok = SFConvertPixelBufferInto(NULL, bgra, out, profile.colourSpace);
    } else {
        os_unfair_lock_lock(&gPatternLock);
        ok = SFConvertPixelBufferInto(&gPatternTransfer, bgra, out, profile.colourSpace);
        os_unfair_lock_unlock(&gPatternLock);
    }
    CVPixelBufferRelease(bgra);
    if (!ok) {
        CVPixelBufferRelease(out);
        return NULL;
    }
    return out;
}

CVPixelBufferRef SFPattern(int64_t frame) {
    return SFPatternForProfile(frame, SFDefaultBGRAProfile());
}

CVPixelBufferRef SFHoldingPictureForProfile(SFVideoProfile profile) {
    if (!SFProfileValid(profile))
        profile = SFDefaultBGRAProfile();
    const uint32_t width = profile.width;
    const uint32_t height = profile.height;
    CVPixelBufferRef bgra = NULL;
    NSDictionary *attributes = @{(NSString *)kCVPixelBufferIOSurfacePropertiesKey : @{}};
    if (CVPixelBufferCreate(NULL, width, height, kCVPixelFormatType_32BGRA,
                            (__bridge CFDictionaryRef)attributes, &bgra))
        return NULL;
    if (CVPixelBufferLockBaseAddress(bgra, 0)) {
        CVPixelBufferRelease(bgra);
        return NULL;
    }
    const size_t stride = CVPixelBufferGetBytesPerRow(bgra);
    uint8_t *base = CVPixelBufferGetBaseAddress(bgra);
    const double sx = (double)width / 1280.0;
    const double sy = (double)height / 720.0;
    const uint32_t panelX0 = (uint32_t)llround(420.0 * sx);
    const uint32_t panelX1 = (uint32_t)llround(860.0 * sx);
    const uint32_t panelY0 = (uint32_t)llround(286.0 * sy);
    const uint32_t panelY1 = (uint32_t)llround(434.0 * sy);
    const uint32_t borderW = MAX(2u, (uint32_t)llround(2.0 * sx));
    const uint32_t borderH = MAX(2u, (uint32_t)llround(2.0 * sy));
    const uint32_t glyphX0 = (uint32_t)llround(591.0 * sx);
    const uint32_t glyphX1 = (uint32_t)llround(689.0 * sx);
    const uint32_t glyphSlotW = MAX(4u, (uint32_t)llround(22.0 * sx));
    const uint32_t glyphBarW = MAX(2u, (uint32_t)llround(10.0 * sx));
    const uint32_t midY = height / 2;
    const uint32_t maxDy = (uint32_t)llround(36.0 * sy);
    const uint32_t barStepY = MAX(2u, (uint32_t)llround(12.0 * sy));

    for (uint32_t y = 0; y < height; ++y) {
        uint32_t *row = (uint32_t *)(base + (size_t)y * stride);
        BOOL inPanelY = y >= panelY0 && y < panelY1;
        BOOL borderY = inPanelY && (y < panelY0 + borderH || y >= panelY1 - borderH);
        uint32_t dy = y >= midY ? y - midY : midY - y;
        for (uint32_t x = 0; x < width; ++x) {
            uint32_t colour = 0xff1c212b;
            if (inPanelY && x >= panelX0 && x < panelX1) {
                if (borderY || x < panelX0 + borderW || x >= panelX1 - borderW) {
                    colour = 0xff3a4354;
                } else {
                    colour = 0xff232936;
                    if (x >= glyphX0 && x < glyphX1 && dy < maxDy) {
                        uint32_t offset = x - glyphX0;
                        uint32_t slot = offset / glyphSlotW;
                        uint32_t local = offset % glyphSlotW;
                        if (slot < 5 && local < glyphBarW) {
                            uint32_t dist = slot >= 2 ? slot - 2 : 2 - slot;
                            if (dy < (3 - dist) * barStepY)
                                colour = 0xff7a869a;
                        }
                    }
                }
            }
            row[x] = colour;
        }
    }
    CVPixelBufferUnlockBaseAddress(bgra, 0);
    SFApplyColourAttachments(bgra, SFColourRec709);
    if (profile.pixelFormat == SFPixelBGRA || profile.pixelFormat == SFPixelMJPEG)
        return bgra;
    CVPixelBufferRef converted = SFConvertPixelBuffer(NULL, bgra, width, height,
                                                      SFCVPixelFormat(profile.pixelFormat),
                                                      profile.colourSpace);
    CVPixelBufferRelease(bgra);
    return converted;
}

CVPixelBufferRef SFHoldingPicture(void) {
    return SFHoldingPictureForProfile(SFDefaultBGRAProfile());
}

CMSampleBufferRef SFPulseForProfile(int64_t frame, SFVideoProfile profile) {
    if (!SFProfileValid(profile))
        profile = SFDefaultBGRAProfile();
    uint64_t num = (uint64_t)profile.fpsNum;
    uint64_t den = (uint64_t)profile.fpsDen;
    int64_t startSample = (int64_t)(((uint64_t)frame * 48000ULL * den) / num);
    int64_t endSample = (int64_t)(((uint64_t)(frame + 1) * 48000ULL * den) / num);
    size_t frames = (size_t)MAX((int64_t)1, endSample - startSample);
    NSMutableData *pcm = [NSMutableData dataWithLength:frames * 2 * sizeof(float)];
    if (!pcm)
        return NULL;
    float *pair = pcm.mutableBytes;

    bool loss = getenv("STUDIO_TEST_LOSS") != NULL;
    bool stress = getenv("STUDIO_STRESS_PATTERN") != NULL;
    bool markers = getenv("STUDIO_TEST_MARKERS") != NULL;
    double syncHz = 1000.;
#ifdef SF_AUDIT_ENCODER
    if (getenv("STUDIO_TEST_SEPARATE_SYNC") && getenv("STUDIO_TEST_MUSIC"))
        syncHz = 3000.;
    bool music = getenv("STUDIO_TEST_MUSIC") != NULL;
    const int bass[] = {131, 110, 87, 98};
    const int lead[] = {1046, 1318, 1568, 2094, 1976, 1568, 1318, 1046,
                        1396, 2094, 2638, 2094, 2350, 1976, 1568, 1174};
#endif
    uint32_t seed = 1 + (uint32_t)frame;
    for (size_t i = 0; i < frames; i++) {
        int64_t absSample = startSample + (int64_t)i;
        int64_t inSecond = absSample % 48000;
        double t = (double)inSecond / 48000.;
        double wave = inSecond < 4800 ? 0.36 * sin(2 * M_PI * syncHz * t) : 0.;
        pair[2 * i] = (float)(wave + 0.04 * sin(2 * M_PI * 440. * t));
        pair[2 * i + 1] = (float)(wave + 0.04 * sin(2 * M_PI * 880. * t));
        if (markers) {
            int64_t sec = (absSample / 48000) % 80;
            pair[2 * i] += (float)(0.04 * sin(2 * M_PI * (1400 + 40 * sec) * t));
        }
#ifdef SF_AUDIT_ENCODER
        if (music) {
            unsigned long n = (unsigned long)(absSample % 192000);
            int note = (int)(n / 12000);
            double u = (n % 12000) / 12000.;
            double body = .115 * sin(2 * M_PI * bass[note / 4] * t) * (1. - .65 * t);
            double pick = (8 * u) * (1. - u) * (1. - u) * (1. - u) *
                          sin(2 * M_PI * lead[note] * (u * .25));
            pair[2 * i] += (float)(body + (note % 2 ? .08 : .18) * pick);
            pair[2 * i + 1] += (float)(body + (note % 2 ? .18 : .08) * pick);
        }
#endif
        if (stress) {
            for (int channel = 0; channel < 2; channel++) {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                pair[2 * i + channel] += (float)(0.065 * ((double)seed / 2147483648. - 1.));
            }
        }
        if (loss) {
            int64_t frame30 = absSample / 1600;
            if ((frame30 >= 120 && frame30 < 180) || (frame30 >= 300 && frame30 < 315))
                pair[2 * i] = pair[2 * i + 1] = 0;
            else if (frame30 >= 30 && frame30 < 90)
                pair[2 * i + 1] = 0;
            else if (frame30 >= 210 && frame30 < 270)
                pair[2 * i] = 0;
        }
    }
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
    size_t byteLen = pcm.length;
    if (CMAudioFormatDescriptionCreate(NULL, &stream, 0, NULL, 0, NULL, NULL, &format))
        return NULL;
    if (!CMBlockBufferCreateWithMemoryBlock(NULL, NULL, byteLen, NULL, NULL, 0, byteLen, 0, &block)) {
        if (!CMBlockBufferReplaceDataBytes(pair, block, 0, byteLen))
            CMAudioSampleBufferCreateReadyWithPacketDescriptions(
                NULL, block, format, (CMItemCount)frames, CMTimeMake(startSample, 48000), NULL,
                &sample);
        CFRelease(block);
    }
    CFRelease(format);
    return sample;
}

CMSampleBufferRef SFPulse(int64_t frame) {
    return SFPulseForProfile(frame, SFDefaultBGRAProfile());
}

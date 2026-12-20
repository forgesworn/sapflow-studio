#import "Studio.h"

// A moving sweep and a three-frame flash every second. The matching audio
// pulse lets an independent decoder measure the recorded timing.
CVPixelBufferRef SFPattern(int64_t frame) {
    CVPixelBufferRef pixel = NULL;
    NSDictionary *attributes = @{(NSString *)kCVPixelBufferIOSurfacePropertiesKey : @{}};
    if (CVPixelBufferCreate(NULL, SFWidth, SFHeight, kCVPixelFormatType_32BGRA,
                            (__bridge CFDictionaryRef)attributes, &pixel))
        return NULL;
    if (CVPixelBufferLockBaseAddress(pixel, 0)) {
        CVPixelBufferRelease(pixel);
        return NULL;
    }
    const uint32_t bars[] = {0xffe9edf4, 0xffffc052, 0xff59e7d1, 0xff32b77c,
                             0xffc58aff, 0xffed6c75, 0xff5c7cde, 0xff232b3d};
    // Optional synthetic movement for the throttled uplink fixture.
    bool stress = getenv("STUDIO_STRESS_PATTERN") != NULL;
    uint32_t noise = (uint32_t)frame + 1;
    int pos = (int)((frame % 90) * SFWidth / 90);
    const size_t stride = CVPixelBufferGetBytesPerRow(pixel);
    uint8_t *base = CVPixelBufferGetBaseAddress(pixel);
    for (int y = 0; y < SFHeight; ++y) {
        uint32_t *row = (uint32_t *)(base + y * stride);
        for (int x = 0; x < SFWidth; ++x) {
            uint32_t colour = y < 510 ? bars[x / 160] : 0xff171e2e;
            if (y >= 530 && y < 590 && x < pos)
                colour = 0xff59e7d1;
            if (y >= 610 && x < 128)
                colour = frame % 30 < 3 ? 0xffffffff : 0xff000000;
            if (y >= 630 && y < 674 && x >= 180 && x < 1200 && (x - 180) % 34 < 26)
                colour = (x - 180) / 34 == frame % 30 ? 0xffffc052 : 0xff48526a;
            if (stress && y >= 160 && y < 400) {
                noise ^= noise << 13;
                noise ^= noise >> 17;
                noise ^= noise << 5;
                colour = 0xff000000 | (noise & 0xffffff);
            }
            row[x] = colour;
        }
    }
#ifdef SF_AUDIT_ENCODER
    // Generated pictures only. Each high/low pair carries one bit of
    // the 30 Hz source counter. A whole 8 h take fits in twenty bits.
    if (stress && getenv("STUDIO_TEST_PICTURE_CLOCK")) {
        for (int y = 64; y < 128; y++) {
            uint32_t *row = (uint32_t *)(base + y * stride);
            for (int x = 0; x < SFWidth; x++) {
                unsigned cell = x * 40 / SFWidth;
                bool bit = ((frame >> (cell / 2)) ^ cell) & 1;
                row[x] = bit ? 0xffffffff : 0xff000000;
            }
        }
    }
#endif
    CVPixelBufferUnlockBaseAddress(pixel, 0);
    return pixel;
}

// Lightweight neutral holding card shown while selected audio continues without a camera picture.
CVPixelBufferRef SFHoldingPicture(void) {
    CVPixelBufferRef pixel = NULL;
    NSDictionary *attributes = @{(NSString *)kCVPixelBufferIOSurfacePropertiesKey : @{}};
    if (CVPixelBufferCreate(NULL, SFWidth, SFHeight, kCVPixelFormatType_32BGRA,
                            (__bridge CFDictionaryRef)attributes, &pixel))
        return NULL;
    if (CVPixelBufferLockBaseAddress(pixel, 0)) {
        CVPixelBufferRelease(pixel);
        return NULL;
    }
    const size_t stride = CVPixelBufferGetBytesPerRow(pixel);
    uint8_t *base = CVPixelBufferGetBaseAddress(pixel);
    for (int y = 0; y < SFHeight; ++y) {
        uint32_t *row = (uint32_t *)(base + y * stride);
        BOOL inPanelY = y >= 286 && y < 434;
        BOOL borderY = inPanelY && (y < 288 || y >= 432);
        int dy = y >= 360 ? y - 360 : 360 - y;
        for (int x = 0; x < SFWidth; ++x) {
            uint32_t colour = 0xff1c212b;
            if (inPanelY && x >= 420 && x < 860) {
                if (borderY || x < 422 || x >= 858) {
                    colour = 0xff3a4354;
                } else {
                    colour = 0xff232936;
                    if (x >= 591 && x < 689 && dy < 36) {
                        int offset = x - 591;
                        int slot = offset / 22;
                        int local = offset % 22;
                        if (slot >= 0 && slot < 5 && local < 10) {
                            int dist = slot >= 2 ? slot - 2 : 2 - slot;
                            if (dy < (3 - dist) * 12)
                                colour = 0xff7a869a;
                        }
                    }
                }
            }
            row[x] = colour;
        }
    }
    CVPixelBufferUnlockBaseAddress(pixel, 0);
    return pixel;
}

CMSampleBufferRef SFPulse(int64_t frame) {
    enum { frames = 1600 };
    float pair[frames * 2];
    bool loss = getenv("STUDIO_TEST_LOSS") != NULL;
    bool stress = getenv("STUDIO_STRESS_PATTERN") != NULL;
    bool markers = getenv("STUDIO_TEST_MARKERS") != NULL;
    double syncHz = 1000.;
#ifdef SF_AUDIT_ENCODER
    // A file can start on any AAC packet. The 1 kHz cue leaks into
    // the 880 Hz bin when a 50 ms analysis straddles its trailing edge.
    // Isolate the cue in the score rehearsal only. Leave both channel
    // pilots, noise, music, pulse timing and amplitude unchanged.
    if (getenv("STUDIO_TEST_SEPARATE_SYNC") && getenv("STUDIO_TEST_MUSIC")) syncHz = 3000.;
    // Four changing bass notes and sixteen plucked notes. Different
    // attacks on each side leave ample headroom for the pilots and pulse.
    bool music = getenv("STUDIO_TEST_MUSIC") != NULL;
    const int bass[] = {131, 110, 87, 98};
    const int lead[] = {1046, 1318, 1568, 2094, 1976, 1568, 1318, 1046,
                        1396, 2094, 2638, 2094, 2350, 1976, 1568, 1174};
#endif
    uint32_t seed = 1 + (uint32_t)frame;
    for (size_t i = 0; i < frames; i++) {
        double t = (double)(frame % 30 * frames + i) / 48000.;
        double wave = frame % 30 < 3 ? 0.36 * sin(2 * M_PI * syncHz * t) : 0.;
        // Two quiet, different pilot tones catch a silent, swapped or folded channel.
        pair[2 * i] = wave + 0.04 * sin(2 * M_PI * 440. * t);
        pair[2 * i + 1] = wave + 0.04 * sin(2 * M_PI * 880. * t);
        // One identifiable pitch per second for the short browser rehearsal.
        if (markers)
            pair[2 * i] += 0.04 * sin(2 * M_PI * (1400 + 40 * (frame / 30 % 80)) * t);
#ifdef SF_AUDIT_ENCODER
        if (music) {
            unsigned long n = (frame % 120) * frames + i;
            int note = n / 12000;
            double u = (n % 12000) / 12000.;
            double body = .115 * sin(2 * M_PI * bass[note / 4] * t) * (1. - .65 * t);
            double pick = (8 * u) * (1. - u) * (1. - u) * (1. - u)
                          * sin(2 * M_PI * lead[note] * (u * .25));
            pair[2 * i] += body + (note % 2 ? .08 : .18) * pick;
            pair[2 * i + 1] += body + (note % 2 ? .18 : .08) * pick;
        }
#endif
        if (stress) {
            // Broadband content exercises the music bitrate while keeping
            // both pilot tones and the stronger sync pulse measurable.
            for (int channel = 0; channel < 2; channel++) {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                pair[2 * i + channel] += 0.065 * ((double)seed / 2147483648. - 1.);
            }
        }
        // Generated sources only. The portable fixture follows the same schedule.
        if (loss) {
            if ((frame >= 120 && frame < 180) || (frame >= 300 && frame < 315))
                pair[2 * i] = pair[2 * i + 1] = 0;
            else if (frame >= 30 && frame < 90)
                pair[2 * i + 1] = 0;
            else if (frame >= 210 && frame < 270)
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
    if (CMAudioFormatDescriptionCreate(NULL, &stream, 0, NULL, 0, NULL, NULL, &format))
        return NULL;
    if (!CMBlockBufferCreateWithMemoryBlock(NULL, NULL, sizeof(pair), NULL, NULL, 0, sizeof(pair), 0,
                                            &block)) {
        if (!CMBlockBufferReplaceDataBytes(pair, block, 0, sizeof(pair)))
            CMAudioSampleBufferCreateReadyWithPacketDescriptions(NULL, block, format, frames,
                                                                 CMTimeMake(frame, 30), NULL, &sample);
        CFRelease(block);
    }
    CFRelease(format);
    return sample;
}

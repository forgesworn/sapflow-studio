// Render three seconds of Studio's actual looping generator for OBS.
// No capture device is created. Run inside the comparison's empty folder.
#import "Studio.h"
#include <stdio.h>

int main(void) {
    FILE *sound = fopen("source.f32", "wx");
    FILE *picture = fopen("source.bgra", "wx");
    if (!sound || !picture) return 1;
    for (int i = 0; i < 90; ++i) @autoreleasepool {
        CVPixelBufferRef frame = SFPattern(i);
        CMSampleBufferRef pulse = SFPulse(i);
        if (!frame || !pulse || CVPixelBufferLockBaseAddress(frame, kCVPixelBufferLock_ReadOnly))
            return 1;
        uint8_t *pixels = CVPixelBufferGetBaseAddress(frame);
        for (int y = 0; y < SFHeight; y++) {
            if (fwrite(pixels, 4, SFWidth, picture) != SFWidth) return 1;
            pixels += CVPixelBufferGetBytesPerRow(frame);
        }
        CVPixelBufferUnlockBaseAddress(frame, kCVPixelBufferLock_ReadOnly);
        CVPixelBufferRelease(frame);
        CMBlockBufferRef block = CMSampleBufferGetDataBuffer(pulse);
        float samples[1600 * 2];
        if (!block || CMBlockBufferGetDataLength(block) != sizeof samples ||
            CMBlockBufferCopyDataBytes(block, 0, sizeof samples, samples) ||
            fwrite(samples, sizeof samples, 1, sound) != 1) return 1;
        CFRelease(pulse);
    }
    return fclose(sound) || fclose(picture);
}

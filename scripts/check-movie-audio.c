// Streaming comparison for the Mac stress pattern. Its independent noise
// on each channel makes a one-sample slip detectable even under the pilots.
// stdin is f32le stereo decoded by the external player. Never retain PCM.
#include <math.h>
#include <stdint.h>
#include <stdio.h>

enum { window = 1600, unit = 1024 };

static double sample(const uint8_t p[3]) {
    return (p[0] + 256 * p[1] + 65536 * (int8_t)p[2]) / 8388608.;
}

int main(int argc, char **argv) {
    double least = 1, least_margin = 1;
    uint64_t frames = 0;
    for (int i = 1; i < argc; ++i) {
        FILE *file = fopen(argv[i], "rb");
        uint8_t header[60], pcm[window][2][3];
        float movie[window][2];
        if (!file || fread(header, 1, 60, file) != 60)
            return 1;
        size_t n;
        while ((n = fread(pcm, 1, sizeof pcm, file)) != 0) {
            if (n != sizeof pcm || fread(movie, sizeof movie[0], window, stdin) != window) {
                fprintf(stderr, "Short movie or WAV at frame %llu\n", (unsigned long long)frames);
                return 2;
            }
            for (int ch = 0; ch < 2; ++ch) {
                double x[window], y[window];
                // Suppress the repeated tones. Include both ends of every
                // block, with the same context for either adjacent lag.
                for (int j = 1; j < window; ++j) {
                    x[j] = sample(pcm[j][ch]) - .7 * sample(pcm[j-1][ch]);
                    y[j] = movie[j][ch] - .7 * movie[j-1][ch];
                }
                double corr[3];
                for (int k = 0; k < 3; ++k) {
                    double xy = 0, xx = 0, yy = 0;
                    for (int j = 2; j < window - 1; ++j) {
                        double a = x[j], b = y[j + k - 1];
                        xy += a * b;
                        xx += a * a;
                        yy += b * b;
                    }
                    if (!(xx > 0 && yy > 0 && isfinite(xy)))
                        return 3;
                    corr[k] = xy / sqrt(xx * yy);
                }
                double margin = corr[1] - fmax(corr[0], corr[2]);
                if (!(corr[1] > .5 && margin > .12)) {
                    fprintf(stderr, "Movie alignment at stereo frame %llu side %d, lag -1,0,+1 %.4f %.4f %.4f\n",
                        (unsigned long long)frames, ch, corr[0], corr[1], corr[2]);
                    return 4;
                }
                least = fmin(least, corr[1]);
                least_margin = fmin(least_margin, margin);
            }
            frames += window;
        }
        if (ferror(file) || fclose(file))
            return 5;
    }
    float pad[unit][2];
    size_t bytes = fread(pad, 1, sizeof pad, stdin);
    if (!frames || bytes >= sizeof pad || bytes % sizeof pad[0] || ferror(stdin))
        return 6;
    printf("Local movie stereo alignment, %llu WAV frames, %zu exposed pad, weakest %.5f, minimum lag margin %.5f\n",
           (unsigned long long)frames, bytes / sizeof pad[0], least, least_margin);
    return 0;
}

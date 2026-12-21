// Independent sample-by-sample check of the generated Mac stress pattern.
// The reference cycle is small even for a multi-hour take.
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static float tone[48000][2];
static double score[192000][2];

static void prepare_music(void) {
    // Four seconds, one beat per bass change and four subdivided notes.
    const int chords[4][5] = {{131,523,659,784,1047}, {110,988,784,659,523},
                              {87,698,1047,1319,1047}, {98,1175,988,784,587}};
    for (int n = 0; n < 192000; ++n) {
        const int *chord = chords[n / 48000];
        int beat = (n / 12000) % 4;
        double t = (n % 48000) / 48000., u = (n % 12000) / 12000.;
        double pluck = 8 * u * (1-u) * (1-u) * (1-u) * sin(2*M_PI * chord[1+beat] * (u/2));
        double low = .115 * sin(2*M_PI * chord[0] * t) * (1 - .65*t);
        for (int ch = 0; ch < 2; ++ch)
            score[n][ch] = low + (beat % 2 == ch ? .18 : .08) * pluck;
    }
}

// The independent decoder supplies interleaved 48 kHz float PCM. Measure
// phase-independent amplitude over complete cycles of both test pilots.
// Ignore the first and last 100 ms of each recording for codec overlap,
// partial blocks and padding. Never skip a quiet interval in the middle.
static int pilots(void) {
    enum { window = 2400 };
    float pcm[window][2];
    double basis[window][2][2];
    for (int i = 0; i < window; ++i) {
        for (int f = 0; f < 2; ++f) {
            double angle = 2 * M_PI * (440 << f) * i / 48000.;
            basis[i][f][0] = sin(angle);
            basis[i][f][1] = cos(angle);
        }
    }
    double pending[2][2][2] = {0};
    double weakest = 1, strongest_other = 0;
    size_t blocks = 0, bad = 0;
    while (fread(pcm, 1, sizeof pcm, stdin) == sizeof pcm) {
        double (*amps)[2] = pending[blocks % 2];
        if (blocks >= 4) {
            for (int side = 0; side < 2; ++side) {
                double own = amps[side][side], other = amps[side][1 - side];
                if (own < weakest) weakest = own;
                if (other > strongest_other) strongest_other = other;
                if (!isfinite(own) || !isfinite(other) || own < .012 || own < other * 1.5) {
                    if (bad++ < 5)
                        fprintf(stderr, "Weak pilot at %zu ms on %c (own %.5f, other %.5f)\n",
                                (blocks - 2) * 50, "LR"[side], own, other);
                }
            }
        }
        for (int side = 0; side < 2; ++side) {
            for (int f = 0; f < 2; ++f) {
                double a = 0, b = 0;
                for (int i = 0; i < window; ++i) {
                    a += pcm[i][side] * basis[i][f][0];
                    b += pcm[i][side] * basis[i][f][1];
                }
                amps[side][f] = hypot(a, b) * 2 / window;
            }
        }
        ++blocks;
    }
    if (ferror(stdin) || blocks < 5) return 7;
    printf("Pilots: %zu stereo windows of 50 ms, weakest %.5f, strongest opposite %.5f, %zu failed channels\n",
           blocks - 4, weakest, strongest_other, bad);
    return bad ? 8 : 0;
}

// Check the exact same thresholds for every possible 50 ms window
// start, not just the 20 blocks per second aligned to one decoder.
// Using absolute phase makes the rolling complex magnitude invariant
// to the window origin. Repeat eight times with different seeded noise.
static int calibrate(int sync_hz) {
    enum { window = 2400 };
    double sums[2][2][2] = {0};
    static double old[window][2][2][2];
    memset(old, 0, sizeof old);
    double minimum = INFINITY;
    unsigned failed = 0;
    uint32_t noise = 0;
    for (int n = 0; n < 192000 * 8 + window; ++n) {
        if (!(n % 1600)) noise = 1 + n / 1600;
        double t = (n % 48000) / 48000.;
        double pulse = n % 48000 < 4800 ? .36 * sin(2 * M_PI * sync_hz * t) : 0;
        for (int ch = 0; ch < 2; ++ch) {
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            float sample = pulse + .04 * sin(2 * M_PI * (440 << ch) * t);
            sample += score[n % 192000][ch];
            sample += .065 * (noise / 2147483648. - 1.);
            double amp[2];
            for (int f = 0; f < 2; ++f) {
                double a = 2 * M_PI * (440 << f) * t;
                for (int i = 0; i < 2; ++i) {
                    double *prior = &old[n % window][ch][f][i];
                    double current = sample * (i ? sin(a) : cos(a));
                    sums[ch][f][i] += current - *prior;
                    *prior = current;
                }
                amp[f] = hypot(sums[ch][f][0], sums[ch][f][1]) * 2 / window;
            }
            if (n < window - 1) continue;
            double own = amp[ch], other = amp[1 - ch];
            if (!isfinite(own) || !isfinite(other) || own < .012 || own < other * 1.5) ++failed;
            minimum = fmin(minimum, own / other);
        }
    }
    printf("Sync %d Hz, %u failed source windows, minimum pilot ratio %.4f\n", sync_hz, failed, minimum);
    return failed != 0;
}

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], "--pilots"))
        return pilots();
    int sync_hz = getenv("STUDIO_TEST_SEPARATE_SYNC") && getenv("STUDIO_TEST_MUSIC") ? 3000 : 1000;
    if (argc == 2 && !strcmp(argv[1], "--calibrate")) {
        prepare_music();
        return !calibrate(1000) || calibrate(sync_hz);
    }
    for (int i = 0; i < 48000; ++i) {
        double t = i / 48000.;
        double pulse = i < 4800 ? .36 * sin(2 * M_PI * sync_hz * t) : 0;
        for (int side = 0; side < 2; ++side)
            tone[i][side] = pulse + .04 * sin(2 * M_PI * (440 << side) * t);
    }
    int markers = getenv("STUDIO_TEST_MARKERS") != NULL;
    int music = getenv("STUDIO_TEST_MUSIC") != NULL;
    if (music) prepare_music();
    uint64_t frames = 0;
    for (int part = 1; part < argc; ++part) {
        FILE *wav = fopen(argv[part], "rb");
        uint8_t header[60], block[1600][2][3];
        if (!wav || fread(header, 1, 60, wav) != 60 || memcmp(header, "RIFF", 4) ||
            memcmp(header + 44, "SFPCM001", 8) || header[22] != 2 || header[34] != 24 ||
            header[24] != 0x80 || header[25] != 0xbb)
            return 1;
        uint32_t size;
        memcpy(&size, header + 56, 4);
        if (size % sizeof block != 0)
            return 2;
        for (size_t count = 0; count < size; count += sizeof block) {
            if (fread(block, 1, sizeof block, wav) != sizeof block)
                return 3;
            uint32_t noise = 1 + (uint32_t)(frames / 1600);
            for (int i = 0; i < 1600; ++i, ++frames) {
                for (int side = 0; side < 2; ++side) {
                    noise ^= noise << 13;
                    noise ^= noise >> 17;
                    noise ^= noise << 5;
                    float input = tone[frames % 48000][side];
                    if (markers && side == 0)
                        input += .04 * sin(2 * M_PI * (1400 + 40 * (frames / 48000 % 80)) * ((frames % 48000) / 48000.));
                    if (music) input += score[frames % 192000][side];
                    float value = input + .065 * (noise / 2147483648. - 1.);
                    int expected = (int)roundf(value * 8388608.f);
                    const uint8_t *p = block[i][side];
                    int actual = p[0] + 256 * p[1] + 65536 * (int8_t)p[2];
                    if (actual != expected) {
                        fprintf(stderr, "Mismatch at frame %llu side %d, %d vs %d\n",
                                (unsigned long long)frames, side, actual, expected);
                        return 4;
                    }
                }
            }
        }
        if (fgetc(wav) != EOF || ferror(wav) || fclose(wav))
            return 5;
    }
    printf("Verified every generated sample across %llu stereo WAV frames\n", (unsigned long long)frames);
    return frames ? 0 : 6;
}

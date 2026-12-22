#import "Studio.h"
#import <Accelerate/Accelerate.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreText/CoreText.h>
#import <math.h>
#import <stdatomic.h>
#import <string.h>

enum {
    SFLowerThirdDefaultMaxSurfaces = 8,
    SFLowerThirdHardMaxSurfaces = 16,
    SFLowerThirdMaxTitleChars = 80,
    SFLowerThirdMaxDetailChars = 120,
    SFLowerThirdBaseX = 136,
    SFLowerThirdBaseBottomMargin = 52,
    SFLowerThirdBaseMinWidth = 240,
    SFLowerThirdBaseMaxWidth = 960,
    SFLowerThirdBaseMinHeight = 48,
    SFLowerThirdBaseMaxHeight = 160
};

_Static_assert(SFLowerThirdBaseX >= 128, "Keep synthetic sync flash region clear");
_Static_assert(SFLowerThirdBaseX + SFLowerThirdBaseMaxWidth <= SFDefaultWidth,
               "Base lower-third fits horizontally");
_Static_assert(SFLowerThirdBaseBottomMargin + SFLowerThirdBaseMaxHeight <= SFDefaultHeight,
               "Base lower-third fits vertically");

static size_t clampEven(double value, size_t lo, size_t hi) {
    size_t rounded = value <= (double)lo ? lo : (size_t)ceil(value);
    if (rounded & 1)
        rounded++;
    if (rounded < lo)
        return lo;
    if (rounded > hi)
        return hi;
    return rounded;
}

static size_t roundEven(double value) {
    size_t v = value <= 2.0 ? 2 : (size_t)llround(value);
    return (v + 1) & ~(size_t)1;
}

static UTF32Char firstScalar(NSString *cluster, BOOL *valid) {
    unichar first = [cluster characterAtIndex:0];
    if (CFStringIsSurrogateHighCharacter(first)) {
        if (cluster.length >= 2) {
            unichar second = [cluster characterAtIndex:1];
            if (CFStringIsSurrogateLowCharacter(second)) {
                *valid = YES;
                return CFStringGetLongCharacterForSurrogatePair(first, second);
            }
        }
        *valid = NO;
        return 0;
    }
    if (CFStringIsSurrogateLowCharacter(first)) {
        *valid = NO;
        return 0;
    }
    *valid = YES;
    return (UTF32Char)first;
}

static NSString *normaliseText(NSString *input, NSUInteger maxClusters) {
    if (!input || !input.length || !maxClusters)
        return nil;
    NSMutableString *clean = [NSMutableString stringWithCapacity:MIN(input.length, maxClusters * 2)];
    NSCharacterSet *controls = NSCharacterSet.controlCharacterSet;
    NSCharacterSet *illegal = NSCharacterSet.illegalCharacterSet;
    NSCharacterSet *newlines = NSCharacterSet.newlineCharacterSet;
    NSCharacterSet *spaces = NSCharacterSet.whitespaceCharacterSet;
    __block NSUInteger count = 0;
    __block BOOL pendingSpace = NO;
    [input enumerateSubstringsInRange:NSMakeRange(0, input.length)
                              options:NSStringEnumerationByComposedCharacterSequences
                           usingBlock:^(NSString *cluster, NSRange range, NSRange enclosing,
                                        BOOL *stop) {
                               (void)range;
                               (void)enclosing;
                               if (!cluster.length)
                                   return;
                               BOOL ok = NO;
                               UTF32Char cp = firstScalar(cluster, &ok);
                               if (!ok)
                                   return;
                               if (cp == '\t' || cp == 0x2028 || cp == 0x2029 ||
                                   [newlines longCharacterIsMember:cp]) {
                                   if (clean.length > 0)
                                       pendingSpace = YES;
                                   return;
                               }
                               if ([controls longCharacterIsMember:cp] ||
                                   [illegal longCharacterIsMember:cp])
                                   return;
                               if ([cluster stringByTrimmingCharactersInSet:spaces].length == 0) {
                                   if (clean.length > 0)
                                       pendingSpace = YES;
                                   return;
                               }
                               if (pendingSpace) {
                                   if (count >= maxClusters) {
                                       *stop = YES;
                                       return;
                                   }
                                   [clean appendString:@" "];
                                   count++;
                                   pendingSpace = NO;
                               }
                               if (count >= maxClusters) {
                                   *stop = YES;
                                   return;
                               }
                               [clean appendString:cluster];
                               count++;
                           }];
    return clean.length ? [clean copy] : nil;
}

static CTFontRef createFont(BOOL bold, CGFloat size) CF_RETURNS_RETAINED {
    CTFontRef font = CTFontCreateUIFontForLanguage(
        bold ? kCTFontUIFontEmphasizedSystem : kCTFontUIFontSystem, size, NULL);
    if (!font)
        font = CTFontCreateWithName(bold ? CFSTR("HelveticaNeue-Medium") : CFSTR("HelveticaNeue"),
                                    size, NULL);
    return font;
}

static CTLineRef createFittedLine(NSString *text, CTFontRef font, CGColorRef color,
                                  CGFloat maxWidth) CF_RETURNS_RETAINED {
    if (!text.length || !font || !color)
        return NULL;
    NSDictionary *attrs = @{
        (__bridge NSString *)kCTFontAttributeName : (__bridge id)font,
        (__bridge NSString *)kCTForegroundColorAttributeName : (__bridge id)color
    };
    CFAttributedStringRef attrStr = CFAttributedStringCreate(
        kCFAllocatorDefault, (__bridge CFStringRef)text, (__bridge CFDictionaryRef)attrs);
    if (!attrStr)
        return NULL;
    CTLineRef line = CTLineCreateWithAttributedString(attrStr);
    CFRelease(attrStr);
    if (!line)
        return NULL;
    double width = CTLineGetTypographicBounds(line, NULL, NULL, NULL);
    if (width > maxWidth) {
        CFAttributedStringRef ellipsisAttr = CFAttributedStringCreate(
            kCFAllocatorDefault, CFSTR("\u2026"), (__bridge CFDictionaryRef)attrs);
        if (ellipsisAttr) {
            CTLineRef token = CTLineCreateWithAttributedString(ellipsisAttr);
            CFRelease(ellipsisAttr);
            if (token) {
                CTLineRef truncated =
                    CTLineCreateTruncatedLine(line, maxWidth, kCTLineTruncationEnd, token);
                CFRelease(token);
                if (truncated) {
                    CFRelease(line);
                    line = truncated;
                }
            }
        }
    }
    return line;
}

@implementation SFTitleTally {
    atomic_uint_fast64_t _word;
}

- (instancetype)init {
    if ((self = [super init]))
        atomic_init(&_word, SFTitleQueued);
    return self;
}

// One writer on the serial movie queue. Advance even for repeated states so
// the operator can distinguish a composited picture from a stalled picture.
- (void)update:(SFTitleState)state {
    uint64_t next = ([self snapshot] & ~7ULL) + 8;
    atomic_store_explicit(&_word, next | state, memory_order_relaxed);
}

- (uint64_t)snapshot {
    return atomic_load_explicit(&_word, memory_order_relaxed);
}
@end

uint64_t sf_title_snapshot(void *tally) {
    return [(__bridge SFTitleTally *)tally snapshot];
}

void sf_title_release(void *tally) {
    (void)CFBridgingRelease(tally);
}

static inline void overlayPixelUnpremul(const uint8_t *ov, uint8_t *outA, double *outR,
                                        double *outG, double *outB) {
    uint8_t a = ov[3];
    *outA = a;
    if (!a) {
        *outR = *outG = *outB = 0.0;
        return;
    }
    if (a == 255) {
        *outB = ov[0] / 255.0;
        *outG = ov[1] / 255.0;
        *outR = ov[2] / 255.0;
        return;
    }
    double inv = 1.0 / (double)a;
    *outB = MIN(1.0, (double)ov[0] * inv);
    *outG = MIN(1.0, (double)ov[1] * inv);
    *outR = MIN(1.0, (double)ov[2] * inv);
}

static inline void rgbToYCbCr(double r, double g, double b, BOOL bt2020, double *outY,
                                double *outCb, double *outCr) {
    double kr = bt2020 ? 0.2627 : 0.2126;
    double kg = bt2020 ? 0.6780 : 0.7152;
    double kb = bt2020 ? 0.0593 : 0.0722;
    double y = kr * r + kg * g + kb * b;
    *outY = y;
    *outCb = (b - y) / (2.0 * (1.0 - kb));
    *outCr = (r - y) / (2.0 * (1.0 - kr));
}

@implementation SFLowerThird {
    dispatch_source_t _pressureSource;
    atomic_bool _memoryPressure;
    CVPixelBufferPoolRef _pool;
    size_t _poolWidth, _poolHeight;
    OSType _poolFormat;
    size_t _overlayFrameWidth, _overlayFrameHeight;
    NSDictionary *_auxAttributes;
    NSString *_title, *_detail;
    NSMutableData *_overlay, *_fadeOverlay;
    NSMutableData *_yuvY8, *_yuvA8, *_yuvU420, *_yuvV420, *_yuvCA420;
    NSMutableData *_yuvU422, *_yuvV422, *_yuvCA422;
    BOOL _yuvReady, _yuvBt2020;
    CMTime _fadeStart;
    BOOL _fading;
    NSUInteger _maxSurfaces;
    BOOL _active;
    size_t _overlayX, _overlayY, _overlayWidth, _overlayHeight;
}

@synthesize active = _active;
@synthesize fading = _fading;
@synthesize maxSurfaces = _maxSurfaces;
@synthesize overlayX = _overlayX;
@synthesize overlayY = _overlayY;
@synthesize overlayWidth = _overlayWidth;
@synthesize overlayHeight = _overlayHeight;

- (instancetype)init {
    return [self initWithQueue:nil];
}

- (instancetype)initWithQueue:(dispatch_queue_t)queue {
    if (!(self = [super init]))
        return nil;
    _maxSurfaces = SFLowerThirdDefaultMaxSurfaces;
    _overlayFrameWidth = SFDefaultWidth;
    _overlayFrameHeight = SFDefaultHeight;
    [self updateAuxAttributes];
    if (queue) {
        _pressureSource = dispatch_source_create(
            DISPATCH_SOURCE_TYPE_MEMORYPRESSURE, 0,
            DISPATCH_MEMORYPRESSURE_NORMAL | DISPATCH_MEMORYPRESSURE_WARN |
                DISPATCH_MEMORYPRESSURE_CRITICAL,
            queue);
        if (_pressureSource) {
            __weak SFLowerThird *weakSelf = self;
            dispatch_source_set_event_handler(_pressureSource, ^{
                SFLowerThird *strongSelf = weakSelf;
                if (!strongSelf || !strongSelf->_pressureSource)
                    return;
                unsigned long flags = dispatch_source_get_data(strongSelf->_pressureSource);
                if (flags & (DISPATCH_MEMORYPRESSURE_WARN | DISPATCH_MEMORYPRESSURE_CRITICAL)) {
                    atomic_store(&strongSelf->_memoryPressure, true);
                    [strongSelf purgeSurfaces];
                } else if (flags & DISPATCH_MEMORYPRESSURE_NORMAL) {
                    atomic_store(&strongSelf->_memoryPressure, false);
                }
            });
            dispatch_resume(_pressureSource);
        }
    }
    return self;
}

- (void)dealloc {
    [self invalidate];
}

- (void)updateAuxAttributes {
    _auxAttributes = @{
        (__bridge NSString *)kCVPixelBufferPoolAllocationThresholdKey : @(_maxSurfaces)
    };
}

- (void)releasePool {
    if (_pool) {
        CVPixelBufferPoolFlush(_pool, kCVPixelBufferPoolFlushExcessBuffers);
        CVPixelBufferPoolRelease(_pool);
        _pool = NULL;
    }
    _poolWidth = _poolHeight = 0;
    _poolFormat = 0;
}

- (void)setMaxSurfaces:(NSUInteger)maxSurfaces {
    NSUInteger clamped = maxSurfaces < 1 ? 1
                       : maxSurfaces > SFLowerThirdHardMaxSurfaces ? SFLowerThirdHardMaxSurfaces
                                                                   : maxSurfaces;
    if (clamped == _maxSurfaces)
        return;
    _maxSurfaces = clamped;
    [self updateAuxAttributes];
    [self releasePool];
}

- (void)setSimulateMemoryPressure:(BOOL)simulateMemoryPressure {
    _simulateMemoryPressure = simulateMemoryPressure;
    if (simulateMemoryPressure)
        [self purgeSurfaces];
}

- (void)purgeSurfaces {
    _fadeOverlay = nil;
    _overlay = nil;
    _yuvY8 = _yuvA8 = _yuvU420 = _yuvV420 = _yuvCA420 = nil;
    _yuvU422 = _yuvV422 = _yuvCA422 = nil;
    _yuvReady = NO;
    _overlayX = _overlayY = _overlayWidth = _overlayHeight = 0;
    [self releasePool];
}

- (void)clear {
    _fading = NO;
    _active = NO;
    _title = nil;
    _detail = nil;
    [self purgeSurfaces];
}

- (void)invalidate {
    if (_pressureSource) {
        dispatch_source_cancel(_pressureSource);
        _pressureSource = nil;
    }
    [self clear];
}

- (BOOL)ensurePoolForWidth:(size_t)width height:(size_t)height format:(OSType)format {
    if (_pool && _poolWidth == width && _poolHeight == height && _poolFormat == format)
        return YES;
    [self releasePool];
    NSDictionary *poolAttrs = @{
        (__bridge NSString *)kCVPixelBufferPoolMinimumBufferCountKey : @0,
        (__bridge NSString *)kCVPixelBufferPoolMaximumBufferAgeKey : @2.0
    };
    NSDictionary *pixelAttrs = @{
        (NSString *)kCVPixelBufferPixelFormatTypeKey : @(format),
        (NSString *)kCVPixelBufferWidthKey : @(width),
        (NSString *)kCVPixelBufferHeightKey : @(height),
        (NSString *)kCVPixelBufferIOSurfacePropertiesKey : @{}
    };
    CVReturn status = CVPixelBufferPoolCreate(kCFAllocatorDefault,
                                              (__bridge CFDictionaryRef)poolAttrs,
                                              (__bridge CFDictionaryRef)pixelAttrs, &_pool);
    if (status == kCVReturnSuccess && _pool != NULL) {
        _poolWidth = width;
        _poolHeight = height;
        _poolFormat = format;
        return YES;
    }
    return NO;
}

- (BOOL)renderOverlayForWidth:(size_t)frameWidth height:(size_t)frameHeight {
    if (!_active || !_title.length || frameWidth < 640 || frameHeight < 360)
        return NO;
    CGColorSpaceRef cs = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    if (!cs)
        cs = CGColorSpaceCreateDeviceRGB();
    if (!cs)
        return NO;

    const double scale = (double)frameHeight / 720.0;
    const CGFloat titleRGBA[4] = {0.969, 0.976, 0.988, 0.98};
    const CGFloat detailRGBA[4] = {0.804, 0.839, 0.894, 0.92};
    const CGFloat panelRGBA[4] = {0.071, 0.086, 0.122, 0.84};
    const CGFloat borderRGBA[4] = {1.0, 1.0, 1.0, 0.14};
    const CGFloat accentRGBA[4] = {0.902, 0.722, 0.361, 0.95};

    CGColorRef titleColor = CGColorCreate(cs, titleRGBA);
    CGColorRef detailColor = CGColorCreate(cs, detailRGBA);
    CTFontRef titleFont = createFont(YES, 26.0 * scale);
    CTFontRef detailFont = _detail.length ? createFont(NO, 18.0 * scale) : NULL;

    size_t cardX = roundEven((double)SFLowerThirdBaseX * ((double)frameWidth / 1280.0));
    size_t bottomMargin = roundEven((double)SFLowerThirdBaseBottomMargin * scale);
    size_t minW = clampEven((double)SFLowerThirdBaseMinWidth * scale, 120, frameWidth - cardX);
    size_t maxW = clampEven((double)SFLowerThirdBaseMaxWidth * scale, minW, frameWidth - cardX);
    size_t minH = clampEven((double)SFLowerThirdBaseMinHeight * scale, 24, frameHeight - bottomMargin);
    size_t maxH = clampEven((double)SFLowerThirdBaseMaxHeight * scale, minH, frameHeight - bottomMargin);

    const CGFloat textLeftPad = 32.0 * scale;
    const CGFloat textRightPad = 24.0 * scale;
    const CGFloat maxTextWidth = (CGFloat)maxW - textLeftPad - textRightPad;

    CTLineRef titleLine = createFittedLine(_title, titleFont, titleColor, maxTextWidth);
    CTLineRef detailLine =
        _detail.length ? createFittedLine(_detail, detailFont, detailColor, maxTextWidth) : NULL;

    BOOL ok = NO;
    if (titleLine) {
        CGFloat titleAscent = 0, titleDescent = 0, titleLeading = 0;
        double titleWidth =
            CTLineGetTypographicBounds(titleLine, &titleAscent, &titleDescent, &titleLeading);
        CGFloat titleHeight = ceil(titleAscent + titleDescent);

        CGFloat detailAscent = 0, detailDescent = 0, detailLeading = 0;
        double detailWidth = 0;
        CGFloat detailHeight = 0;
        if (detailLine) {
            detailWidth =
                CTLineGetTypographicBounds(detailLine, &detailAscent, &detailDescent, &detailLeading);
            detailHeight = ceil(detailAscent + detailDescent);
        }

        const CGFloat topPad = 14.0 * scale;
        const CGFloat bottomPad = 14.0 * scale;
        const CGFloat lineGap = 6.0 * scale;
        double rawW = textLeftPad + ceil(MAX(titleWidth, detailWidth)) + textRightPad;
        double rawH = detailLine ? (topPad + titleHeight + lineGap + detailHeight + bottomPad)
                                 : (topPad + titleHeight + bottomPad);

        size_t cardW = clampEven(rawW, minW, maxW);
        size_t cardH = clampEven(rawH, minH, maxH);
        size_t cardY = (frameHeight - bottomMargin - cardH) & ~(size_t)1;

        NSMutableData *bitmap = [NSMutableData dataWithLength:cardW * cardH * 4];
        if (bitmap && cardX + cardW <= frameWidth && cardY + cardH <= frameHeight) {
            CGBitmapInfo bitmapInfo = kCGBitmapByteOrder32Little | kCGImageAlphaPremultipliedFirst;
            CGContextRef ctx = CGBitmapContextCreate(bitmap.mutableBytes, cardW, cardH, 8,
                                                     cardW * 4, cs, bitmapInfo);
            if (ctx) {
                CGContextSetAllowsAntialiasing(ctx, true);
                CGContextSetShouldAntialias(ctx, true);
                CGContextSetAllowsFontSmoothing(ctx, false);
                CGContextSetShouldSmoothFonts(ctx, false);
                CGContextSetTextMatrix(ctx, CGAffineTransformIdentity);
                CGContextSetFillColorSpace(ctx, cs);
                CGContextSetStrokeColorSpace(ctx, cs);

                CGFloat corner = 8.0 * scale;
                CGRect panelRect = CGRectMake(0.5 * scale, 0.5 * scale,
                                              (CGFloat)cardW - scale, (CGFloat)cardH - scale);
                CGPathRef panelPath = CGPathCreateWithRoundedRect(panelRect, corner, corner, NULL);
                if (panelPath) {
                    CGContextAddPath(ctx, panelPath);
                    CGContextSetFillColor(ctx, panelRGBA);
                    CGContextFillPath(ctx);

                    CGContextAddPath(ctx, panelPath);
                    CGContextSetLineWidth(ctx, MAX(1.0, scale));
                    CGContextSetStrokeColor(ctx, borderRGBA);
                    CGContextStrokePath(ctx);
                    CGPathRelease(panelPath);
                }

                CGRect accentRect = CGRectMake(14.0 * scale, 12.0 * scale,
                                               4.0 * scale, (CGFloat)cardH - 24.0 * scale);
                CGPathRef accentPath =
                    CGPathCreateWithRoundedRect(accentRect, 2.0 * scale, 2.0 * scale, NULL);
                if (accentPath) {
                    CGContextAddPath(ctx, accentPath);
                    CGContextSetFillColor(ctx, accentRGBA);
                    CGContextFillPath(ctx);
                    CGPathRelease(accentPath);
                }

                if (detailLine) {
                    CGFloat blockHeight = titleHeight + lineGap + detailHeight;
                    CGFloat blockBottom = floor(((CGFloat)cardH - blockHeight) * 0.5);
                    CGFloat detailBaseline = blockBottom + detailDescent;
                    CGFloat titleBaseline = blockBottom + detailHeight + lineGap + titleDescent;

                    CGContextSetTextPosition(ctx, textLeftPad, titleBaseline);
                    CTLineDraw(titleLine, ctx);
                    CGContextSetTextPosition(ctx, textLeftPad, detailBaseline);
                    CTLineDraw(detailLine, ctx);
                } else {
                    CGFloat blockBottom = floor(((CGFloat)cardH - titleHeight) * 0.5);
                    CGFloat titleBaseline = blockBottom + titleDescent;
                    CGContextSetTextPosition(ctx, textLeftPad, titleBaseline);
                    CTLineDraw(titleLine, ctx);
                }

                CGContextRelease(ctx);
                _overlay = bitmap;
                _fadeOverlay = nil;
                _yuvY8 = _yuvA8 = _yuvU420 = _yuvV420 = _yuvCA420 = nil;
                _yuvU422 = _yuvV422 = _yuvCA422 = nil;
                _yuvReady = NO;
                _overlayFrameWidth = frameWidth;
                _overlayFrameHeight = frameHeight;
                _overlayX = cardX;
                _overlayY = cardY;
                _overlayWidth = cardW;
                _overlayHeight = cardH;
                ok = YES;
            }
        }
    }

    if (detailLine)
        CFRelease(detailLine);
    if (titleLine)
        CFRelease(titleLine);
    if (detailFont)
        CFRelease(detailFont);
    if (titleFont)
        CFRelease(titleFont);
    if (detailColor)
        CFRelease(detailColor);
    if (titleColor)
        CFRelease(titleColor);
    CFRelease(cs);
    return ok;
}

- (void)setTitle:(NSString *)title detail:(NSString *)detail {
    [self setTitle:title detail:detail fade:NO];
}

- (void)setTitle:(NSString *)title detail:(NSString *)detail fade:(BOOL)fade {
    _fading = fade;
    _fadeStart = kCMTimeInvalid;
    _fadeOverlay = nil;
    NSString *normTitle = normaliseText(title, SFLowerThirdMaxTitleChars);
    if (!normTitle) {
        [self clear];
        return;
    }
    NSString *normDetail = normaliseText(detail, SFLowerThirdMaxDetailChars);
    BOOL sameTitle = _active && [_title isEqualToString:normTitle];
    BOOL sameDetail = (!_detail && !normDetail) || [_detail isEqualToString:normDetail];
    if (sameTitle && sameDetail)
        return;
    _title = normTitle;
    _detail = normDetail;
    _active = YES;
    _overlay = nil;
    _yuvY8 = _yuvA8 = _yuvU420 = _yuvV420 = _yuvCA420 = nil;
    _yuvU422 = _yuvV422 = _yuvCA422 = nil;
    _yuvReady = NO;
    _overlayX = _overlayY = _overlayWidth = _overlayHeight = 0;
    if (!_simulateMemoryPressure && !atomic_load(&_memoryPressure))
        [self renderOverlayForWidth:_overlayFrameWidth ?: SFDefaultWidth
                             height:_overlayFrameHeight ?: SFDefaultHeight];
}

- (uint32_t)fadeLevelAt:(CMTime)pts {
    if (!_fading)
        return 256;
    if (!CMTIME_IS_NUMERIC(_fadeStart))
        _fadeStart = pts;
    double elapsed = CMTimeGetSeconds(CMTimeSubtract(pts, _fadeStart));
    if (!isfinite(elapsed) || elapsed < 0 || elapsed >= 0.2) {
        _fading = NO;
        _fadeOverlay = nil;
        return 256;
    }
    return (uint32_t)lround(elapsed * 256.0 / 0.2);
}

- (const void *)overlayAt:(CMTime)pts {
    uint32_t level = [self fadeLevelAt:pts];
    if (level >= 256)
        return _overlay.bytes;
    size_t count = _overlay.length;
    if (!_fadeOverlay || _fadeOverlay.length != count)
        _fadeOverlay = [NSMutableData dataWithLength:count];
    if (_fadeOverlay.length != count)
        return NULL;
    const uint8_t *source = _overlay.bytes;
    uint8_t *dest = _fadeOverlay.mutableBytes;
    for (size_t i = 0; i < count; ++i)
        dest[i] = (uint8_t)((source[i] * level + 128) >> 8);
    return dest;
}

- (BOOL)ensureYUVOverlay:(BOOL)bt2020 {
    if (_yuvReady && _yuvBt2020 == bt2020 && _yuvY8 && _yuvA8 && _yuvU420 && _yuvV420 &&
        _yuvCA420 && _yuvU422 && _yuvV422 && _yuvCA422)
        return YES;
    if (!_overlay || !_overlayWidth || !_overlayHeight)
        return NO;
    size_t w = _overlayWidth;
    size_t h = _overlayHeight;
    size_t pixels = w * h;
    size_t c420 = (w / 2) * (h / 2);
    size_t c422 = (w / 2) * h;
    _yuvY8 = [NSMutableData dataWithLength:pixels];
    _yuvA8 = [NSMutableData dataWithLength:pixels];
    _yuvU420 = [NSMutableData dataWithLength:c420];
    _yuvV420 = [NSMutableData dataWithLength:c420];
    _yuvCA420 = [NSMutableData dataWithLength:c420];
    _yuvU422 = [NSMutableData dataWithLength:c422];
    _yuvV422 = [NSMutableData dataWithLength:c422];
    _yuvCA422 = [NSMutableData dataWithLength:c422];
    if (!_yuvY8 || !_yuvA8 || !_yuvU420 || !_yuvV420 || !_yuvCA420 || !_yuvU422 || !_yuvV422 ||
        !_yuvCA422)
        return NO;

    const uint8_t *ov = _overlay.bytes;
    uint8_t *y8 = _yuvY8.mutableBytes;
    uint8_t *a8 = _yuvA8.mutableBytes;
    uint8_t *u420 = _yuvU420.mutableBytes;
    uint8_t *v420 = _yuvV420.mutableBytes;
    uint8_t *ca420 = _yuvCA420.mutableBytes;
    uint8_t *u422 = _yuvU422.mutableBytes;
    uint8_t *v422 = _yuvV422.mutableBytes;
    uint8_t *ca422 = _yuvCA422.mutableBytes;

    NSMutableData *cbFullData = [NSMutableData dataWithLength:pixels * sizeof(float)];
    NSMutableData *crFullData = [NSMutableData dataWithLength:pixels * sizeof(float)];
    if (!cbFullData || !crFullData)
        return NO;
    float *cbFull = cbFullData.mutableBytes;
    float *crFull = crFullData.mutableBytes;

    for (size_t i = 0; i < pixels; ++i) {
        uint8_t a = 0;
        double r = 0, g = 0, b = 0, y = 0, cb = 0, cr = 0;
        overlayPixelUnpremul(ov + i * 4, &a, &r, &g, &b);
        a8[i] = a;
        if (!a) {
            y8[i] = 16;
            cbFull[i] = 0.0f;
            crFull[i] = 0.0f;
            continue;
        }
        rgbToYCbCr(r, g, b, bt2020, &y, &cb, &cr);
        int32_t yi = (int32_t)llround(16.0 + 219.0 * y);
        y8[i] = (uint8_t)(yi < 16 ? 16 : (yi > 235 ? 235 : yi));
        cbFull[i] = (float)cb;
        crFull[i] = (float)cr;
    }

    for (size_t oy = 0; oy < h; oy += 2) {
        for (size_t ox = 0; ox < w; ox += 2) {
            size_t idx[4] = {oy * w + ox, oy * w + ox + 1, (oy + 1) * w + ox,
                             (oy + 1) * w + ox + 1};
            uint32_t aSum = a8[idx[0]] + a8[idx[1]] + a8[idx[2]] + a8[idx[3]];
            size_t ci = (oy / 2) * (w / 2) + (ox / 2);
            if (!aSum) {
                ca420[ci] = 0;
                u420[ci] = 128;
                v420[ci] = 128;
            } else {
                double cbAcc = 0.0, crAcc = 0.0;
                for (int k = 0; k < 4; ++k) {
                    cbAcc += (double)cbFull[idx[k]] * (double)a8[idx[k]];
                    crAcc += (double)crFull[idx[k]] * (double)a8[idx[k]];
                }
                int32_t cb8 = (int32_t)llround(128.0 + 224.0 * (cbAcc / (double)aSum));
                int32_t cr8 = (int32_t)llround(128.0 + 224.0 * (crAcc / (double)aSum));
                ca420[ci] = (uint8_t)((aSum + 2) / 4);
                u420[ci] = (uint8_t)(cb8 < 16 ? 16 : (cb8 > 240 ? 240 : cb8));
                v420[ci] = (uint8_t)(cr8 < 16 ? 16 : (cr8 > 240 ? 240 : cr8));
            }
        }
    }

    for (size_t oy = 0; oy < h; ++oy) {
        for (size_t ox = 0; ox < w; ox += 2) {
            size_t i0 = oy * w + ox;
            size_t i1 = i0 + 1;
            uint32_t aSum = a8[i0] + a8[i1];
            size_t ci = oy * (w / 2) + (ox / 2);
            if (!aSum) {
                ca422[ci] = 0;
                u422[ci] = 128;
                v422[ci] = 128;
            } else {
                double cbAcc = (double)cbFull[i0] * a8[i0] + (double)cbFull[i1] * a8[i1];
                double crAcc = (double)crFull[i0] * a8[i0] + (double)crFull[i1] * a8[i1];
                int32_t cb8 = (int32_t)llround(128.0 + 224.0 * (cbAcc / (double)aSum));
                int32_t cr8 = (int32_t)llround(128.0 + 224.0 * (crAcc / (double)aSum));
                ca422[ci] = (uint8_t)((aSum + 1) / 2);
                u422[ci] = (uint8_t)(cb8 < 16 ? 16 : (cb8 > 240 ? 240 : cb8));
                v422[ci] = (uint8_t)(cr8 < 16 ? 16 : (cr8 > 240 ? 240 : cr8));
            }
        }
    }
    _yuvBt2020 = bt2020;
    _yuvReady = YES;
    return YES;
}

- (CVPixelBufferRef)composite:(CVPixelBufferRef)pixel {
    return [self composite:pixel at:kCMTimeInvalid];
}

static BOOL copyPlane(const uint8_t *src, size_t srcStride, uint8_t *dst, size_t dstStride,
                      size_t rowBytes, size_t height) {
    if (!src || !dst || srcStride < rowBytes || dstStride < rowBytes)
        return NO;
    if (srcStride == dstStride && height > 0) {
        memcpy(dst, src, (height - 1) * srcStride + rowBytes);
    } else {
        for (size_t y = 0; y < height; ++y)
            memcpy(dst + y * dstStride, src + y * srcStride, rowBytes);
    }
    return YES;
}

- (BOOL)blendBGRA:(CVPixelBufferRef)pixel onto:(CVPixelBufferRef)out
          overlay:(const uint8_t *)overlay width:(size_t)width height:(size_t)height {
    const uint8_t *srcBase = CVPixelBufferGetBaseAddress(pixel);
    uint8_t *dstBase = CVPixelBufferGetBaseAddress(out);
    size_t srcStride = CVPixelBufferGetBytesPerRow(pixel);
    size_t dstStride = CVPixelBufferGetBytesPerRow(out);
    const size_t rowBytes = width * 4;
    if (!copyPlane(srcBase, srcStride, dstBase, dstStride, rowBytes, height))
        return NO;
    vImage_Buffer top = {
        .data = (void *)overlay,
        .height = (vImagePixelCount)_overlayHeight,
        .width = (vImagePixelCount)_overlayWidth,
        .rowBytes = _overlayWidth * 4
    };
    vImage_Buffer bottom = {
        .data = (void *)(srcBase + _overlayY * srcStride + _overlayX * 4),
        .height = (vImagePixelCount)_overlayHeight,
        .width = (vImagePixelCount)_overlayWidth,
        .rowBytes = srcStride
    };
    vImage_Buffer dest = {
        .data = dstBase + _overlayY * dstStride + _overlayX * 4,
        .height = (vImagePixelCount)_overlayHeight,
        .width = (vImagePixelCount)_overlayWidth,
        .rowBytes = dstStride
    };
    return vImagePremultipliedAlphaBlend_BGRA8888(&top, &bottom, &dest, kvImageNoFlags) ==
           kvImageNoError;
}

- (BOOL)blendNV12:(CVPixelBufferRef)pixel onto:(CVPixelBufferRef)out
        fadeLevel:(uint32_t)fadeLevel width:(size_t)width height:(size_t)height {
    const uint8_t *srcY = CVPixelBufferGetBaseAddressOfPlane(pixel, 0);
    const uint8_t *srcUV = CVPixelBufferGetBaseAddressOfPlane(pixel, 1);
    uint8_t *dstY = CVPixelBufferGetBaseAddressOfPlane(out, 0);
    uint8_t *dstUV = CVPixelBufferGetBaseAddressOfPlane(out, 1);
    size_t srcYStride = CVPixelBufferGetBytesPerRowOfPlane(pixel, 0);
    size_t dstYStride = CVPixelBufferGetBytesPerRowOfPlane(out, 0);
    size_t srcUVStride = CVPixelBufferGetBytesPerRowOfPlane(pixel, 1);
    size_t dstUVStride = CVPixelBufferGetBytesPerRowOfPlane(out, 1);
    if (!copyPlane(srcY, srcYStride, dstY, dstYStride, width, height) ||
        !copyPlane(srcUV, srcUVStride, dstUV, dstUVStride, width, height / 2))
        return NO;

    const uint8_t *ovY = _yuvY8.bytes;
    const uint8_t *ovA = _yuvA8.bytes;
    const uint8_t *ovU = _yuvU420.bytes;
    const uint8_t *ovV = _yuvV420.bytes;
    const uint8_t *ovCA = _yuvCA420.bytes;
    const size_t w = _overlayWidth;
    const size_t h = _overlayHeight;

    for (size_t oy = 0; oy < h; ++oy) {
        uint8_t *dstRow = dstY + (_overlayY + oy) * dstYStride + _overlayX;
        const uint8_t *ySrc = ovY + oy * w;
        const uint8_t *aSrc = ovA + oy * w;
        for (size_t ox = 0; ox < w; ++ox) {
            uint32_t a = aSrc[ox];
            if (!a)
                continue;
            if (fadeLevel < 256)
                a = (a * fadeLevel + 128) >> 8;
            if (a >= 255)
                dstRow[ox] = ySrc[ox];
            else if (a)
                dstRow[ox] = (uint8_t)(((255 - a) * (uint32_t)dstRow[ox] + a * (uint32_t)ySrc[ox] + 127) / 255);
        }
    }

    size_t cw = w / 2;
    size_t ch = h / 2;
    size_t uvBaseY = _overlayY / 2;
    for (size_t cy = 0; cy < ch; ++cy) {
        uint8_t *uvRow = dstUV + (uvBaseY + cy) * dstUVStride + _overlayX;
        const uint8_t *uSrc = ovU + cy * cw;
        const uint8_t *vSrc = ovV + cy * cw;
        const uint8_t *aSrc = ovCA + cy * cw;
        for (size_t cx = 0; cx < cw; ++cx) {
            uint32_t a = aSrc[cx];
            if (!a)
                continue;
            if (fadeLevel < 256)
                a = (a * fadeLevel + 128) >> 8;
            if (a >= 255) {
                uvRow[cx * 2] = uSrc[cx];
                uvRow[cx * 2 + 1] = vSrc[cx];
            } else if (a) {
                uvRow[cx * 2] = (uint8_t)(((255 - a) * (uint32_t)uvRow[cx * 2] + a * (uint32_t)uSrc[cx] + 127) / 255);
                uvRow[cx * 2 + 1] = (uint8_t)(((255 - a) * (uint32_t)uvRow[cx * 2 + 1] + a * (uint32_t)vSrc[cx] + 127) / 255);
            }
        }
    }
    return YES;
}

- (BOOL)blendP010:(CVPixelBufferRef)pixel onto:(CVPixelBufferRef)out
        fadeLevel:(uint32_t)fadeLevel width:(size_t)width height:(size_t)height {
    const uint8_t *srcY = CVPixelBufferGetBaseAddressOfPlane(pixel, 0);
    const uint8_t *srcUV = CVPixelBufferGetBaseAddressOfPlane(pixel, 1);
    uint8_t *dstY = CVPixelBufferGetBaseAddressOfPlane(out, 0);
    uint8_t *dstUV = CVPixelBufferGetBaseAddressOfPlane(out, 1);
    size_t srcYStride = CVPixelBufferGetBytesPerRowOfPlane(pixel, 0);
    size_t dstYStride = CVPixelBufferGetBytesPerRowOfPlane(out, 0);
    size_t srcUVStride = CVPixelBufferGetBytesPerRowOfPlane(pixel, 1);
    size_t dstUVStride = CVPixelBufferGetBytesPerRowOfPlane(out, 1);
    if (!copyPlane(srcY, srcYStride, dstY, dstYStride, width * 2, height) ||
        !copyPlane(srcUV, srcUVStride, dstUV, dstUVStride, width * 2, height / 2))
        return NO;

    const uint8_t *ovY = _yuvY8.bytes;
    const uint8_t *ovA = _yuvA8.bytes;
    const uint8_t *ovU = _yuvU420.bytes;
    const uint8_t *ovV = _yuvV420.bytes;
    const uint8_t *ovCA = _yuvCA420.bytes;
    const size_t w = _overlayWidth;
    const size_t h = _overlayHeight;

    for (size_t oy = 0; oy < h; ++oy) {
        uint16_t *dstRow = (uint16_t *)(dstY + (_overlayY + oy) * dstYStride) + _overlayX;
        const uint8_t *ySrc = ovY + oy * w;
        const uint8_t *aSrc = ovA + oy * w;
        for (size_t ox = 0; ox < w; ++ox) {
            uint32_t a = aSrc[ox];
            if (!a)
                continue;
            if (fadeLevel < 256)
                a = (a * fadeLevel + 128) >> 8;
            if (!a)
                continue;
            uint32_t fg10 = (uint32_t)ySrc[ox] << 2;
            uint32_t blended10 = (a >= 255)
                                     ? fg10
                                     : (((255 - a) * (uint32_t)(dstRow[ox] >> 6) + a * fg10 + 127) / 255);
            dstRow[ox] = (uint16_t)(blended10 << 6);
        }
    }

    size_t cw = w / 2;
    size_t ch = h / 2;
    size_t uvBaseY = _overlayY / 2;
    for (size_t cy = 0; cy < ch; ++cy) {
        uint16_t *uvRow = (uint16_t *)(dstUV + (uvBaseY + cy) * dstUVStride) + _overlayX;
        const uint8_t *uSrc = ovU + cy * cw;
        const uint8_t *vSrc = ovV + cy * cw;
        const uint8_t *aSrc = ovCA + cy * cw;
        for (size_t cx = 0; cx < cw; ++cx) {
            uint32_t a = aSrc[cx];
            if (!a)
                continue;
            if (fadeLevel < 256)
                a = (a * fadeLevel + 128) >> 8;
            if (!a)
                continue;
            uint32_t u10 = (uint32_t)uSrc[cx] << 2;
            uint32_t v10 = (uint32_t)vSrc[cx] << 2;
            uint32_t du = uvRow[cx * 2] >> 6;
            uint32_t dv = uvRow[cx * 2 + 1] >> 6;
            uvRow[cx * 2] = (uint16_t)((a >= 255 ? u10 : (((255 - a) * du + a * u10 + 127) / 255)) << 6);
            uvRow[cx * 2 + 1] = (uint16_t)((a >= 255 ? v10 : (((255 - a) * dv + a * v10 + 127) / 255)) << 6);
        }
    }
    return YES;
}

- (BOOL)blend422:(CVPixelBufferRef)pixel onto:(CVPixelBufferRef)out
       fadeLevel:(uint32_t)fadeLevel width:(size_t)width height:(size_t)height
            uyvy:(BOOL)uyvy {
    const uint8_t *src = CVPixelBufferGetBaseAddress(pixel);
    uint8_t *dst = CVPixelBufferGetBaseAddress(out);
    size_t srcStride = CVPixelBufferGetBytesPerRow(pixel);
    size_t dstStride = CVPixelBufferGetBytesPerRow(out);
    if (!copyPlane(src, srcStride, dst, dstStride, width * 2, height))
        return NO;

    const uint8_t *ovY = _yuvY8.bytes;
    const uint8_t *ovA = _yuvA8.bytes;
    const uint8_t *ovU = _yuvU422.bytes;
    const uint8_t *ovV = _yuvV422.bytes;
    const uint8_t *ovCA = _yuvCA422.bytes;
    const size_t w = _overlayWidth;
    const size_t h = _overlayHeight;
    const size_t cw = w / 2;

    for (size_t oy = 0; oy < h; ++oy) {
        uint8_t *row = dst + (_overlayY + oy) * dstStride + _overlayX * 2;
        const uint8_t *ySrc = ovY + oy * w;
        const uint8_t *aSrc = ovA + oy * w;
        const uint8_t *uSrc = ovU + oy * cw;
        const uint8_t *vSrc = ovV + oy * cw;
        const uint8_t *caSrc = ovCA + oy * cw;
        for (size_t cx = 0; cx < cw; ++cx) {
            uint32_t ca = caSrc[cx];
            if (!ca)
                continue;
            uint32_t a0 = aSrc[cx * 2];
            uint32_t a1 = aSrc[cx * 2 + 1];
            if (fadeLevel < 256) {
                a0 = (a0 * fadeLevel + 128) >> 8;
                a1 = (a1 * fadeLevel + 128) >> 8;
                ca = (ca * fadeLevel + 128) >> 8;
            }
            uint8_t *cell = row + cx * 4;
            uint8_t *y0Ptr = uyvy ? &cell[1] : &cell[0];
            uint8_t *uPtr = uyvy ? &cell[0] : &cell[1];
            uint8_t *y1Ptr = uyvy ? &cell[3] : &cell[2];
            uint8_t *vPtr = uyvy ? &cell[2] : &cell[3];
            if (a0)
                *y0Ptr = (uint8_t)(a0 >= 255 ? ySrc[cx * 2] : (((255 - a0) * (uint32_t)(*y0Ptr) + a0 * (uint32_t)ySrc[cx * 2] + 127) / 255));
            if (a1)
                *y1Ptr = (uint8_t)(a1 >= 255 ? ySrc[cx * 2 + 1] : (((255 - a1) * (uint32_t)(*y1Ptr) + a1 * (uint32_t)ySrc[cx * 2 + 1] + 127) / 255));
            if (ca) {
                *uPtr = (uint8_t)(ca >= 255 ? uSrc[cx] : (((255 - ca) * (uint32_t)(*uPtr) + ca * (uint32_t)uSrc[cx] + 127) / 255));
                *vPtr = (uint8_t)(ca >= 255 ? vSrc[cx] : (((255 - ca) * (uint32_t)(*vPtr) + ca * (uint32_t)vSrc[cx] + 127) / 255));
            }
        }
    }
    return YES;
}

- (CVPixelBufferRef)composite:(CVPixelBufferRef)pixel at:(CMTime)pts {
    if (!pixel || !_active || _simulateMemoryPressure || atomic_load(&_memoryPressure))
        return NULL;
    size_t width = CVPixelBufferGetWidth(pixel);
    size_t height = CVPixelBufferGetHeight(pixel);
    OSType format = CVPixelBufferGetPixelFormatType(pixel);
    if (width < 640 || width > 7680 || height < 360 || height > 4320 || (width & 1) || (height & 1))
        return NULL;
    if (!SFIsSupportedCVPixelFormat(format))
        return NULL;
    if (!_overlay || _overlayFrameWidth != width || _overlayFrameHeight != height) {
        if (![self renderOverlayForWidth:width height:height])
            return NULL;
    }
    if (!_overlayWidth || !_overlayHeight || _overlayX + _overlayWidth > width ||
        _overlayY + _overlayHeight > height)
        return NULL;
    if (![self ensurePoolForWidth:width height:height format:format])
        return NULL;

    uint32_t colour = SFDetectColourSpace(pixel);
    BOOL bt2020 = (colour != SFColourRec709);
    BOOL isBgra = (format == kCVPixelFormatType_32BGRA && !CVPixelBufferIsPlanar(pixel));
    const void *overlay = NULL;
    uint32_t fadeLevel = 256;
    if (isBgra) {
        overlay = [self overlayAt:pts];
        if (!overlay)
            return NULL;
    } else {
        if (![self ensureYUVOverlay:bt2020])
            return NULL;
        fadeLevel = [self fadeLevelAt:pts];
    }

    CVPixelBufferRef out = NULL;
    CVReturn status = CVPixelBufferPoolCreatePixelBufferWithAuxAttributes(
        kCFAllocatorDefault, _pool, (__bridge CFDictionaryRef)_auxAttributes, &out);
    if (status != kCVReturnSuccess || !out)
        return NULL;

    CVBufferPropagateAttachments(pixel, out);

    BOOL ok = NO;
    if (!CVPixelBufferLockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly)) {
        if (!CVPixelBufferLockBaseAddress(out, 0)) {
            if (isBgra) {
                ok = [self blendBGRA:pixel onto:out overlay:overlay width:width height:height];
            } else if (format == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange ||
                       format == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange) {
                ok = [self blendNV12:pixel onto:out fadeLevel:fadeLevel width:width height:height];
            } else if (format == kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange ||
                       format == kCVPixelFormatType_420YpCbCr10BiPlanarFullRange) {
                ok = [self blendP010:pixel onto:out fadeLevel:fadeLevel width:width height:height];
            } else if (format == kCVPixelFormatType_422YpCbCr8_yuvs ||
                       format == kCVPixelFormatType_422YpCbCr8) {
                ok = [self blend422:pixel onto:out fadeLevel:fadeLevel width:width height:height
                               uyvy:(format == kCVPixelFormatType_422YpCbCr8)];
            }
            CVPixelBufferUnlockBaseAddress(out, 0);
        }
        CVPixelBufferUnlockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly);
    }
    if (!ok) {
        CVPixelBufferRelease(out);
        return NULL;
    }
    return out;
}
@end

static NSMutableData *snapshotPixels(CVPixelBufferRef pixel) {
    if (!pixel || CVPixelBufferLockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly))
        return nil;
    size_t w = CVPixelBufferGetWidth(pixel);
    size_t h = CVPixelBufferGetHeight(pixel);
    const size_t rowBytes = w * 4;
    NSMutableData *copy = [NSMutableData dataWithLength:rowBytes * h];
    const uint8_t *base = CVPixelBufferGetBaseAddress(pixel);
    size_t stride = CVPixelBufferGetBytesPerRow(pixel);
    if (!copy || !base || stride < rowBytes) {
        CVPixelBufferUnlockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly);
        return nil;
    }
    uint8_t *dst = copy.mutableBytes;
    for (size_t y = 0; y < h; ++y)
        memcpy(dst + y * rowBytes, base + y * stride, rowBytes);
    CVPixelBufferUnlockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly);
    return copy;
}

static BOOL pixelsEqualData(CVPixelBufferRef pixel, NSData *expected) {
    if (!pixel || !expected)
        return NO;
    size_t w = CVPixelBufferGetWidth(pixel);
    size_t h = CVPixelBufferGetHeight(pixel);
    if (expected.length != w * h * 4)
        return NO;
    if (CVPixelBufferLockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly))
        return NO;
    const size_t rowBytes = w * 4;
    const uint8_t *base = CVPixelBufferGetBaseAddress(pixel);
    const uint8_t *ref = expected.bytes;
    size_t stride = CVPixelBufferGetBytesPerRow(pixel);
    BOOL match = base != NULL && stride >= rowBytes;
    for (size_t y = 0; match && y < h; ++y) {
        if (memcmp(base + y * stride, ref + y * rowBytes, rowBytes) != 0)
            match = NO;
    }
    CVPixelBufferUnlockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly);
    return match;
}

static BOOL checkCompositedRegion(CVPixelBufferRef output, NSData *baseline, size_t ox, size_t oy,
                                  size_t ow, size_t oh) {
    if (!output || !baseline || CVPixelBufferLockBaseAddress(output, kCVPixelBufferLock_ReadOnly))
        return NO;
    size_t w = CVPixelBufferGetWidth(output);
    size_t h = CVPixelBufferGetHeight(output);
    const size_t rowBytes = w * 4;
    const uint8_t *base = CVPixelBufferGetBaseAddress(output);
    const uint8_t *ref = baseline.bytes;
    size_t stride = CVPixelBufferGetBytesPerRow(output);
    if (!base || stride < rowBytes) {
        CVPixelBufferUnlockBaseAddress(output, kCVPixelBufferLock_ReadOnly);
        return NO;
    }
    BOOL outsideClean = YES;
    size_t changedInside = 0;
    size_t brightTextPixels = 0;
    for (size_t y = 0; y < h && outsideClean; ++y) {
        const uint8_t *outRow = base + y * stride;
        const uint8_t *refRow = ref + y * rowBytes;
        if (y < oy || y >= oy + oh) {
            if (memcmp(outRow, refRow, rowBytes) != 0)
                outsideClean = NO;
            continue;
        }
        if (ox > 0 && memcmp(outRow, refRow, ox * 4) != 0) {
            outsideClean = NO;
            break;
        }
        size_t rightStart = ox + ow;
        if (rightStart < w &&
            memcmp(outRow + rightStart * 4, refRow + rightStart * 4, (w - rightStart) * 4) != 0) {
            outsideClean = NO;
            break;
        }
        for (size_t x = ox; x < rightStart; ++x) {
            const uint8_t *o = outRow + x * 4;
            const uint8_t *r = refRow + x * 4;
            if (memcmp(o, r, 4) != 0)
                changedInside++;
            if (r[0] < 120 && r[1] < 120 && r[2] < 120 && o[0] > 180 && o[1] > 180 && o[2] > 180)
                brightTextPixels++;
        }
    }
    CVPixelBufferUnlockBaseAddress(output, kCVPixelBufferLock_ReadOnly);
    return outsideClean && changedInside > (ow * oh / 2) && brightTextPixels > 20;
}

static BOOL checkFade(SFLowerThird *lt, CVPixelBufferRef input, NSData *baseline) {
    [lt setTitle:@"Encore" detail:@"Final song"];
    CVPixelBufferRef cut = [lt composite:input];
    NSData *full = snapshotPixels(cut);
    if (cut)
        CVPixelBufferRelease(cut);
    if (!full || lt.fading || [full isEqualToData:baseline])
        return NO;

    [lt setTitle:@"Encore" detail:@"Final song" fade:YES];
    for (int i = 0; i < 3; ++i) {
        CVPixelBufferRef out = [lt composite:input at:CMTimeMake(1000 + i, 10)];
        if (!out)
            return NO;
        BOOL ok = lt.fading == (i < 2);
        if (i == 1) {
            NSData *half = snapshotPixels(out);
            const uint8_t *before = baseline.bytes, *after = full.bytes, *mid = half.bytes;
            size_t count = full.length;
            ok = ok && half.length == count;
            for (size_t b = 0; ok && b < count; ++b)
                ok = abs(2 * mid[b] - before[b] - after[b]) <= 4;
        } else {
            ok = ok && pixelsEqualData(out, i ? full : baseline);
        }
        CVPixelBufferRelease(out);
        if (!ok)
            return NO;
    }

    [lt setTitle:@"Interrupted" detail:nil fade:YES];
    lt.simulateMemoryPressure = YES;
    CVPixelBufferRef skipped = [lt composite:input at:kCMTimeZero];
    lt.simulateMemoryPressure = NO;
    if (skipped) {
        CVPixelBufferRelease(skipped);
        return NO;
    }
    [lt clear];
    return !lt.fading && !lt.active;
}

int sf_lower_third_selftest(void) {
    @autoreleasepool {
        CVPixelBufferRef input = SFPattern(0);
        if (!input)
            return 1;
        NSData *baseline = snapshotPixels(input);
        if (!baseline) {
            CVPixelBufferRelease(input);
            return 1;
        }

        SFLowerThird *lt = [[SFLowerThird alloc] initWithQueue:nil];
        if (!lt || lt.active) {
            CVPixelBufferRelease(input);
            return 2;
        }
        CVPixelBufferRef inactive = [lt composite:input];
        if (inactive != NULL) {
            CVPixelBufferRelease(inactive);
            CVPixelBufferRelease(input);
            return 2;
        }
        if (!pixelsEqualData(input, baseline)) {
            CVPixelBufferRelease(input);
            return 3;
        }

        [lt setTitle:@"Nocturne in E-flat" detail:@"Chopin, Op. 9 No. 2"];
        if (!lt.active || lt.overlayX < 128 || lt.overlayX + lt.overlayWidth > SFDefaultWidth ||
            lt.overlayY + lt.overlayHeight > SFDefaultHeight ||
            lt.overlayWidth < SFLowerThirdBaseMinWidth ||
            lt.overlayHeight < SFLowerThirdBaseMinHeight) {
            [lt invalidate];
            CVPixelBufferRelease(input);
            return 4;
        }
        size_t twoLineHeight = lt.overlayHeight;

        CVPixelBufferRef out1 = [lt composite:input];
        if (!out1 || out1 == input) {
            if (out1)
                CVPixelBufferRelease(out1);
            [lt invalidate];
            CVPixelBufferRelease(input);
            return 5;
        }
        if (!pixelsEqualData(input, baseline)) {
            CVPixelBufferRelease(out1);
            [lt invalidate];
            CVPixelBufferRelease(input);
            return 6;
        }
        if (!checkCompositedRegion(out1, baseline, lt.overlayX, lt.overlayY, lt.overlayWidth,
                                   lt.overlayHeight)) {
            CVPixelBufferRelease(out1);
            [lt invalidate];
            CVPixelBufferRelease(input);
            return 7;
        }

        NSData *snap1 = snapshotPixels(out1);
        [lt setTitle:@"Clair de lune" detail:nil];
        if (!lt.active || lt.overlayHeight >= twoLineHeight) {
            CVPixelBufferRelease(out1);
            [lt invalidate];
            CVPixelBufferRelease(input);
            return 8;
        }
        CVPixelBufferRef out2 = [lt composite:input];
        if (!out2 || out2 == input || out2 == out1) {
            if (out2)
                CVPixelBufferRelease(out2);
            CVPixelBufferRelease(out1);
            [lt invalidate];
            CVPixelBufferRelease(input);
            return 9;
        }
        if (pixelsEqualData(out2, snap1) || pixelsEqualData(out2, baseline) ||
            !checkCompositedRegion(out2, baseline, lt.overlayX, lt.overlayY, lt.overlayWidth,
                                   lt.overlayHeight)) {
            CVPixelBufferRelease(out2);
            CVPixelBufferRelease(out1);
            [lt invalidate];
            CVPixelBufferRelease(input);
            return 10;
        }
        CVPixelBufferRelease(out2);
        CVPixelBufferRelease(out1);

        NSString *longUnicode =
            @"  Dvo\u0159\u00e1k \U0001D11E\tSymphony No. 9 in E minor, Op. 95, Movement II Largo "
            @"played live in concert hall with extra text for truncation\x07\n";
        [lt setTitle:longUnicode detail:@"\tFrom the New World\x1b\r\n"];
        CVPixelBufferRef outUnicode = [lt composite:input];
        if (!lt.active || !outUnicode || lt.overlayX + lt.overlayWidth > SFDefaultWidth ||
            lt.overlayY + lt.overlayHeight > SFDefaultHeight) {
            if (outUnicode)
                CVPixelBufferRelease(outUnicode);
            [lt invalidate];
            CVPixelBufferRelease(input);
            return 11;
        }
        CVPixelBufferRelease(outUnicode);

        lt.maxSurfaces = 2;
        CVPixelBufferRef a = [lt composite:input];
        CVPixelBufferRef b = [lt composite:input];
        CVPixelBufferRef c = [lt composite:input];
        if (!a || !b || a == b || c != NULL) {
            if (c)
                CVPixelBufferRelease(c);
            if (b)
                CVPixelBufferRelease(b);
            if (a)
                CVPixelBufferRelease(a);
            [lt invalidate];
            CVPixelBufferRelease(input);
            return 12;
        }
        CVPixelBufferRelease(a);
        CVPixelBufferRef d = [lt composite:input];
        if (!d) {
            CVPixelBufferRelease(b);
            [lt invalidate];
            CVPixelBufferRelease(input);
            return 13;
        }
        CVPixelBufferRelease(b);
        CVPixelBufferRelease(d);

        lt.simulateMemoryPressure = YES;
        CVPixelBufferRef pressured = [lt composite:input];
        if (pressured != NULL) {
            CVPixelBufferRelease(pressured);
            [lt invalidate];
            CVPixelBufferRelease(input);
            return 14;
        }
        lt.simulateMemoryPressure = NO;
        CVPixelBufferRef recovered = [lt composite:input];
        if (!recovered) {
            [lt invalidate];
            CVPixelBufferRelease(input);
            return 15;
        }
        CVPixelBufferRelease(recovered);

        [lt setTitle:@"   \t\n  " detail:@"Orphan detail"];
        CVPixelBufferRef cleared = [lt composite:input];
        if (lt.active || cleared != NULL) {
            if (cleared)
                CVPixelBufferRelease(cleared);
            [lt invalidate];
            CVPixelBufferRelease(input);
            return 16;
        }
        BOOL fadeOk = checkFade(lt, input, baseline);
        [lt invalidate];

        BOOL inputIntact = pixelsEqualData(input, baseline);
        if (!fadeOk) {
            CVPixelBufferRelease(input);
            return 18;
        }
        CVPixelBufferRelease(input);
        return inputIntact ? 0 : 17;
    }
}

int sf_lower_third_multires_selftest(void) {
    @autoreleasepool {
        const SFVideoProfile cases[] = {
            {1280, 720, 30, 1, SFPixelNV12, SFColourRec709},
            {1920, 1080, 60, 1, SFPixelNV12, SFColourRec709},
            {3840, 2160, 60, 1, SFPixelNV12, SFColourRec709},
            {3840, 2160, 60, 1, SFPixelP010, SFColourRec2020HLG},
            {1920, 1080, 30, 1, SFPixelYUYV, SFColourRec709},
            {1920, 1080, 30, 1, SFPixelUYVY, SFColourRec709},
        };
        SFLowerThird *lt = [[SFLowerThird alloc] initWithQueue:nil];
        [lt setTitle:@"Headline Act" detail:@"Live in 4K"];
        for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); ++i) {
            SFVideoProfile profile = cases[i];
            CVPixelBufferRef input = SFPatternForProfile(0, profile);
            if (!input)
                return (int)(10 + i);
            CVPixelBufferRef out = [lt composite:input];
            if (!out) {
                CVPixelBufferRelease(input);
                return (int)(20 + i);
            }
            if (CVPixelBufferGetWidth(out) != profile.width ||
                CVPixelBufferGetHeight(out) != profile.height ||
                CVPixelBufferGetPixelFormatType(out) != CVPixelBufferGetPixelFormatType(input)) {
                CVPixelBufferRelease(out);
                CVPixelBufferRelease(input);
                return (int)(30 + i);
            }
            if (profile.colourSpace != SFColourRec709 &&
                SFDetectColourSpace(out) != profile.colourSpace) {
                CVPixelBufferRelease(out);
                CVPixelBufferRelease(input);
                return (int)(40 + i);
            }
            // Verify top row is untouched while centre of overlay box changed.
            CVPixelBufferRef inBgra = SFConvertPixelBuffer(NULL, input, profile.width, profile.height,
                                                           kCVPixelFormatType_32BGRA, SFColourRec709);
            CVPixelBufferRef outBgra = SFConvertPixelBuffer(NULL, out, profile.width, profile.height,
                                                            kCVPixelFormatType_32BGRA, SFColourRec709);
            CVPixelBufferRelease(out);
            CVPixelBufferRelease(input);
            if (!inBgra || !outBgra) {
                if (inBgra) CVPixelBufferRelease(inBgra);
                if (outBgra) CVPixelBufferRelease(outBgra);
                return (int)(50 + i);
            }
            BOOL ok = NO;
            if (!CVPixelBufferLockBaseAddress(inBgra, kCVPixelBufferLock_ReadOnly)) {
                if (!CVPixelBufferLockBaseAddress(outBgra, kCVPixelBufferLock_ReadOnly)) {
                    const uint8_t *inBase = CVPixelBufferGetBaseAddress(inBgra);
                    const uint8_t *outBase = CVPixelBufferGetBaseAddress(outBgra);
                    size_t inStride = CVPixelBufferGetBytesPerRow(inBgra);
                    size_t outStride = CVPixelBufferGetBytesPerRow(outBgra);
                    BOOL topSame = memcmp(inBase, outBase, profile.width * 4) == 0;
                    size_t cy = lt.overlayY + lt.overlayHeight / 2;
                    size_t cx = lt.overlayX + lt.overlayWidth / 2;
                    const uint8_t *pi = inBase + cy * inStride + cx * 4;
                    const uint8_t *po = outBase + cy * outStride + cx * 4;
                    BOOL midChanged = memcmp(pi, po, 3) != 0;
                    ok = topSame && midChanged;
                    CVPixelBufferUnlockBaseAddress(outBgra, kCVPixelBufferLock_ReadOnly);
                }
                CVPixelBufferUnlockBaseAddress(inBgra, kCVPixelBufferLock_ReadOnly);
            }
            CVPixelBufferRelease(inBgra);
            CVPixelBufferRelease(outBgra);
            if (!ok)
                return (int)(60 + i);
        }
        [lt invalidate];
        return 0;
    }
}

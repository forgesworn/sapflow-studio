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
    SFLowerThirdX = 136,
    SFLowerThirdBottomMargin = 52,
    SFLowerThirdMinWidth = 240,
    SFLowerThirdMaxWidth = 960,
    SFLowerThirdMinHeight = 48,
    SFLowerThirdMaxHeight = 160
};

_Static_assert(SFLowerThirdX >= 128, "Keep synthetic sync flash region clear");
_Static_assert(SFLowerThirdX + SFLowerThirdMaxWidth <= SFWidth, "Lower-third fits horizontally");
_Static_assert(SFLowerThirdBottomMargin + SFLowerThirdMaxHeight <= SFHeight,
               "Lower-third fits vertically");
_Static_assert((SFLowerThirdX & 1) == 0 && (SFLowerThirdBottomMargin & 1) == 0,
               "Align lower-third placement to even chroma boundaries");
_Static_assert((SFLowerThirdMinWidth & 1) == 0 && (SFLowerThirdMaxWidth & 1) == 0,
               "Align lower-third widths to even chroma boundaries");
_Static_assert((SFLowerThirdMinHeight & 1) == 0 && (SFLowerThirdMaxHeight & 1) == 0,
               "Align lower-third heights to even chroma boundaries");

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

@implementation SFLowerThird {
    dispatch_source_t _pressureSource;
    atomic_bool _memoryPressure;
    CVPixelBufferPoolRef _pool;
    NSDictionary *_auxAttributes;
    NSString *_title, *_detail;
    NSMutableData *_overlay, *_fadeOverlay;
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

- (void)setMaxSurfaces:(NSUInteger)maxSurfaces {
    NSUInteger clamped = maxSurfaces < 1 ? 1
                       : maxSurfaces > SFLowerThirdHardMaxSurfaces ? SFLowerThirdHardMaxSurfaces
                                                                   : maxSurfaces;
    if (clamped == _maxSurfaces)
        return;
    _maxSurfaces = clamped;
    [self updateAuxAttributes];
    if (_pool) {
        CVPixelBufferPoolFlush(_pool, kCVPixelBufferPoolFlushExcessBuffers);
        CVPixelBufferPoolRelease(_pool);
        _pool = NULL;
    }
}

- (void)setSimulateMemoryPressure:(BOOL)simulateMemoryPressure {
    _simulateMemoryPressure = simulateMemoryPressure;
    if (simulateMemoryPressure)
        [self purgeSurfaces];
}

- (void)purgeSurfaces {
    _fadeOverlay = nil;
    _overlay = nil;
    _overlayX = _overlayY = _overlayWidth = _overlayHeight = 0;
    if (_pool) {
        CVPixelBufferPoolFlush(_pool, kCVPixelBufferPoolFlushExcessBuffers);
        CVPixelBufferPoolRelease(_pool);
        _pool = NULL;
    }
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

- (BOOL)ensurePool {
    if (_pool)
        return YES;
    NSDictionary *poolAttrs = @{
        (__bridge NSString *)kCVPixelBufferPoolMinimumBufferCountKey : @0,
        (__bridge NSString *)kCVPixelBufferPoolMaximumBufferAgeKey : @2.0
    };
    NSDictionary *pixelAttrs = @{
        (__bridge NSString *)kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_32BGRA),
        (__bridge NSString *)kCVPixelBufferWidthKey : @(SFWidth),
        (__bridge NSString *)kCVPixelBufferHeightKey : @(SFHeight),
        (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey : @{}
    };
    CVReturn status = CVPixelBufferPoolCreate(kCFAllocatorDefault,
                                              (__bridge CFDictionaryRef)poolAttrs,
                                              (__bridge CFDictionaryRef)pixelAttrs, &_pool);
    return status == kCVReturnSuccess && _pool != NULL;
}

- (BOOL)renderOverlay {
    if (!_active || !_title.length)
        return NO;
    CGColorSpaceRef cs = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    if (!cs)
        cs = CGColorSpaceCreateDeviceRGB();
    if (!cs)
        return NO;

    const CGFloat titleRGBA[4] = {0.969, 0.976, 0.988, 0.98};
    const CGFloat detailRGBA[4] = {0.804, 0.839, 0.894, 0.92};
    const CGFloat panelRGBA[4] = {0.071, 0.086, 0.122, 0.84};
    const CGFloat borderRGBA[4] = {1.0, 1.0, 1.0, 0.14};
    const CGFloat accentRGBA[4] = {0.902, 0.722, 0.361, 0.95};

    CGColorRef titleColor = CGColorCreate(cs, titleRGBA);
    CGColorRef detailColor = CGColorCreate(cs, detailRGBA);
    CTFontRef titleFont = createFont(YES, 26.0);
    CTFontRef detailFont = _detail.length ? createFont(NO, 18.0) : NULL;

    const CGFloat textLeftPad = 32.0;
    const CGFloat textRightPad = 24.0;
    const CGFloat maxTextWidth = (CGFloat)SFLowerThirdMaxWidth - textLeftPad - textRightPad;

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

        const CGFloat topPad = 14.0;
        const CGFloat bottomPad = 14.0;
        const CGFloat lineGap = 6.0;
        double rawW = textLeftPad + ceil(MAX(titleWidth, detailWidth)) + textRightPad;
        double rawH = detailLine ? (topPad + titleHeight + lineGap + detailHeight + bottomPad)
                                 : (topPad + titleHeight + bottomPad);

        size_t cardW = clampEven(rawW, SFLowerThirdMinWidth, SFLowerThirdMaxWidth);
        size_t cardH = clampEven(rawH, SFLowerThirdMinHeight, SFLowerThirdMaxHeight);
        size_t cardX = SFLowerThirdX;
        size_t cardY = SFHeight - SFLowerThirdBottomMargin - cardH;

        NSMutableData *bitmap = [NSMutableData dataWithLength:cardW * cardH * 4];
        if (bitmap) {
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

                CGRect panelRect = CGRectMake(0.5, 0.5, (CGFloat)cardW - 1.0, (CGFloat)cardH - 1.0);
                CGPathRef panelPath = CGPathCreateWithRoundedRect(panelRect, 8.0, 8.0, NULL);
                if (panelPath) {
                    CGContextAddPath(ctx, panelPath);
                    CGContextSetFillColor(ctx, panelRGBA);
                    CGContextFillPath(ctx);

                    CGContextAddPath(ctx, panelPath);
                    CGContextSetLineWidth(ctx, 1.0);
                    CGContextSetStrokeColor(ctx, borderRGBA);
                    CGContextStrokePath(ctx);
                    CGPathRelease(panelPath);
                }

                CGRect accentRect = CGRectMake(14.0, 12.0, 4.0, (CGFloat)cardH - 24.0);
                CGPathRef accentPath = CGPathCreateWithRoundedRect(accentRect, 2.0, 2.0, NULL);
                if (accentPath) {
                    CGContextAddPath(ctx, accentPath);
                    CGContextSetFillColor(ctx, accentRGBA);
                    CGContextFillPath(ctx);
                    CGPathRelease(accentPath);
                }

                // Default CG coordinates have origin at bottom-left (+Y up) while memory row 0
                // is the top of the bitmap, so drawing upright lines here matches CVPixelBuffer.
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
    _overlayX = _overlayY = _overlayWidth = _overlayHeight = 0;
    if (!_simulateMemoryPressure && !atomic_load(&_memoryPressure))
        [self renderOverlay];
}

// Scale all four premultiplied components together, once per output picture.
// The temporary surface is only the title rectangle, at most 960 x 160 x 4.
// Picture timestamps keep the fade duration fixed when frames are skipped.
- (const void *)overlayAt:(CMTime)pts {
    if (!_fading)
        return _overlay.bytes;
    if (!CMTIME_IS_NUMERIC(_fadeStart))
        _fadeStart = pts;
    double elapsed = CMTimeGetSeconds(CMTimeSubtract(pts, _fadeStart));
    if (!isfinite(elapsed) || elapsed < 0 || elapsed >= 0.2) {
        _fading = NO;
        _fadeOverlay = nil;
        return _overlay.bytes;
    }
    size_t count = _overlay.length;
    if (!_fadeOverlay)
        _fadeOverlay = [NSMutableData dataWithLength:count];
    if (_fadeOverlay.length != count)
        return NULL;
    const uint8_t *source = _overlay.bytes;
    uint8_t *dest = _fadeOverlay.mutableBytes;
    uint32_t level = (uint32_t)lround(elapsed * 256.0 / 0.2);
    for (size_t i = 0; i < count; ++i)
        dest[i] = (uint8_t)((source[i] * level + 128) >> 8);
    return dest;
}

- (CVPixelBufferRef)composite:(CVPixelBufferRef)pixel {
    return [self composite:pixel at:kCMTimeInvalid];
}

- (CVPixelBufferRef)composite:(CVPixelBufferRef)pixel at:(CMTime)pts {
    if (!pixel || !_active || _simulateMemoryPressure || atomic_load(&_memoryPressure))
        return NULL;
    if (CVPixelBufferIsPlanar(pixel) || CVPixelBufferGetWidth(pixel) != SFWidth ||
        CVPixelBufferGetHeight(pixel) != SFHeight ||
        CVPixelBufferGetPixelFormatType(pixel) != kCVPixelFormatType_32BGRA)
        return NULL;
    if (!_overlay && ![self renderOverlay])
        return NULL;
    if (!_overlayWidth || !_overlayHeight || _overlayX + _overlayWidth > SFWidth ||
        _overlayY + _overlayHeight > SFHeight)
        return NULL;
    if (!_pool && ![self ensurePool])
        return NULL;
    const void *overlay = [self overlayAt:pts];
    if (!overlay)
        return NULL;

    CVPixelBufferRef out = NULL;
    CVReturn status = CVPixelBufferPoolCreatePixelBufferWithAuxAttributes(
        kCFAllocatorDefault, _pool, (__bridge CFDictionaryRef)_auxAttributes, &out);
    if (status != kCVReturnSuccess || !out)
        return NULL;

    BOOL ok = NO;
    if (!CVPixelBufferLockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly)) {
        if (!CVPixelBufferLockBaseAddress(out, 0)) {
            const uint8_t *srcBase = CVPixelBufferGetBaseAddress(pixel);
            uint8_t *dstBase = CVPixelBufferGetBaseAddress(out);
            size_t srcStride = CVPixelBufferGetBytesPerRow(pixel);
            size_t dstStride = CVPixelBufferGetBytesPerRow(out);
            const size_t rowBytes = (size_t)SFWidth * 4;
            if (srcBase && dstBase && srcStride >= rowBytes && dstStride >= rowBytes) {
                if (srcStride == dstStride) {
                    memcpy(dstBase, srcBase, (size_t)(SFHeight - 1) * srcStride + rowBytes);
                } else {
                    for (size_t y = 0; y < SFHeight; ++y)
                        memcpy(dstBase + y * dstStride, srcBase + y * srcStride, rowBytes);
                }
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
                ok = (vImagePremultipliedAlphaBlend_BGRA8888(&top, &bottom, &dest, kvImageNoFlags) ==
                      kvImageNoError);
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
    const size_t rowBytes = (size_t)SFWidth * 4;
    NSMutableData *copy = [NSMutableData dataWithLength:rowBytes * SFHeight];
    const uint8_t *base = CVPixelBufferGetBaseAddress(pixel);
    size_t stride = CVPixelBufferGetBytesPerRow(pixel);
    if (!copy || !base || stride < rowBytes) {
        CVPixelBufferUnlockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly);
        return nil;
    }
    uint8_t *dst = copy.mutableBytes;
    for (size_t y = 0; y < SFHeight; ++y)
        memcpy(dst + y * rowBytes, base + y * stride, rowBytes);
    CVPixelBufferUnlockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly);
    return copy;
}

static BOOL pixelsEqualData(CVPixelBufferRef pixel, NSData *expected) {
    if (!pixel || !expected || expected.length != (size_t)SFWidth * SFHeight * 4)
        return NO;
    if (CVPixelBufferLockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly))
        return NO;
    const size_t rowBytes = (size_t)SFWidth * 4;
    const uint8_t *base = CVPixelBufferGetBaseAddress(pixel);
    const uint8_t *ref = expected.bytes;
    size_t stride = CVPixelBufferGetBytesPerRow(pixel);
    BOOL match = base != NULL && stride >= rowBytes;
    for (size_t y = 0; match && y < SFHeight; ++y) {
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
    const size_t rowBytes = (size_t)SFWidth * 4;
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
    for (size_t y = 0; y < SFHeight && outsideClean; ++y) {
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
        if (rightStart < SFWidth &&
            memcmp(outRow + rightStart * 4, refRow + rightStart * 4, (SFWidth - rightStart) * 4) !=
                0) {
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

// Deliberately skip frames and use a non-zero time origin. Check the entire
// premultiplied blend at halfway, including text, accents and antialiased edges.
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
        if (!lt.active || lt.overlayX < 128 || lt.overlayX + lt.overlayWidth > SFWidth ||
            lt.overlayY + lt.overlayHeight > SFHeight || lt.overlayWidth < SFLowerThirdMinWidth ||
            lt.overlayHeight < SFLowerThirdMinHeight) {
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
        if (!lt.active || !outUnicode || lt.overlayX + lt.overlayWidth > SFWidth ||
            lt.overlayY + lt.overlayHeight > SFHeight) {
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

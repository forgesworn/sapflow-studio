//! Pure-Rust resolution-independent scaling and YUV/RGB pixel conversions.
//! Available on all targets so macOS tests also cover portable pixel paths.

use crate::profile::{ColourSpace, PixelFormat};

pub(crate) fn yuv_coefficients(colour: ColourSpace) -> (f64, f64, f64) {
    match colour {
        ColourSpace::Rec709 => (0.2126, 0.7152, 0.0722),
        ColourSpace::Rec2020Hlg | ColourSpace::Rec2020Pq => (0.2627, 0.6780, 0.0593),
    }
}

#[inline]
fn rgb_to_ycbcr_f(r: u8, g: u8, b: u8, kr: f64, kg: f64, kb: f64) -> (f64, f64, f64) {
    let rf = f64::from(r) / 255.0;
    let gf = f64::from(g) / 255.0;
    let bf = f64::from(b) / 255.0;
    let y = kr * rf + kg * gf + kb * bf;
    let cb = (bf - y) / (2.0 * (1.0 - kb));
    let cr = (rf - y) / (2.0 * (1.0 - kr));
    (y, cb, cr)
}

#[inline]
pub(crate) fn rgb_to_ycbcr8(r: u8, g: u8, b: u8, kr: f64, kg: f64, kb: f64) -> [u8; 3] {
    let (y, cb, cr) = rgb_to_ycbcr_f(r, g, b, kr, kg, kb);
    [
        (16.0 + 219.0 * y).round().clamp(16.0, 235.0) as u8,
        (128.0 + 224.0 * cb).round().clamp(16.0, 240.0) as u8,
        (128.0 + 224.0 * cr).round().clamp(16.0, 240.0) as u8,
    ]
}

#[inline]
pub(crate) fn rgb_to_ycbcr10_msb(r: u8, g: u8, b: u8, kr: f64, kg: f64, kb: f64) -> [u16; 3] {
    let (y, cb, cr) = rgb_to_ycbcr_f(r, g, b, kr, kg, kb);
    let y10 = (64.0 + 876.0 * y).round().clamp(64.0, 940.0) as u16;
    let cb10 = (512.0 + 896.0 * cb).round().clamp(64.0, 960.0) as u16;
    let cr10 = (512.0 + 896.0 * cr).round().clamp(64.0, 960.0) as u16;
    // P010 stores 10-bit values in the upper 10 bits of little-endian 16-bit words.
    [y10 << 6, cb10 << 6, cr10 << 6]
}

#[inline]
fn ycbcr8_to_rgb(y: u8, cb: u8, cr: u8, kr: f64, kg: f64, kb: f64) -> [u8; 3] {
    let yf = (f64::from(y) - 16.0) / 219.0;
    let cbf = (f64::from(cb) - 128.0) / 224.0;
    let crf = (f64::from(cr) - 128.0) / 224.0;
    let r = yf + 2.0 * (1.0 - kr) * crf;
    let b = yf + 2.0 * (1.0 - kb) * cbf;
    let g = (yf - kr * r - kb * b) / kg;
    [
        (r * 255.0).round().clamp(0.0, 255.0) as u8,
        (g * 255.0).round().clamp(0.0, 255.0) as u8,
        (b * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

#[inline]
fn ycbcr10_msb_to_rgb(y: u16, cb: u16, cr: u16, kr: f64, kg: f64, kb: f64) -> [u8; 3] {
    let yf = (f64::from(y >> 6) - 64.0) / 876.0;
    let cbf = (f64::from(cb >> 6) - 512.0) / 896.0;
    let crf = (f64::from(cr >> 6) - 512.0) / 896.0;
    let r = yf + 2.0 * (1.0 - kr) * crf;
    let b = yf + 2.0 * (1.0 - kb) * cbf;
    let g = (yf - kr * r - kb * b) / kg;
    [
        (r * 255.0).round().clamp(0.0, 255.0) as u8,
        (g * 255.0).round().clamp(0.0, 255.0) as u8,
        (b * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

/// Bilinear-sampled aspect-preserving RGB24 -> RGB24 scaler (letterboxed black when aspect differs).
pub fn scale_rgb24(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    let mut dst = vec![0u8; (dst_w as usize) * (dst_h as usize) * 3];
    if src_w == 0
        || src_h == 0
        || dst_w == 0
        || dst_h == 0
        || src.len() != (src_w as usize) * (src_h as usize) * 3
    {
        return dst;
    }
    if src_w == dst_w && src_h == dst_h {
        dst.copy_from_slice(src);
        return dst;
    }
    let (off_x, off_y, draw_w, draw_h) = fit_aspect(src_w, src_h, dst_w, dst_h);
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    for y in 0..draw_h {
        let sy_f = if draw_h > 1 {
            (y as f64) * ((sh - 1) as f64) / ((draw_h - 1) as f64)
        } else {
            0.0
        };
        let y0 = (sy_f.floor() as usize).min(sh - 1);
        let y1 = (y0 + 1).min(sh - 1);
        let fy = sy_f - y0 as f64;
        let dst_row = (off_y + y) * dw;
        for x in 0..draw_w {
            let sx_f = if draw_w > 1 {
                (x as f64) * ((sw - 1) as f64) / ((draw_w - 1) as f64)
            } else {
                0.0
            };
            let x0 = (sx_f.floor() as usize).min(sw - 1);
            let x1 = (x0 + 1).min(sw - 1);
            let fx = sx_f - x0 as f64;
            let i00 = (y0 * sw + x0) * 3;
            let i10 = (y0 * sw + x1) * 3;
            let i01 = (y1 * sw + x0) * 3;
            let i11 = (y1 * sw + x1) * 3;
            let out = (dst_row + off_x + x) * 3;
            for c in 0..3 {
                let top = f64::from(src[i00 + c]) * (1.0 - fx) + f64::from(src[i10 + c]) * fx;
                let bot = f64::from(src[i01 + c]) * (1.0 - fx) + f64::from(src[i11 + c]) * fx;
                dst[out + c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    dst
}

/// Bilinear-sampled aspect-preserving RGB24 -> RGBA8888 scaler.
pub fn scale_rgb24_to_rgba(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    let rgb = scale_rgb24(src, src_w, src_h, dst_w, dst_h);
    let mut rgba = Vec::with_capacity((dst_w as usize) * (dst_h as usize) * 4);
    for px in rgb.chunks_exact(3) {
        rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    rgba
}

fn fit_aspect(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> (usize, usize, usize, usize) {
    let sw = u64::from(src_w);
    let sh = u64::from(src_h);
    let dw = u64::from(dst_w);
    let dh = u64::from(dst_h);
    if sw * dh == dw * sh {
        return (0, 0, dw as usize, dh as usize);
    }
    if sw * dh > dw * sh {
        // Wider than destination -> letterbox top/bottom.
        let draw_h = ((dw * sh) / sw).max(1);
        let off_y = (dh - draw_h) / 2;
        (0, off_y as usize, dw as usize, draw_h as usize)
    } else {
        // Taller than destination -> pillarbox left/right.
        let draw_w = ((dh * sw) / sh).max(1);
        let off_x = (dw - draw_w) / 2;
        (off_x as usize, 0, draw_w as usize, dh as usize)
    }
}

pub fn rgb24_to_bgra(rgb: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity((rgb.len() / 3) * 4);
    for px in rgb.chunks_exact(3) {
        out.extend_from_slice(&[px[2], px[1], px[0], 255]);
    }
    out
}

pub fn rgb24_to_nv12(rgb: &[u8], w: u32, h: u32, colour: ColourSpace) -> Vec<u8> {
    let w = w as usize;
    let h = h as usize;
    let (kr, kg, kb) = yuv_coefficients(colour);
    let y_len = w * h;
    let uv_len = y_len / 2;
    let mut out = vec![0u8; y_len + uv_len];
    let (y_plane, uv_plane) = out.split_at_mut(y_len);
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let p = (row + x) * 3;
            let [yy, _, _] = rgb_to_ycbcr8(rgb[p], rgb[p + 1], rgb[p + 2], kr, kg, kb);
            y_plane[row + x] = yy;
        }
    }
    for y in (0..h).step_by(2) {
        let r0 = y * w;
        let r1 = (y + 1) * w;
        let uv_row = (y / 2) * w;
        for x in (0..w).step_by(2) {
            let mut r_sum = 0u32;
            let mut g_sum = 0u32;
            let mut b_sum = 0u32;
            for idx in [r0 + x, r0 + x + 1, r1 + x, r1 + x + 1] {
                let p = idx * 3;
                r_sum += u32::from(rgb[p]);
                g_sum += u32::from(rgb[p + 1]);
                b_sum += u32::from(rgb[p + 2]);
            }
            let [_, cb, cr] = rgb_to_ycbcr8(
                ((r_sum + 2) / 4) as u8,
                ((g_sum + 2) / 4) as u8,
                ((b_sum + 2) / 4) as u8,
                kr,
                kg,
                kb,
            );
            uv_plane[uv_row + x] = cb;
            uv_plane[uv_row + x + 1] = cr;
        }
    }
    out
}

pub fn rgb24_to_p010(rgb: &[u8], w: u32, h: u32, colour: ColourSpace) -> Vec<u8> {
    let w = w as usize;
    let h = h as usize;
    let (kr, kg, kb) = yuv_coefficients(colour);
    let y_bytes = w * h * 2;
    let uv_bytes = y_bytes / 2;
    let mut out = vec![0u8; y_bytes + uv_bytes];
    let (y_plane, uv_plane) = out.split_at_mut(y_bytes);
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let p = (row + x) * 3;
            let [yy, _, _] = rgb_to_ycbcr10_msb(rgb[p], rgb[p + 1], rgb[p + 2], kr, kg, kb);
            y_plane[(row + x) * 2..(row + x) * 2 + 2].copy_from_slice(&yy.to_le_bytes());
        }
    }
    for y in (0..h).step_by(2) {
        let r0 = y * w;
        let r1 = (y + 1) * w;
        let uv_row = (y / 2) * w;
        for x in (0..w).step_by(2) {
            let mut r_sum = 0u32;
            let mut g_sum = 0u32;
            let mut b_sum = 0u32;
            for idx in [r0 + x, r0 + x + 1, r1 + x, r1 + x + 1] {
                let p = idx * 3;
                r_sum += u32::from(rgb[p]);
                g_sum += u32::from(rgb[p + 1]);
                b_sum += u32::from(rgb[p + 2]);
            }
            let [_, cb, cr] = rgb_to_ycbcr10_msb(
                ((r_sum + 2) / 4) as u8,
                ((g_sum + 2) / 4) as u8,
                ((b_sum + 2) / 4) as u8,
                kr,
                kg,
                kb,
            );
            let dst = (uv_row + x) * 2;
            uv_plane[dst..dst + 2].copy_from_slice(&cb.to_le_bytes());
            uv_plane[dst + 2..dst + 4].copy_from_slice(&cr.to_le_bytes());
        }
    }
    out
}

pub fn rgb24_to_yuyv(rgb: &[u8], w: u32, h: u32, colour: ColourSpace) -> Vec<u8> {
    rgb24_to_422(rgb, w, h, colour, false)
}

pub fn rgb24_to_uyvy(rgb: &[u8], w: u32, h: u32, colour: ColourSpace) -> Vec<u8> {
    rgb24_to_422(rgb, w, h, colour, true)
}

fn rgb24_to_422(rgb: &[u8], w: u32, h: u32, colour: ColourSpace, uyvy: bool) -> Vec<u8> {
    let w = w as usize;
    let h = h as usize;
    let (kr, kg, kb) = yuv_coefficients(colour);
    let mut out = Vec::with_capacity(w * h * 2);
    for pair in rgb.chunks_exact(6) {
        let [y0, cb0, cr0] = rgb_to_ycbcr8(pair[0], pair[1], pair[2], kr, kg, kb);
        let [y1, cb1, cr1] = rgb_to_ycbcr8(pair[3], pair[4], pair[5], kr, kg, kb);
        let u = ((u16::from(cb0) + u16::from(cb1)) / 2) as u8;
        let v = ((u16::from(cr0) + u16::from(cr1)) / 2) as u8;
        if uyvy {
            out.extend_from_slice(&[u, y0, v, y1]);
        } else {
            out.extend_from_slice(&[y0, u, y1, v]);
        }
    }
    out
}

/// Convert an arbitrary frame buffer into scaled RGBA8888 preview pixels.
/// Note: for `PixelFormat::Mjpeg`, callers decode JPEG on portable builds first.
pub fn frame_to_rgba_preview(
    data: &[u8],
    w: u32,
    h: u32,
    fmt: PixelFormat,
    colour: ColourSpace,
    dst_w: u32,
    dst_h: u32,
) -> Option<Vec<u8>> {
    if w == 0 || h == 0 || dst_w == 0 || dst_h == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2)
    {
        return None;
    }
    let sw = w as usize;
    let sh = h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let expected = fmt.buffer_bytes(w, h);
    if fmt == PixelFormat::Mjpeg || data.len() < expected {
        return None;
    }
    let (kr, kg, kb) = yuv_coefficients(colour);
    let (off_x, off_y, draw_w, draw_h) = fit_aspect(w, h, dst_w, dst_h);
    let mut out = vec![0u8; dw * dh * 4];
    for pixel in out.chunks_exact_mut(4) {
        pixel[3] = 255;
    }
    for y in 0..draw_h {
        let sy = (y * sh / draw_h).min(sh - 1);
        let dst_row = (off_y + y) * dw;
        for x in 0..draw_w {
            let sx = (x * sw / draw_w).min(sw - 1);
            let rgb = match fmt {
                PixelFormat::Bgra => {
                    let i = (sy * sw + sx) * 4;
                    [data[i + 2], data[i + 1], data[i]]
                }
                PixelFormat::Nv12 => {
                    let y_val = data[sy * sw + sx];
                    let uv_idx = sw * sh + (sy / 2) * sw + (sx & !1);
                    ycbcr8_to_rgb(y_val, data[uv_idx], data[uv_idx + 1], kr, kg, kb)
                }
                PixelFormat::P010 => {
                    let y_off = (sy * sw + sx) * 2;
                    let uv_off = sw * sh * 2 + ((sy / 2) * sw + (sx & !1)) * 2;
                    let y_val = u16::from_le_bytes([data[y_off], data[y_off + 1]]);
                    let u_val = u16::from_le_bytes([data[uv_off], data[uv_off + 1]]);
                    let v_val = u16::from_le_bytes([data[uv_off + 2], data[uv_off + 3]]);
                    ycbcr10_msb_to_rgb(y_val, u_val, v_val, kr, kg, kb)
                }
                PixelFormat::Yuyv => {
                    let base = (sy * sw + (sx & !1)) * 2;
                    let y_val = data[base + if sx & 1 == 0 { 0 } else { 2 }];
                    ycbcr8_to_rgb(y_val, data[base + 1], data[base + 3], kr, kg, kb)
                }
                PixelFormat::Uyvy => {
                    let base = (sy * sw + (sx & !1)) * 2;
                    let y_val = data[base + if sx & 1 == 0 { 1 } else { 3 }];
                    ycbcr8_to_rgb(y_val, data[base], data[base + 2], kr, kg, kb)
                }
                PixelFormat::Mjpeg => unreachable!(),
            };
            let dst = (dst_row + off_x + x) * 4;
            out[dst..dst + 3].copy_from_slice(&rgb);
            out[dst + 3] = 255;
        }
    }
    Some(out)
}

/// Convert raw BGRA/NV12/P010/YUYV/UYVY pixels directly into planar I420 (8-bit Y, U, V) planes.
#[allow(clippy::too_many_arguments)]
pub fn frame_to_i420(
    data: &[u8],
    w: u32,
    h: u32,
    fmt: PixelFormat,
    colour: ColourSpace,
    y_dst: &mut [u8],
    u_dst: &mut [u8],
    v_dst: &mut [u8],
) -> bool {
    if w == 0 || h == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2) {
        return false;
    }
    let sw = w as usize;
    let sh = h as usize;
    let y_len = sw * sh;
    let c_len = y_len / 4;
    if y_dst.len() < y_len || u_dst.len() < c_len || v_dst.len() < c_len {
        return false;
    }
    if fmt == PixelFormat::Mjpeg || data.len() < fmt.buffer_bytes(w, h) {
        return false;
    }
    match fmt {
        PixelFormat::Nv12 => {
            y_dst[..y_len].copy_from_slice(&data[..y_len]);
            for (i, uv) in data[y_len..y_len + c_len * 2].chunks_exact(2).enumerate() {
                u_dst[i] = uv[0];
                v_dst[i] = uv[1];
            }
            true
        }
        PixelFormat::P010 => {
            for i in 0..y_len {
                let v16 = u16::from_le_bytes([data[i * 2], data[i * 2 + 1]]);
                y_dst[i] = (v16 >> 8) as u8;
            }
            let uv_off = y_len * 2;
            for i in 0..c_len {
                let base = uv_off + i * 4;
                let u16v = u16::from_le_bytes([data[base], data[base + 1]]);
                let v16v = u16::from_le_bytes([data[base + 2], data[base + 3]]);
                u_dst[i] = (u16v >> 8) as u8;
                v_dst[i] = (v16v >> 8) as u8;
            }
            true
        }
        PixelFormat::Yuyv | PixelFormat::Uyvy => {
            let uyvy = fmt == PixelFormat::Uyvy;
            for row in 0..sh {
                let src_row = row * sw * 2;
                let dst_y = row * sw;
                for x in (0..sw).step_by(2) {
                    let s = src_row + x * 2;
                    let (y0, u, y1, v) = if uyvy {
                        (data[s + 1], data[s], data[s + 3], data[s + 2])
                    } else {
                        (data[s], data[s + 1], data[s + 2], data[s + 3])
                    };
                    y_dst[dst_y + x] = y0;
                    y_dst[dst_y + x + 1] = y1;
                    if row & 1 == 0 {
                        let s_next = s + sw * 2;
                        let (u2, v2) = if uyvy {
                            (data[s_next], data[s_next + 2])
                        } else {
                            (data[s_next + 1], data[s_next + 3])
                        };
                        let ci = (row / 2) * (sw / 2) + (x / 2);
                        u_dst[ci] = ((u16::from(u) + u16::from(u2)) / 2) as u8;
                        v_dst[ci] = ((u16::from(v) + u16::from(v2)) / 2) as u8;
                    }
                }
            }
            true
        }
        PixelFormat::Bgra => {
            let (kr, kg, kb) = yuv_coefficients(colour);
            for row in 0..sh {
                for x in 0..sw {
                    let s = (row * sw + x) * 4;
                    let [yy, _, _] = rgb_to_ycbcr8(data[s + 2], data[s + 1], data[s], kr, kg, kb);
                    y_dst[row * sw + x] = yy;
                }
            }
            for row in (0..sh).step_by(2) {
                for x in (0..sw).step_by(2) {
                    let mut r = 0u32;
                    let mut g = 0u32;
                    let mut b = 0u32;
                    for idx in [
                        row * sw + x,
                        row * sw + x + 1,
                        (row + 1) * sw + x,
                        (row + 1) * sw + x + 1,
                    ] {
                        let s = idx * 4;
                        b += u32::from(data[s]);
                        g += u32::from(data[s + 1]);
                        r += u32::from(data[s + 2]);
                    }
                    let [_, cb, cr] = rgb_to_ycbcr8(
                        ((r + 2) / 4) as u8,
                        ((g + 2) / 4) as u8,
                        ((b + 2) / 4) as u8,
                        kr,
                        kg,
                        kb,
                    );
                    let ci = (row / 2) * (sw / 2) + (x / 2);
                    u_dst[ci] = cb;
                    v_dst[ci] = cr;
                }
            }
            true
        }
        PixelFormat::Mjpeg => false,
    }
}

/// Convert raw BGRA/NV12/P010/YUYV/UYVY frames to tightly packed NV12 at target dimensions.
#[allow(clippy::too_many_arguments)]
pub fn frame_to_nv12(
    data: &[u8],
    src_w: u32,
    src_h: u32,
    fmt: PixelFormat,
    src_colour: ColourSpace,
    dst_w: u32,
    dst_h: u32,
    dst_colour: ColourSpace,
) -> Option<Vec<u8>> {
    if fmt == PixelFormat::Mjpeg || data.len() < fmt.buffer_bytes(src_w, src_h) {
        return None;
    }
    if fmt == PixelFormat::Nv12 && src_w == dst_w && src_h == dst_h && src_colour == dst_colour {
        let len = fmt.buffer_bytes(dst_w, dst_h);
        return Some(data[..len].to_vec());
    }
    let rgb = if fmt == PixelFormat::Bgra && src_w == dst_w && src_h == dst_h {
        let mut out = Vec::with_capacity((dst_w as usize) * (dst_h as usize) * 3);
        for px in data[..(src_w as usize) * (src_h as usize) * 4].chunks_exact(4) {
            out.extend_from_slice(&[px[2], px[1], px[0]]);
        }
        out
    } else {
        let rgba = frame_to_rgba_preview(data, src_w, src_h, fmt, src_colour, dst_w, dst_h)?;
        rgba.chunks_exact(4)
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect()
    };
    Some(rgb24_to_nv12(&rgb, dst_w, dst_h, dst_colour))
}

/// Convert raw frames to tightly packed 10-bit P010 at target dimensions.
#[allow(clippy::too_many_arguments)]
pub fn frame_to_p010(
    data: &[u8],
    src_w: u32,
    src_h: u32,
    fmt: PixelFormat,
    src_colour: ColourSpace,
    dst_w: u32,
    dst_h: u32,
    dst_colour: ColourSpace,
) -> Option<Vec<u8>> {
    if fmt == PixelFormat::Mjpeg || data.len() < fmt.buffer_bytes(src_w, src_h) {
        return None;
    }
    if fmt == PixelFormat::P010 && src_w == dst_w && src_h == dst_h && src_colour == dst_colour {
        let len = fmt.buffer_bytes(dst_w, dst_h);
        return Some(data[..len].to_vec());
    }
    let rgba = frame_to_rgba_preview(data, src_w, src_h, fmt, src_colour, dst_w, dst_h)?;
    let rgb: Vec<u8> = rgba
        .chunks_exact(4)
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect();
    Some(rgb24_to_p010(&rgb, dst_w, dst_h, dst_colour))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_rgb(w: u32, h: u32) -> Vec<u8> {
        let mut rgb = vec![0u8; (w as usize) * (h as usize) * 3];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let i = (y * w as usize + x) * 3;
                rgb[i] = ((x * 255) / w as usize) as u8;
                rgb[i + 1] = ((y * 255) / h as usize) as u8;
                rgb[i + 2] = if (x + y) & 1 == 0 { 180 } else { 60 };
            }
        }
        rgb
    }

    #[test]
    fn round_trip_conversions_at_720p_1080p_and_4k() {
        for (w, h) in [(1280u32, 720u32), (1920, 1080), (3840, 2160)] {
            // Solid saturated colour panel verifies exact Rec.709/2020 matrix recovery.
            let rgb = [64u8, 180, 110].repeat((w as usize) * (h as usize));
            for (fmt, colour) in [
                (PixelFormat::Nv12, ColourSpace::Rec709),
                (PixelFormat::Yuyv, ColourSpace::Rec709),
                (PixelFormat::Uyvy, ColourSpace::Rec709),
                (PixelFormat::P010, ColourSpace::Rec2020Hlg),
                (PixelFormat::Bgra, ColourSpace::Rec709),
            ] {
                let encoded = match fmt {
                    PixelFormat::Nv12 => rgb24_to_nv12(&rgb, w, h, colour),
                    PixelFormat::Yuyv => rgb24_to_yuyv(&rgb, w, h, colour),
                    PixelFormat::Uyvy => rgb24_to_uyvy(&rgb, w, h, colour),
                    PixelFormat::P010 => rgb24_to_p010(&rgb, w, h, colour),
                    PixelFormat::Bgra => rgb24_to_bgra(&rgb),
                    PixelFormat::Mjpeg => unreachable!(),
                };
                let preview = frame_to_rgba_preview(&encoded, w, h, fmt, colour, 640, 360).unwrap();
                assert_eq!(preview.len(), 640 * 360 * 4);
                let centre = &preview[(180 * 640 + 320) * 4..(180 * 640 + 320) * 4 + 4];
                assert!(
                    centre[0].abs_diff(64) <= 3,
                    "{fmt:?} {w}x{h} R={}",
                    centre[0]
                );
                assert!(
                    centre[1].abs_diff(180) <= 3,
                    "{fmt:?} {w}x{h} G={}",
                    centre[1]
                );
                assert!(
                    centre[2].abs_diff(110) <= 3,
                    "{fmt:?} {w}x{h} B={}",
                    centre[2]
                );
                assert_eq!(centre[3], 255);

                let y_len = (w as usize) * (h as usize);
                let mut y = vec![0u8; y_len];
                let mut u = vec![0u8; y_len / 4];
                let mut v = vec![0u8; y_len / 4];
                assert!(frame_to_i420(
                    &encoded, w, h, fmt, colour, &mut y, &mut u, &mut v
                ));
                assert!(y[0] > 100 && y[0] < 200);
            }
        }
    }

    #[test]
    fn scaler_preserves_dimensions_and_handles_aspect_mismatch() {
        let src = synthetic_rgb(1920, 1080);
        let scaled = scale_rgb24_to_rgba(&src, 1920, 1080, 640, 360);
        assert_eq!(scaled.len(), 640 * 360 * 4);
        assert!(scaled.chunks_exact(4).all(|px| px[3] == 255));

        // 4:3 onto 16:9 should keep pillarbox black borders on left/right.
        let src43 = [200u8, 120, 80].repeat(640 * 480);
        let pillar = scale_rgb24_to_rgba(&src43, 640, 480, 640, 360);
        assert_eq!(&pillar[0..4], &[0, 0, 0, 255]);
        let mid = &pillar[(180 * 640 + 320) * 4..(180 * 640 + 320) * 4 + 4];
        assert_eq!(mid, &[200, 120, 80, 255]);
    }
}

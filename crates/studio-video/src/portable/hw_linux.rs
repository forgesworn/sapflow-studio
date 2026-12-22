//! Safe wrapper around runtime-probed Linux VA-API / NVENC encoding.
use crate::hw::{EncodeConfig, HwBackend, pack_h264_annexb, pack_hevc_annexb};
use std::{ffi::c_void, ptr::NonNull};
use studio_stream::{Packet, Result, StreamCodec};

unsafe extern "C" {
    fn sf_linux_hw_open(
        width: u32,
        height: u32,
        fps_num: u32,
        fps_den: u32,
        bitrate_bps: u32,
        codec: u32,
        is_10bit: u32,
        out_backend: *mut u32,
    ) -> *mut c_void;
    fn sf_linux_hw_encode(
        enc: *mut c_void,
        plane_data: *const u8,
        plane_len: usize,
        pts_ms: u64,
        force_keyframe: u32,
        new_bitrate_bps: u32,
        out_buf: *mut u8,
        out_cap: usize,
    ) -> i32;
    fn sf_linux_hw_close(enc: *mut c_void);
}

const ENCODER_ERR: &str = "Hardware video encoder failed on Linux.";

pub(super) struct HwEncoder {
    native: NonNull<c_void>,
    backend: HwBackend,
    codec: StreamCodec,
    cached_vps: Option<Vec<u8>>,
    cached_sps: Option<Vec<u8>>,
    cached_pps: Option<Vec<u8>>,
    bitstream: Vec<u8>,
}

impl HwEncoder {
    pub fn open(cfg: EncodeConfig) -> Option<Self> {
        let mut backend_id = 0u32;
        let codec_id = match cfg.codec {
            StreamCodec::H264 => 0,
            StreamCodec::Hevc => 1,
        };
        // SAFETY: sf_linux_hw_open writes only out_backend on success and owns
        // all GPU/DRM handles behind the opaque pointer until sf_linux_hw_close.
        let native = NonNull::new(unsafe {
            sf_linux_hw_open(
                cfg.width,
                cfg.height,
                cfg.fps_num.max(1),
                cfg.fps_den.max(1),
                cfg.bitrate_bps.max(400_000),
                codec_id,
                u32::from(cfg.is_10bit),
                &mut backend_id,
            )
        })?;
        let backend = match backend_id {
            1 => HwBackend::Nvenc,
            2 => HwBackend::Vaapi,
            _ => {
                // SAFETY: balances successful open on invalid backend ID.
                unsafe { sf_linux_hw_close(native.as_ptr()) };
                return None;
            }
        };
        let cap = ((cfg.width as usize) * (cfg.height as usize) * 2).clamp(1024 * 1024, 16 << 20);
        Some(Self {
            native,
            backend,
            codec: cfg.codec,
            cached_vps: None,
            cached_sps: None,
            cached_pps: None,
            bitstream: vec![0u8; cap],
        })
    }

    pub const fn backend(&self) -> HwBackend {
        self.backend
    }

    pub fn encode(
        &mut self,
        yuv_tight: &[u8],
        pts_ms: u64,
        force_keyframe: bool,
        new_bitrate_bps: u32,
    ) -> Result<Option<Packet>> {
        // SAFETY: exclusive ownership of native handle and valid slice buffers.
        let len = unsafe {
            sf_linux_hw_encode(
                self.native.as_ptr(),
                yuv_tight.as_ptr(),
                yuv_tight.len(),
                pts_ms,
                u32::from(force_keyframe),
                new_bitrate_bps,
                self.bitstream.as_mut_ptr(),
                self.bitstream.len(),
            )
        };
        if len < 0 {
            return Err(ENCODER_ERR);
        }
        let n = len as usize;
        if n == 0 || n > self.bitstream.len() {
            return Ok(None);
        }
        let raw = &self.bitstream[..n];
        let pkt = match self.codec {
            StreamCodec::H264 => pack_h264_annexb(raw, &mut self.cached_sps, &mut self.cached_pps),
            StreamCodec::Hevc => pack_hevc_annexb(
                raw,
                &mut self.cached_vps,
                &mut self.cached_sps,
                &mut self.cached_pps,
            ),
        };
        Ok(pkt)
    }
}

impl Drop for HwEncoder {
    fn drop(&mut self) {
        // SAFETY: releases the handle opened by sf_linux_hw_open exactly once.
        unsafe { sf_linux_hw_close(self.native.as_ptr()) }
    }
}

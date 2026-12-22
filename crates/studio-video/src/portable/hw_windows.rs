//! Hardware H.264 / HEVC encoding via Windows Media Foundation MFTs
//! (NVENC, Intel QuickSync, AMD AMF, or Qualcomm) without extra DLLs.
use crate::ColourSpace;
use crate::hw::{EncodeConfig, HwBackend, pack_h264_annexb, pack_hevc_annexb};
use std::{collections::VecDeque, ffi::c_void, mem::ManuallyDrop, ptr, slice};
use studio_stream::{Packet, Result, StreamCodec};
use windows::Win32::{Media::MediaFoundation::*, System::Com::*};
use windows_core::{GUID, HRESULT, Interface};

const ENCODER_ERR: &str = "Hardware video encoder failed on Windows.";

#[repr(C)]
struct RawVariantUi4 {
    vt: u16,
    pad0: [u16; 3],
    val: u32,
    pad1: u32,
    extra: u64,
}

#[repr(C)]
struct RawCodecApiVtbl {
    base: windows_core::IUnknown_Vtbl,
    is_supported: unsafe extern "system" fn(*mut c_void, *const GUID) -> HRESULT,
    is_modifiable: unsafe extern "system" fn(*mut c_void, *const GUID) -> HRESULT,
    get_parameter_range: usize,
    get_parameter_values: usize,
    get_default_value: usize,
    get_value: usize,
    set_value: unsafe extern "system" fn(*mut c_void, *const GUID, *const RawVariantUi4) -> HRESULT,
}

fn codec_api_set_u32(transform: &IMFTransform, key: &GUID, value: u32) {
    // SAFETY: `ICodecAPI` is standard COM on Media Foundation encoders.
    unsafe {
        let Ok(api) = transform.cast::<ICodecAPI>() else {
            return;
        };
        if api.IsSupported(key).is_err() {
            return;
        }
        let raw = api.as_raw();
        let vtbl = &*(*(raw as *const *const RawCodecApiVtbl));
        let var = RawVariantUi4 {
            vt: 19, // VT_UI4
            pad0: [0; 3],
            val: value,
            pad1: 0,
            extra: 0,
        };
        let _ = (vtbl.set_value)(raw, key, &var);
    }
}

struct MfRuntime {
    com_init: bool,
}

impl MfRuntime {
    fn start() -> Option<Self> {
        // SAFETY: paired with Drop on this owner; runs on the encoder thread.
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let com_init = hr.is_ok();
            if hr.is_err() && hr.0 != 0x80010106_u32 as i32 {
                // Allow RPC_E_CHANGED_MODE if caller already initialised STA.
                return None;
            }
            if MFStartup(MF_VERSION, MFSTARTUP_FULL).is_err() {
                if com_init {
                    CoUninitialize();
                }
                return None;
            }
            Some(Self { com_init })
        }
    }
}

impl Drop for MfRuntime {
    fn drop(&mut self) {
        // SAFETY: balances MFStartup and CoInitializeEx on this thread.
        unsafe {
            let _ = MFShutdown();
            if self.com_init {
                CoUninitialize();
            }
        }
    }
}

fn build_video_type(subtype: GUID, cfg: &EncodeConfig, compressed: bool) -> Option<IMFMediaType> {
    // SAFETY: Media Foundation returns an owned IMFMediaType.
    unsafe {
        let mt = MFCreateMediaType().ok()?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok()?;
        mt.SetGUID(&MF_MT_SUBTYPE, &subtype).ok()?;
        mt.SetUINT64(
            &MF_MT_FRAME_SIZE,
            (u64::from(cfg.width) << 32) | u64::from(cfg.height),
        )
        .ok()?;
        mt.SetUINT64(
            &MF_MT_FRAME_RATE,
            (u64::from(cfg.fps_num.max(1)) << 32) | u64::from(cfg.fps_den.max(1)),
        )
        .ok()?;
        mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .ok()?;
        let (primaries, transfer, matrix) = match cfg.colour {
            ColourSpace::Rec709 => (
                MFVideoPrimaries_BT709.0 as u32,
                MFVideoTransFunc_709.0 as u32,
                MFVideoTransferMatrix_BT709.0 as u32,
            ),
            ColourSpace::Rec2020Hlg => (
                MFVideoPrimaries_BT2020.0 as u32,
                MFVideoTransFunc_HLG.0 as u32,
                MFVideoTransferMatrix_BT2020_10.0 as u32,
            ),
            ColourSpace::Rec2020Pq => (
                MFVideoPrimaries_BT2020.0 as u32,
                MFVideoTransFunc_2084.0 as u32,
                MFVideoTransferMatrix_BT2020_10.0 as u32,
            ),
        };
        let _ = mt.SetUINT32(&MF_MT_VIDEO_PRIMARIES, primaries);
        let _ = mt.SetUINT32(&MF_MT_TRANSFER_FUNCTION, transfer);
        let _ = mt.SetUINT32(&MF_MT_YUV_MATRIX, matrix);
        if compressed {
            mt.SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate_bps.max(400_000))
                .ok()?;
            if cfg.codec == StreamCodec::H264 {
                let _ = mt.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32);
            }
        }
        Some(mt)
    }
}

pub(super) struct HwEncoder {
    transform: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    _active: IMFActivate,
    _runtime: MfRuntime,
    cfg: EncodeConfig,
    provides_samples: bool,
    out_buf_size: u32,
    need_input_budget: u32,
    pending_output: VecDeque<Vec<u8>>,
    frame_duration_hns: i64,
    bitrate_bps: u32,
    cached_vps: Option<Vec<u8>>,
    cached_sps: Option<Vec<u8>>,
    cached_pps: Option<Vec<u8>>,
}

impl HwEncoder {
    pub fn open(cfg: EncodeConfig) -> Option<Self> {
        let runtime = MfRuntime::start()?;
        let in_subtype = if cfg.is_10bit {
            MFVideoFormat_P010
        } else {
            MFVideoFormat_NV12
        };
        let out_subtype = match cfg.codec {
            StreamCodec::H264 => MFVideoFormat_H264,
            StreamCodec::Hevc => MFVideoFormat_HEVC,
        };
        let in_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: in_subtype,
        };
        let out_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: out_subtype,
        };
        let flags = MFT_ENUM_FLAG_HARDWARE
            | MFT_ENUM_FLAG_SYNCMFT
            | MFT_ENUM_FLAG_ASYNCMFT
            | MFT_ENUM_FLAG_SORTANDFILTER;

        // SAFETY: MFTEnumEx writes a CoTaskMem-allocated array of Option<IMFActivate>.
        unsafe {
            let mut ptr: *mut Option<IMFActivate> = ptr::null_mut();
            let mut count = 0u32;
            if MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                flags,
                Some(&in_info),
                Some(&out_info),
                &mut ptr,
                &mut count,
            )
            .is_err()
                || ptr.is_null()
            {
                return None;
            }
            let activates: Vec<IMFActivate> = slice::from_raw_parts_mut(ptr, count as usize)
                .iter_mut()
                .filter_map(Option::take)
                .collect();
            CoTaskMemFree(Some(ptr.cast()));

            let in_type = build_video_type(in_subtype, &cfg, false)?;
            let out_type = build_video_type(out_subtype, &cfg, true)?;

            for activate in activates {
                let Ok(transform) = activate.ActivateObject::<IMFTransform>() else {
                    continue;
                };
                let mut events = None;
                if let Ok(attrs) = transform.GetAttributes()
                    && attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0
                {
                    if attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1).is_err() {
                        let _ = activate.ShutdownObject();
                        continue;
                    }
                    events = transform.cast::<IMFMediaEventGenerator>().ok();
                }
                if transform.SetOutputType(0, &out_type, 0).is_err() {
                    let _ = activate.ShutdownObject();
                    continue;
                }
                if transform.SetInputType(0, &in_type, 0).is_err() {
                    let _ = activate.ShutdownObject();
                    continue;
                }
                let Ok(stream_info) = transform.GetOutputStreamInfo(0) else {
                    let _ = activate.ShutdownObject();
                    continue;
                };
                let provides_samples =
                    (stream_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
                if transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                    .is_err()
                {
                    let _ = activate.ShutdownObject();
                    continue;
                }
                let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
                // Prefer CBR / mean bitrate where supported.
                codec_api_set_u32(&transform, &CODECAPI_AVEncCommonRateControlMode, 0);
                codec_api_set_u32(
                    &transform,
                    &CODECAPI_AVEncCommonMeanBitRate,
                    cfg.bitrate_bps.max(400_000),
                );
                let frame_duration_hns =
                    (10_000_000i64 * i64::from(cfg.fps_den.max(1))) / i64::from(cfg.fps_num.max(1));
                return Some(Self {
                    transform,
                    events,
                    _active: activate,
                    _runtime: runtime,
                    cfg,
                    provides_samples,
                    out_buf_size: stream_info.cbSize.max(512 * 1024),
                    need_input_budget: 0,
                    pending_output: VecDeque::new(),
                    frame_duration_hns,
                    bitrate_bps: cfg.bitrate_bps,
                    cached_vps: None,
                    cached_sps: None,
                    cached_pps: None,
                });
            }
            None
        }
    }

    pub const fn backend(&self) -> HwBackend {
        HwBackend::MediaFoundationHw
    }

    unsafe fn refresh_output_type(&mut self) -> bool {
        unsafe {
            let Ok(new_type) = self.transform.GetOutputAvailableType(0, 0) else {
                return false;
            };
            if self.transform.SetOutputType(0, &new_type, 0).is_err() {
                return false;
            }
            if let Ok(info) = self.transform.GetOutputStreamInfo(0) {
                self.provides_samples =
                    (info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
                self.out_buf_size = info.cbSize.max(512 * 1024);
            }
            true
        }
    }

    unsafe fn pull_output_annexb(&mut self) -> Result<Option<Vec<u8>>> {
        unsafe {
            for attempt in 0..2 {
                let out_sample_holder = if self.provides_samples {
                    None
                } else {
                    let s = MFCreateSample().map_err(|_| ENCODER_ERR)?;
                    let b = MFCreateMemoryBuffer(self.out_buf_size).map_err(|_| ENCODER_ERR)?;
                    s.AddBuffer(&b).map_err(|_| ENCODER_ERR)?;
                    Some(s)
                };
                let mut output = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(out_sample_holder),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let res = self.transform.ProcessOutput(0, &mut output, &mut status);
                let _ = ManuallyDrop::take(&mut output[0].pEvents);
                match res {
                    Ok(()) => {
                        let Some(out_sample) = ManuallyDrop::take(&mut output[0].pSample) else {
                            return Ok(None);
                        };
                        let out_buf = out_sample
                            .ConvertToContiguousBuffer()
                            .map_err(|_| ENCODER_ERR)?;
                        let mut out_ptr = ptr::null_mut();
                        let mut out_len = 0u32;
                        out_buf
                            .Lock(&mut out_ptr, None, Some(&mut out_len))
                            .map_err(|_| ENCODER_ERR)?;
                        let annexb = if !out_ptr.is_null() && out_len > 0 {
                            slice::from_raw_parts(out_ptr, out_len as usize).to_vec()
                        } else {
                            Vec::new()
                        };
                        let _ = out_buf.Unlock();
                        return Ok((!annexb.is_empty()).then_some(annexb));
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE && attempt == 0 => {
                        let _ = ManuallyDrop::take(&mut output[0].pSample);
                        if !self.refresh_output_type() {
                            return Err(ENCODER_ERR);
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        let _ = ManuallyDrop::take(&mut output[0].pSample);
                        return Ok(None);
                    }
                    Err(_) => {
                        let _ = ManuallyDrop::take(&mut output[0].pSample);
                        return Err(ENCODER_ERR);
                    }
                }
            }
            Ok(None)
        }
    }

    unsafe fn drain_async_events(&mut self, need_input: bool) -> Result<()> {
        unsafe {
            let mut did_wait = false;
            for _ in 0..32 {
                let Some(events) = &self.events else { break };
                let flag = if need_input && self.need_input_budget == 0 && !did_wait {
                    did_wait = true;
                    MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)
                } else {
                    MF_EVENT_FLAG_NO_WAIT
                };
                match events.GetEvent(flag) {
                    Ok(ev) => {
                        let kind = ev.GetType().map_err(|_| ENCODER_ERR)?;
                        if kind == METransformNeedInput.0 as u32 {
                            self.need_input_budget += 1;
                        } else if kind == METransformHaveOutput.0 as u32
                            && let Some(bytes) = self.pull_output_annexb()?
                        {
                            self.pending_output.push_back(bytes);
                        }
                    }
                    Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                    Err(_) => return Err(ENCODER_ERR),
                }
            }
            Ok(())
        }
    }

    pub fn encode(
        &mut self,
        yuv_tight: &[u8],
        pts_ms: u64,
        force_keyframe: bool,
        new_bitrate_bps: u32,
    ) -> Result<Option<Packet>> {
        if new_bitrate_bps > 0 && new_bitrate_bps != self.bitrate_bps {
            self.bitrate_bps = new_bitrate_bps;
            codec_api_set_u32(
                &self.transform,
                &CODECAPI_AVEncCommonMeanBitRate,
                new_bitrate_bps,
            );
        }
        if force_keyframe {
            codec_api_set_u32(&self.transform, &CODECAPI_AVEncVideoForceKeyFrame, 1);
        }
        // SAFETY: all MF objects stay confined to this thread and encode call.
        let annexb = unsafe {
            let sample = MFCreateSample().map_err(|_| ENCODER_ERR)?;
            let buf_len = u32::try_from(yuv_tight.len()).map_err(|_| ENCODER_ERR)?;
            let buffer = MFCreateMemoryBuffer(buf_len).map_err(|_| ENCODER_ERR)?;
            let mut locked = ptr::null_mut();
            buffer
                .Lock(&mut locked, None, None)
                .map_err(|_| ENCODER_ERR)?;
            ptr::copy_nonoverlapping(yuv_tight.as_ptr(), locked, yuv_tight.len());
            buffer.Unlock().map_err(|_| ENCODER_ERR)?;
            buffer.SetCurrentLength(buf_len).map_err(|_| ENCODER_ERR)?;
            sample.AddBuffer(&buffer).map_err(|_| ENCODER_ERR)?;
            sample
                .SetSampleTime((pts_ms as i64) * 10_000)
                .map_err(|_| ENCODER_ERR)?;
            sample
                .SetSampleDuration(self.frame_duration_hns)
                .map_err(|_| ENCODER_ERR)?;

            if self.events.is_some() {
                self.drain_async_events(true)?;
                if self.need_input_budget > 0 {
                    self.need_input_budget -= 1;
                    match self.transform.ProcessInput(0, &sample, 0) {
                        Ok(()) => {}
                        Err(e) if e.code() == MF_E_NOTACCEPTING => {}
                        Err(_) => return Err(ENCODER_ERR),
                    }
                }
                self.drain_async_events(false)?;
                self.pending_output.pop_front()
            } else {
                self.transform
                    .ProcessInput(0, &sample, 0)
                    .map_err(|_| ENCODER_ERR)?;
                self.pull_output_annexb()?
            }
        };

        let Some(annexb) = annexb else {
            return Ok(None);
        };
        let pkt = match self.cfg.codec {
            StreamCodec::H264 => {
                pack_h264_annexb(&annexb, &mut self.cached_sps, &mut self.cached_pps)
            }
            StreamCodec::Hevc => pack_hevc_annexb(
                &annexb,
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
        // SAFETY: shuts down the MFT and releases activation object cleanly.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self._active.ShutdownObject();
        }
    }
}

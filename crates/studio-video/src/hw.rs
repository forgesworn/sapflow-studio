//! Cross-platform hardware encoder configuration and ISO/IEC 14496-15
//! (`avcC` / `hvcC`) Annex-B bitstream packing shared across Linux, Windows,
//! and host tests.
#![allow(dead_code)]

use crate::ColourSpace;
use studio_stream::{Packet, StreamCodec};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HwBackend {
    Vaapi,
    Nvenc,
    MediaFoundationHw,
    SoftwareOpenH264,
}

impl HwBackend {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Vaapi => "VAAPI",
            Self::Nvenc => "NVENC",
            Self::MediaFoundationHw => "Media Foundation HW",
            Self::SoftwareOpenH264 => "OpenH264",
        }
    }

    pub const fn is_hardware(self) -> bool {
        !matches!(self, Self::SoftwareOpenH264)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodeConfig {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub bitrate_bps: u32,
    pub codec: StreamCodec,
    pub is_10bit: bool,
    pub colour: ColourSpace,
}

/// Split an Annex-B H.264 or HEVC byte stream into individual NAL units
/// (supporting both 3-byte `00 00 01` and 4-byte `00 00 00 01` start codes).
pub fn split_annexb_nals(bitstream: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0usize;
    while i + 2 < bitstream.len() {
        if bitstream[i] == 0 && bitstream[i + 1] == 0 {
            if bitstream[i + 2] == 1 {
                starts.push((i, i + 3));
                i += 3;
                continue;
            }
            if i + 3 < bitstream.len() && bitstream[i + 2] == 0 && bitstream[i + 3] == 1 {
                starts.push((i, i + 4));
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    let mut nals = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let (_, body) = starts[idx];
        let end = starts
            .get(idx + 1)
            .map_or(bitstream.len(), |(next_sc, _)| *next_sc);
        if body < end {
            nals.push(&bitstream[body..end]);
        }
    }
    nals
}

/// Pack an H.264 Annex-B access unit into 4-byte length-prefixed AVCC samples,
/// attaching `avcC` on IDR keyframes when SPS/PPS are present or cached.
pub fn pack_h264_annexb(
    annexb: &[u8],
    cached_sps: &mut Option<Vec<u8>>,
    cached_pps: &mut Option<Vec<u8>>,
) -> Option<Packet> {
    let nals = split_annexb_nals(annexb);
    if nals.is_empty() {
        return None;
    }
    let mut idr = false;
    let mut data = Vec::with_capacity(annexb.len());
    for nal in nals {
        if nal.is_empty() {
            continue;
        }
        match nal[0] & 31 {
            7 => *cached_sps = Some(nal.to_vec()),
            8 => *cached_pps = Some(nal.to_vec()),
            kind @ (1..=5) => {
                idr |= kind == 5;
                let len = u32::try_from(nal.len()).ok()?;
                data.extend_from_slice(&len.to_be_bytes());
                data.extend_from_slice(nal);
            }
            _ => (),
        }
    }
    if data.is_empty() {
        return None;
    }
    let avcc = if idr {
        let sps = cached_sps.as_deref().filter(|s| s.len() >= 4)?;
        let pps = cached_pps.as_deref().filter(|p| !p.is_empty())?;
        let mut config = Vec::with_capacity(11 + sps.len() + pps.len());
        config.extend_from_slice(&[1, sps[1], sps[2], sps[3], 0xff, 0xe1]);
        config.extend_from_slice(&u16::try_from(sps.len()).ok()?.to_be_bytes());
        config.extend_from_slice(sps);
        config.push(1);
        config.extend_from_slice(&u16::try_from(pps.len()).ok()?.to_be_bytes());
        config.extend_from_slice(pps);
        Some(config)
    } else {
        None
    };
    Some(Packet::Picture { data, avcc })
}

fn sps_rbsp_prefix(sps: &[u8], max_bytes: usize) -> Vec<u8> {
    let payload = sps.get(2..).unwrap_or(&[]);
    let mut out = Vec::with_capacity(max_bytes);
    let mut zeros = 0u8;
    for &b in payload {
        if zeros == 2 && b == 3 {
            zeros = 0;
            continue;
        }
        out.push(b);
        if out.len() >= max_bytes {
            break;
        }
        zeros = if b == 0 { zeros.saturating_add(1) } else { 0 };
    }
    out
}

/// Build an ISO/IEC 14496-15 `HEVCDecoderConfigurationRecord` (`hvcC`) from
/// raw VPS, SPS, and PPS NAL units (without Annex-B start codes).
pub fn build_hvcc(vps: &[u8], sps: &[u8], pps: &[u8]) -> Option<Vec<u8>> {
    if vps.len() < 2 || sps.len() < 4 || pps.len() < 2 {
        return None;
    }
    let rbsp = sps_rbsp_prefix(sps, 16);
    // Fallback profile bytes correspond to Main 8-bit Level 5.1 (4K60 compatible).
    let (ptl0, compat, constraints, level_idc) = if rbsp.len() >= 13 {
        (
            rbsp[1],
            [rbsp[2], rbsp[3], rbsp[4], rbsp[5]],
            [rbsp[6], rbsp[7], rbsp[8], rbsp[9], rbsp[10], rbsp[11]],
            rbsp[12],
        )
    } else {
        (1u8, [0x60, 0, 0, 0], [0xb0, 0, 0, 0, 0, 0], 153u8)
    };
    let is_main10 = (ptl0 & 0x1f) == 2;
    let bit_depth_field = if is_main10 { 0xfa } else { 0xf8 };

    let mut hvcc = Vec::with_capacity(23 + 3 * 5 + vps.len() + sps.len() + pps.len());
    hvcc.push(1); // configurationVersion
    hvcc.push(ptl0);
    hvcc.extend_from_slice(&compat);
    hvcc.extend_from_slice(&constraints);
    hvcc.push(level_idc);
    hvcc.extend_from_slice(&0xf000u16.to_be_bytes()); // min_spatial_segmentation_idc = 0
    hvcc.push(0xfc); // parallelismType = 0
    hvcc.push(0xfd); // chromaFormat = 1 (4:2:0)
    hvcc.push(bit_depth_field); // bitDepthLumaMinus8
    hvcc.push(bit_depth_field); // bitDepthChromaMinus8
    hvcc.extend_from_slice(&0u16.to_be_bytes()); // avgFrameRate
    hvcc.push(0x0f); // constantFrameRate=0, numTemporalLayers=1, temporalIdNested=1, lengthSizeMinusOne=3
    hvcc.push(3); // numOfArrays (VPS, SPS, PPS)

    for (nal_type, nal) in [(32u8, vps), (33u8, sps), (34u8, pps)] {
        hvcc.push(0x80 | nal_type);
        hvcc.extend_from_slice(&1u16.to_be_bytes());
        hvcc.extend_from_slice(&u16::try_from(nal.len()).ok()?.to_be_bytes());
        hvcc.extend_from_slice(nal);
    }
    Some(hvcc)
}

/// Pack an HEVC Annex-B access unit into 4-byte length-prefixed samples,
/// attaching `hvcC` on IRAP keyframes (BLA/IDR/CRA) when VPS/SPS/PPS are cached.
pub fn pack_hevc_annexb(
    annexb: &[u8],
    cached_vps: &mut Option<Vec<u8>>,
    cached_sps: &mut Option<Vec<u8>>,
    cached_pps: &mut Option<Vec<u8>>,
) -> Option<Packet> {
    let nals = split_annexb_nals(annexb);
    if nals.is_empty() {
        return None;
    }
    let mut irap = false;
    let mut data = Vec::with_capacity(annexb.len());
    for nal in nals {
        if nal.len() < 2 {
            continue;
        }
        let nal_type = (nal[0] >> 1) & 0x3f;
        match nal_type {
            32 => *cached_vps = Some(nal.to_vec()),
            33 => *cached_sps = Some(nal.to_vec()),
            34 => *cached_pps = Some(nal.to_vec()),
            0..=9 | 16..=21 => {
                irap |= (16..=21).contains(&nal_type);
                let len = u32::try_from(nal.len()).ok()?;
                data.extend_from_slice(&len.to_be_bytes());
                data.extend_from_slice(nal);
            }
            _ => (),
        }
    }
    if data.is_empty() {
        return None;
    }
    let hvcc = if irap {
        let vps = cached_vps.as_deref()?;
        let sps = cached_sps.as_deref()?;
        let pps = cached_pps.as_deref()?;
        Some(build_hvcc(vps, sps, pps)?)
    } else {
        None
    };
    Some(Packet::HevcPicture { data, hvcc })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_annexb_handles_3_and_4_byte_start_codes() {
        let stream = [
            0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, // 4-byte SPS
            0, 0, 1, 0x68, 0xee, 0x3c, // 3-byte PPS
            0, 0, 0, 1, 0x65, 0x88, 0x84, // 4-byte IDR
        ];
        let nals = split_annexb_nals(&stream);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], &[0x67, 0x64, 0x00, 0x28]);
        assert_eq!(nals[1], &[0x68, 0xee, 0x3c]);
        assert_eq!(nals[2], &[0x65, 0x88, 0x84]);
    }

    #[test]
    fn annexb_h264_extracts_avcc_on_idr_and_omits_on_delta() {
        let mut sps = None;
        let mut pps = None;
        let keyframe = [
            0, 0, 0, 1, 0x67, 0x64, 0x00, 0x29, 0xac, // SPS
            0, 0, 0, 1, 0x68, 0xeb, 0xe3, 0xcb, // PPS
            0, 0, 1, 0x65, 0xaa, 0xbb, 0xcc, // IDR
        ];
        let Packet::Picture { data, avcc } =
            pack_h264_annexb(&keyframe, &mut sps, &mut pps).expect("IDR packet")
        else {
            panic!("expected H.264 Picture");
        };
        let config = avcc.expect("avcC present on IDR");
        assert_eq!(&config[..4], &[1, 0x64, 0x00, 0x29]);
        assert_eq!(data, vec![0, 0, 0, 4, 0x65, 0xaa, 0xbb, 0xcc]);

        let delta = [0, 0, 0, 1, 0x41, 0x11, 0x22];
        let Packet::Picture { data, avcc } =
            pack_h264_annexb(&delta, &mut sps, &mut pps).expect("delta packet")
        else {
            panic!("expected H.264 Picture");
        };
        assert!(avcc.is_none());
        assert_eq!(data, vec![0, 0, 0, 3, 0x41, 0x11, 0x22]);
    }

    #[test]
    fn annexb_hevc_extracts_hvcc_on_idr_and_omits_on_trail() {
        let mut vps = None;
        let mut sps = None;
        let mut pps = None;
        // HEVC NAL types: 32 -> 0x40, 33 -> 0x42, 34 -> 0x44, 19 (IDR_W_RADL) -> 0x26, 1 (TRAIL_R) -> 0x02
        let keyframe = [
            0, 0, 0, 1, 0x40, 0x01, 0x0c, 0x01, // VPS
            0, 0, 0, 1, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x00, 0xb0, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x99, // SPS
            0, 0, 0, 1, 0x44, 0x01, 0xc1, 0x72, // PPS
            0, 0, 0, 1, 0x26, 0x01, 0xde, 0xad, 0xbe, 0xef, // IDR_W_RADL
        ];
        let Packet::HevcPicture { data, hvcc } =
            pack_hevc_annexb(&keyframe, &mut vps, &mut sps, &mut pps).expect("HEVC IDR")
        else {
            panic!("expected HEVC picture");
        };
        let config = hvcc.expect("hvcC on IRAP");
        assert_eq!(config[0], 1);
        assert_eq!(config[1], 0x01); // Main profile
        assert_eq!(config[12], 0x99); // Level 5.1 (153)
        assert_eq!(config[21] & 3, 3); // 4-byte length prefix
        assert_eq!(config[22], 3); // 3 parameter set arrays
        assert_eq!(data, vec![0, 0, 0, 6, 0x26, 0x01, 0xde, 0xad, 0xbe, 0xef]);

        let trail = [0, 0, 1, 0x02, 0x01, 0x55, 0x66];
        let Packet::HevcPicture { data, hvcc } =
            pack_hevc_annexb(&trail, &mut vps, &mut sps, &mut pps).expect("HEVC trail")
        else {
            panic!("expected HEVC picture");
        };
        assert!(hvcc.is_none());
        assert_eq!(data, vec![0, 0, 0, 4, 0x02, 0x01, 0x55, 0x66]);
    }
}

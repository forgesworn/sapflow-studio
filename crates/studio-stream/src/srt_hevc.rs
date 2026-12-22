//! Encrypted SRT caller carrying MPEG-TS with HEVC (stream_type 0x24)
//! and ADTS AAC-LC (stream_type 0x0F), or H.264 fallback (0x1B).
use super::{AacRate, Result, StreamCodec};
use sapflow_core::StreamPath;
use sapflow_srt::{
    Caller, CallerConfig, CallerEvent, SendConfig,
    crypto::{CryptoConfig, KeySize},
};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    time::{Duration, Instant},
};

const TS_PACKET: usize = 188;
const MAX_TS_PER_DATAGRAM: usize = 7; // 1316 bytes, standard SRT MTU
const PAT_PID: u16 = 0x0000;
const PMT_PID: u16 = 0x1000;
const VIDEO_PID: u16 = 0x0100;
const AUDIO_PID: u16 = 0x0101;
const STREAM_TYPE_H264: u8 = 0x1B;
const STREAM_TYPE_HEVC: u8 = 0x24;
const STREAM_TYPE_AAC: u8 = 0x0F;

/// Parse ISO/IEC 14496-15 `HEVCDecoderConfigurationRecord` parameter sets
/// (VPS/SPS/PPS) into Annex-B start-code NAL units.
pub fn hvcc_to_annex_b_params(hvcc: &[u8]) -> Option<Vec<u8>> {
    if hvcc.len() < 23 {
        return None;
    }
    let num_arrays = usize::from(hvcc[22]);
    let mut pos = 23usize;
    let mut out = Vec::new();
    for _ in 0..num_arrays {
        if pos + 3 > hvcc.len() {
            return None;
        }
        let num_nalus = usize::from(u16::from_be_bytes([hvcc[pos + 1], hvcc[pos + 2]]));
        pos += 3;
        for _ in 0..num_nalus {
            if pos + 2 > hvcc.len() {
                return None;
            }
            let len = usize::from(u16::from_be_bytes([hvcc[pos], hvcc[pos + 1]]));
            pos += 2;
            if pos + len > hvcc.len() || len == 0 {
                return None;
            }
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(&hvcc[pos..pos + len]);
            pos += len;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Convert length-prefixed NALU frames (4-byte big-endian lengths) to Annex B.
pub fn length_prefixed_to_annex_b(data: &[u8], nalu_len_size: usize) -> Option<Vec<u8>> {
    if nalu_len_size != 4 || data.is_empty() {
        return None;
    }
    let mut pos = 0usize;
    let mut out = Vec::with_capacity(data.len() + 16);
    while pos < data.len() {
        if pos + 4 > data.len() {
            return None;
        }
        let len =
            u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        pos += 4;
        if len == 0 || pos + len > data.len() {
            return None;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&data[pos..pos + len]);
        pos += len;
    }
    Some(out)
}

fn crc32_mpeg(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04c1_1db7
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn encode_pts(marker: u8, pts_90k: u64) -> [u8; 5] {
    let p = pts_90k & ((1u64 << 33) - 1);
    [
        (marker << 4) | ((((p >> 30) & 0x07) as u8) << 1) | 0x01,
        ((p >> 22) & 0xff) as u8,
        ((((p >> 15) & 0x7f) as u8) << 1) | 0x01,
        ((p >> 7) & 0xff) as u8,
        (((p & 0x7f) as u8) << 1) | 0x01,
    ]
}

fn adts_header(rate: AacRate, raw_len: usize) -> [u8; 7] {
    let frame_len = (raw_len + 7) & 0x1fff;
    let freq_idx: u8 = match rate {
        AacRate::Hz48000 => 3,
        AacRate::Hz44100 => 4,
    };
    let channels: u8 = 2;
    [
        0xff,
        0xf1,
        (1 << 6) | (freq_idx << 2) | (channels >> 2),
        ((channels & 0x03) << 6) | ((frame_len >> 11) as u8 & 0x03),
        ((frame_len >> 3) & 0xff) as u8,
        (((frame_len & 0x07) as u8) << 5) | 0x1f,
        0xfc,
    ]
}

pub struct TsHevcMuxer {
    codec: StreamCodec,
    rate: AacRate,
    pat_cc: u8,
    pmt_cc: u8,
    video_cc: u8,
    audio_cc: u8,
}

impl TsHevcMuxer {
    pub fn new(codec: StreamCodec, rate: AacRate) -> Self {
        Self {
            codec,
            rate,
            pat_cc: 0,
            pmt_cc: 0,
            video_cc: 0,
            audio_cc: 0,
        }
    }

    fn psi_packet(&mut self, pid: u16, section: &[u8]) -> [u8; TS_PACKET] {
        let cc = match pid {
            PAT_PID => &mut self.pat_cc,
            _ => &mut self.pmt_cc,
        };
        let mut pkt = [0xffu8; TS_PACKET];
        pkt[0] = 0x47;
        pkt[1] = 0x40 | ((pid >> 8) as u8 & 0x1f);
        pkt[2] = (pid & 0xff) as u8;
        pkt[3] = 0x10 | (*cc & 0x0f);
        *cc = (*cc + 1) & 0x0f;
        pkt[4] = 0; // pointer_field
        let n = section.len().min(TS_PACKET - 5 - 4);
        pkt[5..5 + n].copy_from_slice(&section[..n]);
        let crc = crc32_mpeg(&pkt[5..5 + n]);
        pkt[5 + n..5 + n + 4].copy_from_slice(&crc.to_be_bytes());
        pkt
    }

    pub fn pat_pmt_packets(&mut self) -> Vec<[u8; TS_PACKET]> {
        // PAT
        let pat = [
            0x00,
            0xb0,
            0x0d,
            0x00,
            0x01,
            0xc1,
            0x00,
            0x00,
            0x00,
            0x01,
            0xe0 | ((PMT_PID >> 8) as u8 & 0x1f),
            (PMT_PID & 0xff) as u8,
        ];
        // PMT: video + audio elementary streams
        let video_type = match self.codec {
            StreamCodec::Hevc => STREAM_TYPE_HEVC,
            StreamCodec::H264 => STREAM_TYPE_H264,
        };
        let pmt = [
            0x02,
            0xb0,
            23,
            0x00,
            0x01,
            0xc1,
            0x00,
            0x00,
            0xe0 | ((VIDEO_PID >> 8) as u8 & 0x1f),
            (VIDEO_PID & 0xff) as u8,
            0xf0,
            0x00,
            video_type,
            0xe0 | ((VIDEO_PID >> 8) as u8 & 0x1f),
            (VIDEO_PID & 0xff) as u8,
            0xf0,
            0x00,
            STREAM_TYPE_AAC,
            0xe0 | ((AUDIO_PID >> 8) as u8 & 0x1f),
            (AUDIO_PID & 0xff) as u8,
            0xf0,
            0x00,
        ];
        vec![
            self.psi_packet(PAT_PID, &pat),
            self.psi_packet(PMT_PID, &pmt),
        ]
    }

    fn pes_packets(&mut self, pid: u16, pes: &[u8], pcr_90k: Option<u64>) -> Vec<[u8; TS_PACKET]> {
        let cc = if pid == VIDEO_PID {
            &mut self.video_cc
        } else {
            &mut self.audio_cc
        };
        let mut out = Vec::new();
        let mut pos = 0usize;
        let mut first = true;
        while pos < pes.len() {
            let mut pkt = [0xffu8; TS_PACKET];
            pkt[0] = 0x47;
            pkt[1] = if first { 0x40 } else { 0x00 } | ((pid >> 8) as u8 & 0x1f);
            pkt[2] = (pid & 0xff) as u8;
            let mut hdr = 4usize;
            let need_pcr = first && pcr_90k.is_some();
            if need_pcr {
                let pcr = pcr_90k.unwrap();
                let payload_space = TS_PACKET - 4 - 8;
                let take = (pes.len() - pos).min(payload_space);
                let stuff = payload_space - take;
                pkt[3] = 0x30 | (*cc & 0x0f);
                pkt[4] = (7 + stuff) as u8;
                pkt[5] = 0x10; // PCR_flag
                pkt[6] = ((pcr >> 25) & 0xff) as u8;
                pkt[7] = ((pcr >> 17) & 0xff) as u8;
                pkt[8] = ((pcr >> 9) & 0xff) as u8;
                pkt[9] = ((pcr >> 1) & 0xff) as u8;
                pkt[10] = (((pcr & 1) as u8) << 7) | 0x7e;
                pkt[11] = 0x00;
                hdr = 12 + stuff;
            } else if pes.len() - pos < TS_PACKET - 4 {
                let take = pes.len() - pos;
                let stuff = (TS_PACKET - 4) - take;
                pkt[3] = 0x30 | (*cc & 0x0f);
                pkt[4] = (stuff - 1) as u8;
                if stuff >= 2 {
                    pkt[5] = 0x00;
                }
                hdr = 4 + stuff;
            } else {
                pkt[3] = 0x10 | (*cc & 0x0f);
            }
            *cc = (*cc + 1) & 0x0f;
            let take = TS_PACKET - hdr;
            pkt[hdr..hdr + take].copy_from_slice(&pes[pos..pos + take]);
            pos += take;
            first = false;
            out.push(pkt);
        }
        out
    }

    pub fn mux_video_annex_b(&mut self, ms: u64, keyframe: bool, annex_b: &[u8]) -> Vec<u8> {
        let mut pkts = if keyframe {
            self.pat_pmt_packets()
        } else {
            Vec::new()
        };
        let pts_90k = ms.saturating_mul(90);
        let mut es = Vec::with_capacity(annex_b.len() + 16);
        if self.codec == StreamCodec::Hevc {
            es.extend_from_slice(&[0, 0, 0, 1, 0x46, 0x01, 0x50]); // HEVC AUD
        } else {
            es.extend_from_slice(&[0, 0, 0, 1, 0x09, 0xf0]); // H.264 AUD
        }
        es.extend_from_slice(annex_b);

        let mut pes = Vec::with_capacity(14 + es.len());
        pes.extend_from_slice(&[0x00, 0x00, 0x01, 0xe0, 0x00, 0x00, 0x80, 0x80, 0x05]);
        pes.extend_from_slice(&encode_pts(0x02, pts_90k));
        pes.extend_from_slice(&es);
        pkts.extend(self.pes_packets(VIDEO_PID, &pes, keyframe.then_some(pts_90k)));
        let mut bytes = Vec::with_capacity(pkts.len() * TS_PACKET);
        for p in pkts {
            bytes.extend_from_slice(&p);
        }
        bytes
    }

    pub fn mux_aac(&mut self, ms: u64, raw_aac: &[u8]) -> Vec<u8> {
        let pts_90k = ms.saturating_mul(90);
        let adts = adts_header(self.rate, raw_aac.len());
        let pes_len = 8 + adts.len() + raw_aac.len();
        let declared_len = u16::try_from(pes_len).unwrap_or(0).to_be_bytes();
        let mut pes = Vec::with_capacity(14 + raw_aac.len());
        pes.extend_from_slice(&[
            0x00,
            0x00,
            0x01,
            0xc0,
            declared_len[0],
            declared_len[1],
            0x80,
            0x80,
            0x05,
        ]);
        pes.extend_from_slice(&encode_pts(0x02, pts_90k));
        pes.extend_from_slice(&adts);
        pes.extend_from_slice(raw_aac);
        let pkts = self.pes_packets(AUDIO_PID, &pes, None);
        let mut bytes = Vec::with_capacity(pkts.len() * TS_PACKET);
        for p in pkts {
            bytes.extend_from_slice(&p);
        }
        bytes
    }
}

/// Encrypted SRT caller configuration for HEVC/H.264 MPEG-TS transport.
#[derive(Clone)]
pub struct SrtStreamTarget {
    peer: SocketAddr,
    stream_id: String,
    crypto: Option<CryptoConfig>,
    pub codec: StreamCodec,
    pub rate: AacRate,
}

impl SrtStreamTarget {
    pub fn new(
        address: &str,
        path: &str,
        passphrase: &str,
        codec: StreamCodec,
        rate: AacRate,
    ) -> Result<Self> {
        let peer = address
            .parse::<SocketAddr>()
            .map_err(|_| "Enter the SRT receiver's IP address and port.")?;
        let ip = peer.ip().to_canonical();
        if peer.port() == 0 || ip.is_unspecified() || ip.is_multicast() || ip == Ipv4Addr::BROADCAST
        {
            return Err("Enter the SRT receiver's IP address and port.");
        }
        let path =
            StreamPath::parse(path).ok_or("Use a valid live/event path without a stream key.")?;
        let stream_id = format!("publish:{}", path.as_path());
        let crypto = if passphrase.is_empty() && ip.is_loopback() {
            None
        } else {
            if !(10..=79).contains(&passphrase.len()) || passphrase.as_bytes().contains(&0) {
                return Err("Use an SRT passphrase of 10 to 79 bytes. Only loopback may omit it.");
            }
            if stream_id.contains(passphrase) {
                return Err("Keep the SRT passphrase out of the public path.");
            }
            Some(
                CryptoConfig::new(passphrase.as_bytes().to_vec(), KeySize::Aes128)
                    .map_err(|_| "Check the SRT passphrase.")?,
            )
        };
        Ok(Self {
            peer,
            stream_id,
            crypto,
            codec,
            rate,
        })
    }

    pub fn connect(self) -> Result<SrtStreamSender> {
        let config = CallerConfig {
            stream_id: self.stream_id,
            crypto: self.crypto,
            connect_timeout: Duration::from_secs(2),
            latency: Duration::from_millis(500),
            send: SendConfig {
                max_packets: 512,
                max_bytes: 2 << 20,
                ..Default::default()
            },
            ..Default::default()
        };
        let bind = if self.peer.is_ipv4() {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        } else {
            IpAddr::V6(Ipv6Addr::UNSPECIFIED)
        };
        let socket = UdpSocket::bind((bind, 0)).map_err(|_| "SRT bind failed.")?;
        socket
            .connect(self.peer)
            .map_err(|_| "SRT connect failed.")?;
        socket
            .set_nonblocking(true)
            .map_err(|_| "SRT socket setup failed.")?;
        let mut caller = Caller::new(config, self.peer, Instant::now())
            .map_err(|_| "Invalid SRT configuration.")?;
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut buf = [0u8; 2048];
        while !caller.is_connected() {
            if Instant::now() >= deadline {
                return Err("SRT handshake timed out.");
            }
            while let Some((_dst, bytes)) = caller.poll_transmit(Instant::now()) {
                let _ = socket.send(&bytes);
            }
            match socket.recv(&mut buf) {
                Ok(n) => caller.handle_datagram(Instant::now(), self.peer, &buf[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) =>
                {
                    caller.handle_timeout(Instant::now());
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(_) => return Err("SRT receive failed."),
            }
            while let Some(ev) = caller.poll_event() {
                if matches!(ev, CallerEvent::Closed { .. }) {
                    return Err("SRT connection closed during handshake.");
                }
            }
        }
        Ok(SrtStreamSender {
            socket,
            peer: self.peer,
            caller,
            muxer: TsHevcMuxer::new(self.codec, self.rate),
        })
    }
}

pub struct SrtStreamSender {
    socket: UdpSocket,
    peer: SocketAddr,
    caller: Caller,
    muxer: TsHevcMuxer,
}

impl SrtStreamSender {
    pub fn send_video_annex_b(&mut self, ms: u64, keyframe: bool, annex_b: &[u8]) -> Result<()> {
        let bytes = self.muxer.mux_video_annex_b(ms, keyframe, annex_b);
        self.enqueue_ts(&bytes)
    }

    pub fn send_aac(&mut self, ms: u64, raw_aac: &[u8]) -> Result<()> {
        let bytes = self.muxer.mux_aac(ms, raw_aac);
        self.enqueue_ts(&bytes)
    }

    pub fn pump(&mut self) -> Result<()> {
        let now = Instant::now();
        let mut buf = [0u8; 2048];
        while let Ok(n) = self.socket.recv(&mut buf) {
            self.caller.handle_datagram(now, self.peer, &buf[..n]);
        }
        self.caller.handle_timeout(now);
        while let Some((_dst, datagram)) = self.caller.poll_transmit(Instant::now()) {
            let _ = self.socket.send(&datagram);
        }
        while let Some(ev) = self.caller.poll_event() {
            if matches!(ev, CallerEvent::Closed { .. }) {
                return Err("SRT receiver closed the session.");
            }
        }
        Ok(())
    }

    pub fn finish(mut self, timeout: Duration) -> Result<()> {
        self.caller.stop(Instant::now());
        let until = Instant::now() + timeout;
        while Instant::now() < until && !self.caller.is_closed() {
            let _ = self.pump();
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    }

    fn enqueue_ts(&mut self, ts_bytes: &[u8]) -> Result<()> {
        for chunk in ts_bytes.chunks(MAX_TS_PER_DATAGRAM * TS_PACKET) {
            let _ = self.pump();
            self.caller
                .enqueue(Instant::now(), chunk.to_vec())
                .map_err(|_| "SRT send window full.")?;
            let _ = self.pump();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sapflow_srt::{Config, Event, Listener};

    #[test]
    fn encrypted_srt_delivers_hevc_and_aac_mpegts_and_rejects_unencrypted_remote() {
        // Non-loopback SRT must require a valid passphrase.
        assert!(
            SrtStreamTarget::new(
                "203.0.113.10:9000",
                "live/show",
                "",
                StreamCodec::Hevc,
                AacRate::Hz48000,
            )
            .is_err()
        );
        assert!(
            SrtStreamTarget::new(
                "203.0.113.10:9000",
                "live/show",
                "short",
                StreamCodec::Hevc,
                AacRate::Hz48000,
            )
            .is_err()
        );

        let srv_sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        srv_sock.set_nonblocking(true).unwrap();
        let srv_addr = srv_sock.local_addr().unwrap();
        let pass = "secret-concert-passphrase";

        let server = std::thread::spawn(move || {
            let mut listener = Listener::new(
                Config {
                    crypto: Some(
                        CryptoConfig::new(pass.as_bytes().to_vec(), KeySize::Aes128).unwrap(),
                    ),
                    max_connections: 2,
                    ..Default::default()
                },
                Instant::now(),
            );
            let mut buf = [0u8; 2048];
            let mut received = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(4);
            let mut closed = false;
            while Instant::now() < deadline && !closed {
                while let Ok((n, src)) = srv_sock.recv_from(&mut buf) {
                    listener.handle_datagram(Instant::now(), src, &buf[..n]);
                }
                listener.handle_timeout(Instant::now());
                while let Some((dst, pkt)) = listener.poll_transmit() {
                    let _ = srv_sock.send_to(&pkt, dst);
                }
                while let Some(ev) = listener.poll_event() {
                    match ev {
                        Event::Connect { id, stream_id, .. } => {
                            assert_eq!(stream_id.as_slice(), b"publish:live/event-hevc");
                            assert!(listener.accept(id, Instant::now()));
                        }
                        Event::Data { payload, .. } => received.extend_from_slice(&payload),
                        Event::Closed { .. } => {
                            closed = true;
                            break;
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            received
        });

        let target = SrtStreamTarget::new(
            &srv_addr.to_string(),
            "live/event-hevc",
            pass,
            StreamCodec::Hevc,
            AacRate::Hz48000,
        )
        .unwrap();
        let mut sender = target.connect().unwrap();

        let hvcc = [
            1u8, 1, 0x60, 0, 0, 0, 0xb0, 0, 0, 0, 0, 0, 120, 0xf0, 0, 0xfc, 0xfd, 0xf8, 0xf8, 0, 0,
            0x0f, 1, // 1 array (VPS)
            0x20, 0, 1, 0, 2, 0x40, 0x01,
        ];
        let mut annex_b = hvcc_to_annex_b_params(&hvcc).unwrap();
        let idr = length_prefixed_to_annex_b(&[0, 0, 0, 3, 0x26, 0x01, 0xaa], 4).unwrap();
        annex_b.extend_from_slice(&idr);
        sender.send_video_annex_b(0, true, &annex_b).unwrap();
        sender.send_aac(0, &[0x21, 0x10, 0x04]).unwrap();
        sender.finish(Duration::from_millis(300)).unwrap();

        let ts = server.join().unwrap();
        assert!(!ts.is_empty() && ts.len().is_multiple_of(TS_PACKET));
        // Must contain HEVC stream_type 0x24 and AAC stream_type 0x0F in PMT, plus VPS + IDR bytes.
        assert!(ts.windows(2).any(|w| w == [STREAM_TYPE_HEVC, 0xe1]));
        assert!(ts.windows(2).any(|w| w == [STREAM_TYPE_AAC, 0xe1]));
        assert!(ts.windows(6).any(|w| w == [0, 0, 0, 1, 0x40, 0x01]));
        assert!(ts.windows(7).any(|w| w == [0, 0, 0, 1, 0x26, 0x01, 0xaa]));
    }
}

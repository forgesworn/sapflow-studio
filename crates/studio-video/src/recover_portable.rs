//! Crash recovery for interrupted MKV and fragmented MP4/MOV recordings.
//! Streams complete clusters/fragments to a brand-new output file while leaving
//! the source recording untouched.

use crate::create_file;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
};

const ERR_INPUT: &str = "Choose a local MKV, MP4, or MOV file.";
const ERR_DEST: &str = "Choose a new name. Existing files are kept.";
const ERR_HEADER: &str = "Choose a Studio recording with a readable header.";
const ERR_WRITE: &str = "Could not save the copy. Check free space and choose a new name.";
const ERR_EMPTY: &str = "No complete Studio video fragments found. Keep the original.";

pub(crate) const ID_EBML: u32 = 0x1A45_DFA3;
pub(crate) const ID_SEGMENT: u32 = 0x1853_8067;
pub(crate) const ID_SEEK_HEAD: u32 = 0x114D_9B74;
pub(crate) const ID_INFO: u32 = 0x1549_A966;
pub(crate) const ID_TRACKS: u32 = 0x1654_AE6B;
pub(crate) const ID_TAGS: u32 = 0x1254_C367;
pub(crate) const ID_CUES: u32 = 0x1C53_BB6B;
pub(crate) const ID_CLUSTER: u32 = 0x1F43_B675;

pub(crate) const ID_TIMESCALE: u32 = 0x002A_D7B1;
pub(crate) const ID_TIMESTAMP: u32 = 0xE7;
const ID_BLOCK_GROUP: u32 = 0xA0;
const ID_SIMPLE_BLOCK: u32 = 0xA3;

pub(crate) struct RemoveOnDrop<'a> {
    pub path: &'a Path,
    pub keep: bool,
}

impl Drop for RemoveOnDrop<'_> {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_file(self.path);
        }
    }
}

/// Recover complete fragments/clusters without re-encoding. Leaves `source` untouched.
pub fn recover(source: &Path, destination: &Path) -> Result<u64, &'static str> {
    if !source.is_absolute() || !destination.is_absolute() {
        return Err(ERR_INPUT);
    }
    let ext = source
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let dst_ext = destination
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if !matches!(ext.as_deref(), Some("mkv" | "mp4" | "mov"))
        || !matches!(dst_ext.as_deref(), Some("mkv" | "mp4" | "mov"))
    {
        return Err(ERR_INPUT);
    }
    if !matches!(destination.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound) {
        return Err(ERR_DEST);
    }
    if !source.is_file() {
        return Err(ERR_HEADER);
    }
    let mut header = [0u8; 8];
    let mut reader = BufReader::new(File::open(source).map_err(|_| ERR_HEADER)?);
    if reader.read_exact(&mut header).is_err() {
        return Err(ERR_HEADER);
    }
    reader.seek(SeekFrom::Start(0)).map_err(|_| ERR_HEADER)?;
    let file_len = reader.get_ref().metadata().map_err(|_| ERR_HEADER)?.len();

    if header[..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        if ext.as_deref() != Some("mkv") || dst_ext.as_deref() != Some("mkv") {
            return Err("Choose a new .mkv destination for an MKV recording.");
        }
        recover_mkv(reader, file_len, destination)
    } else if matches!(&header[4..8], b"ftyp" | b"moov" | b"wide" | b"mdat") {
        if ext.as_deref() == Some("mkv") || dst_ext.as_deref() == Some("mkv") {
            return Err("Choose a new .mp4 or .mov destination for an MP4 recording.");
        }
        recover_fmp4(reader, file_len, destination)
    } else {
        Err(ERR_HEADER)
    }
}

pub(crate) fn copy_span(
    src: &mut BufReader<File>,
    dst: &mut BufWriter<File>,
    offset: u64,
    len: u64,
) -> io::Result<()> {
    src.seek(SeekFrom::Start(offset))?;
    let mut buf = [0u8; 64 * 1024];
    let mut remaining = len;
    while remaining > 0 {
        let chunk = (remaining as usize).min(buf.len());
        src.read_exact(&mut buf[..chunk])?;
        dst.write_all(&buf[..chunk])?;
        remaining -= chunk as u64;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Matroska (EBML) streaming recovery
// ---------------------------------------------------------------------------

pub(crate) fn read_ebml_id<R: Read>(r: &mut R) -> io::Result<u32> {
    let mut first = [0u8; 1];
    r.read_exact(&mut first)?;
    let b0 = first[0];
    if b0 == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "zero EBML ID"));
    }
    let width = b0.leading_zeros() as usize + 1;
    if width > 4 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "wide EBML ID"));
    }
    let mut val = u32::from(b0);
    for _ in 1..width {
        let mut next = [0u8; 1];
        r.read_exact(&mut next)?;
        val = (val << 8) | u32::from(next[0]);
    }
    Ok(val)
}

pub(crate) fn read_ebml_size<R: Read>(r: &mut R) -> io::Result<Option<u64>> {
    let mut first = [0u8; 1];
    r.read_exact(&mut first)?;
    let b0 = first[0];
    if b0 == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "zero EBML size"));
    }
    let width = b0.leading_zeros() as usize + 1;
    if width > 8 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "wide EBML size"));
    }
    let mask = (1u8 << (8 - width)) - 1;
    let mut val = u64::from(b0 & mask);
    let mut all_ones = (b0 & mask) == mask;
    for _ in 1..width {
        let mut next = [0u8; 1];
        r.read_exact(&mut next)?;
        if next[0] != 0xFF {
            all_ones = false;
        }
        val = (val << 8) | u64::from(next[0]);
    }
    Ok((!all_ones).then_some(val))
}

pub(crate) fn parse_uint_be(bytes: &[u8]) -> u64 {
    let mut v = 0u64;
    for &b in bytes.iter().take(8) {
        v = (v << 8) | u64::from(b);
    }
    v
}

pub(crate) fn parse_info_timescale(payload: &[u8]) -> Option<u64> {
    let mut cur = io::Cursor::new(payload);
    let end = payload.len() as u64;
    while cur.position() < end {
        let id = read_ebml_id(&mut cur).ok()?;
        let sz = read_ebml_size(&mut cur).ok()??;
        let pos = cur.position();
        if pos + sz > end {
            return None;
        }
        if id == ID_TIMESCALE && (1..=8).contains(&sz) {
            let start = pos as usize;
            return Some(parse_uint_be(&payload[start..start + sz as usize]));
        }
        cur.set_position(pos + sz);
    }
    None
}

pub(crate) struct ClusterMeta {
    pub offset: u64,
    pub total_len: u64,
    pub ts: u64,
    pub has_video_keyframe: bool,
    pub has_block: bool,
}

pub(crate) fn inspect_cluster(
    src: &mut BufReader<File>,
    payload_start: u64,
    payload_len: u64,
) -> Option<(u64, bool, bool)> {
    let end = payload_start.checked_add(payload_len)?;
    src.seek(SeekFrom::Start(payload_start)).ok()?;
    let mut ts = 0u64;
    let mut has_ts = false;
    let mut has_block = false;
    let mut has_video_keyframe = false;
    while let Ok(pos) = src.stream_position() {
        if pos >= end {
            break;
        }
        let id = read_ebml_id(src).ok()?;
        let sz = read_ebml_size(src).ok()??;
        let child_start = src.stream_position().ok()?;
        let child_end = child_start.checked_add(sz)?;
        if child_end > end {
            return None;
        }
        match id {
            ID_TIMESTAMP if (1..=8).contains(&sz) => {
                let mut buf = [0u8; 8];
                src.read_exact(&mut buf[..sz as usize]).ok()?;
                ts = parse_uint_be(&buf[..sz as usize]);
                has_ts = true;
            }
            ID_SIMPLE_BLOCK if sz >= 4 => {
                has_block = true;
                let mut hdr = [0u8; 4];
                src.read_exact(&mut hdr).ok()?;
                // Track 1 (0x81) SimpleBlock keyframe bit (flags & 0x80).
                if hdr[0] == 0x81 && (hdr[3] & 0x80) != 0 {
                    has_video_keyframe = true;
                }
                src.seek(SeekFrom::Start(child_end)).ok()?;
            }
            ID_BLOCK_GROUP => {
                has_block = true;
                src.seek(SeekFrom::Start(child_end)).ok()?;
            }
            _ => {
                src.seek(SeekFrom::Start(child_end)).ok()?;
            }
        }
    }
    (has_ts && has_block).then_some((ts, has_video_keyframe, has_block))
}

pub(crate) fn ebml_hdr(out: &mut Vec<u8>, id: u32, size: usize) {
    let id_bytes = id.to_be_bytes();
    out.extend_from_slice(&id_bytes[(id.leading_zeros() / 8) as usize..]);
    out.extend_from_slice(&(0x1000_0000 | size as u32).to_be_bytes());
}

pub(crate) fn ebml_field(out: &mut Vec<u8>, id: u32, bytes: &[u8]) {
    ebml_hdr(out, id, bytes.len());
    out.extend_from_slice(bytes);
}

pub(crate) fn ebml_number(out: &mut Vec<u8>, id: u32, n: u64) {
    ebml_field(
        out,
        id,
        &n.to_be_bytes()[((n.leading_zeros() / 8) as usize).min(7)..],
    );
}

pub(crate) fn ebml_group(out: &mut Vec<u8>, id: u32, append: impl FnOnce(&mut Vec<u8>)) {
    ebml_hdr(out, id, 0);
    let start = out.len();
    append(out);
    let size = out.len() - start;
    out[start - 4..start].copy_from_slice(&(0x1000_0000 | size as u32).to_be_bytes());
}

fn mkv_seek_head(cues_rel: u64) -> Vec<u8> {
    let mut data = Vec::new();
    ebml_group(&mut data, ID_SEEK_HEAD, |out| {
        ebml_group(out, 0x4DBB, |out| {
            ebml_field(out, 0x53AB, &ID_CUES.to_be_bytes());
            ebml_field(out, 0x53AC, &cues_rel.to_be_bytes());
        });
    });
    data
}

fn recover_mkv(
    mut reader: BufReader<File>,
    file_len: u64,
    destination: &Path,
) -> Result<u64, &'static str> {
    let Ok(ebml_id) = read_ebml_id(&mut reader) else {
        return Err(ERR_HEADER);
    };
    let Ok(Some(ebml_sz)) = read_ebml_size(&mut reader) else {
        return Err(ERR_HEADER);
    };
    if ebml_id != ID_EBML {
        return Err(ERR_HEADER);
    }
    let seg_header_pos = reader
        .stream_position()
        .map_err(|_| ERR_HEADER)?
        .checked_add(ebml_sz)
        .ok_or(ERR_HEADER)?;
    if seg_header_pos >= file_len {
        return Err(ERR_HEADER);
    }
    reader
        .seek(SeekFrom::Start(seg_header_pos))
        .map_err(|_| ERR_HEADER)?;
    let Ok(seg_id) = read_ebml_id(&mut reader) else {
        return Err(ERR_HEADER);
    };
    let Ok(seg_size) = read_ebml_size(&mut reader) else {
        return Err(ERR_HEADER);
    };
    if seg_id != ID_SEGMENT {
        return Err(ERR_HEADER);
    }
    let seg_data_start = reader.stream_position().map_err(|_| ERR_HEADER)?;
    let seg_end = seg_size
        .and_then(|s| seg_data_start.checked_add(s))
        .map_or(file_len, |end| end.min(file_len));

    let mut tick_ns = 1_000_000u64;
    let mut tracks_raw: Option<Vec<u8>> = None;
    let mut clusters: Vec<ClusterMeta> = Vec::new();

    while let Ok(pos) = reader.stream_position() {
        if pos >= seg_end {
            break;
        }
        let Ok(id) = read_ebml_id(&mut reader) else {
            break;
        };
        let Ok(Some(sz)) = read_ebml_size(&mut reader) else {
            break;
        };
        let Ok(payload_start) = reader.stream_position() else {
            break;
        };
        let Some(elem_end) = payload_start.checked_add(sz) else {
            break;
        };
        if elem_end > seg_end {
            break;
        }
        match id {
            ID_INFO => {
                if sz <= 1024 * 1024 {
                    let mut buf = vec![0u8; sz as usize];
                    if reader.read_exact(&mut buf).is_err() {
                        break;
                    }
                    if let Some(ts) = parse_info_timescale(&buf) {
                        tick_ns = ts.max(1);
                    }
                } else if reader.seek(SeekFrom::Start(elem_end)).is_err() {
                    break;
                }
            }
            ID_TRACKS => {
                if sz <= 1024 * 1024 {
                    let mut raw = Vec::new();
                    ebml_hdr(&mut raw, ID_TRACKS, sz as usize);
                    let hdr_len = raw.len();
                    raw.resize(hdr_len + sz as usize, 0);
                    if reader.read_exact(&mut raw[hdr_len..]).is_err() {
                        break;
                    }
                    tracks_raw = Some(raw);
                } else if reader.seek(SeekFrom::Start(elem_end)).is_err() {
                    break;
                }
            }
            ID_CLUSTER => {
                if let Some((ts, has_video_keyframe, has_block)) =
                    inspect_cluster(&mut reader, payload_start, sz)
                {
                    clusters.push(ClusterMeta {
                        offset: pos,
                        total_len: elem_end - pos,
                        ts,
                        has_video_keyframe,
                        has_block,
                    });
                } else {
                    break;
                }
                if reader.seek(SeekFrom::Start(elem_end)).is_err() {
                    break;
                }
            }
            _ => {
                if reader.seek(SeekFrom::Start(elem_end)).is_err() {
                    break;
                }
            }
        }
    }

    let Some(tracks_bytes) = tracks_raw else {
        return Err(ERR_EMPTY);
    };
    if clusters.is_empty() || !clusters.iter().any(|c| c.has_block) {
        return Err(ERR_EMPTY);
    }

    let step_ticks = clusters
        .windows(2)
        .filter_map(|w| w[1].ts.checked_sub(w[0].ts))
        .find(|&d| d > 0)
        .unwrap_or((33_333_333 / tick_ns).max(1));
    let total_ticks = clusters
        .last()
        .unwrap()
        .ts
        .saturating_add(step_ticks)
        .saturating_sub(clusters[0].ts);
    let duration_ms = ((u128::from(total_ticks) * u128::from(tick_ns)) / 1_000_000).max(1) as u64;

    let mut guard = RemoveOnDrop {
        path: destination,
        keep: false,
    };
    let file = create_file(destination).map_err(|_| ERR_WRITE)?;
    let mut out = BufWriter::new(file);

    let mut hdr = Vec::new();
    ebml_group(&mut hdr, ID_EBML, |out| {
        ebml_number(out, 0x4286, 1);
        ebml_number(out, 0x42F7, 1);
        ebml_number(out, 0x42F2, 4);
        ebml_number(out, 0x42F3, 8);
        ebml_field(out, 0x4282, b"matroska");
        ebml_number(out, 0x4287, 4);
        ebml_number(out, 0x4285, 2);
    });
    hdr.extend_from_slice(&[
        0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    ]);
    let out_seg_start = hdr.len() as u64;
    let seek_placeholder_len = mkv_seek_head(0).len();
    ebml_field(&mut hdr, 0xEC, &vec![0u8; seek_placeholder_len - 5]);
    let mut dur_field = Vec::new();
    ebml_field(&mut dur_field, 0x4489, &0f64.to_be_bytes());
    ebml_group(&mut hdr, ID_INFO, |out| {
        ebml_number(out, ID_TIMESCALE, tick_ns);
        ebml_field(out, 0x4D80, b"Sapflow Studio");
        ebml_field(out, 0x5741, b"Sapflow Studio");
        ebml_field(out, 0xEC, &vec![0u8; dur_field.len() - 5]);
    });
    let out_dur_pos = (hdr.len() - dur_field.len()) as u64;
    hdr.extend_from_slice(&tracks_bytes);
    out.write_all(&hdr).map_err(|_| ERR_WRITE)?;

    let mut rel_pos = hdr.len() as u64 - out_seg_start;
    let mut cues = Vec::new();
    let cue_gap_ticks = (1_000_000_000 / tick_ns).max(1);
    let mut next_cue_ts = 0u64;
    let any_keyframe = clusters.iter().any(|c| c.has_video_keyframe);

    for (idx, c) in clusters.iter().enumerate() {
        let should_cue = (any_keyframe && c.has_video_keyframe && c.ts >= next_cue_ts)
            || (!any_keyframe && idx == 0);
        if should_cue {
            ebml_group(&mut cues, 0xBB, |out| {
                ebml_number(out, 0xB3, c.ts);
                ebml_group(out, 0xB7, |out| {
                    ebml_number(out, 0xF7, 1);
                    ebml_number(out, 0xF1, rel_pos);
                });
            });
            next_cue_ts = c.ts.saturating_add(cue_gap_ticks);
        }
        copy_span(&mut reader, &mut out, c.offset, c.total_len).map_err(|_| ERR_WRITE)?;
        rel_pos += c.total_len;
    }

    let mut cues_hdr = Vec::new();
    ebml_hdr(&mut cues_hdr, ID_CUES, cues.len());
    out.write_all(&cues_hdr).map_err(|_| ERR_WRITE)?;
    out.write_all(&cues).map_err(|_| ERR_WRITE)?;
    out.flush().map_err(|_| ERR_WRITE)?;

    out.seek(SeekFrom::Start(out_seg_start))
        .map_err(|_| ERR_WRITE)?;
    out.write_all(&mkv_seek_head(rel_pos))
        .map_err(|_| ERR_WRITE)?;
    let mut dur_patch = Vec::new();
    ebml_field(&mut dur_patch, 0x4489, &(total_ticks as f64).to_be_bytes());
    out.seek(SeekFrom::Start(out_dur_pos))
        .map_err(|_| ERR_WRITE)?;
    out.write_all(&dur_patch).map_err(|_| ERR_WRITE)?;
    out.flush().map_err(|_| ERR_WRITE)?;
    out.get_ref().sync_all().map_err(|_| ERR_WRITE)?;
    guard.keep = true;
    Ok(duration_ms)
}

// ---------------------------------------------------------------------------
// Fragmented MP4 / MOV recovery
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct BoxHeader {
    offset: u64,
    header_len: u64,
    size: u64,
    kind: [u8; 4],
}

fn read_box_header(src: &mut BufReader<File>, offset: u64, limit: u64) -> Option<BoxHeader> {
    if limit.saturating_sub(offset) < 8 {
        return None;
    }
    src.seek(SeekFrom::Start(offset)).ok()?;
    let mut head = [0u8; 8];
    src.read_exact(&mut head).ok()?;
    let size32 = u32::from_be_bytes(head[0..4].try_into().ok()?);
    let kind: [u8; 4] = head[4..8].try_into().ok()?;
    let (header_len, size) = if size32 == 1 {
        if limit.saturating_sub(offset) < 16 {
            return None;
        }
        let mut ext = [0u8; 8];
        src.read_exact(&mut ext).ok()?;
        (16u64, u64::from_be_bytes(ext))
    } else if size32 == 0 {
        return None;
    } else {
        (8u64, u64::from(size32))
    };
    if size < header_len || offset.checked_add(size)? > limit {
        return None;
    }
    Some(BoxHeader {
        offset,
        header_len,
        size,
        kind,
    })
}

struct Mp4Timing {
    timescales: HashMap<u32, u32>,
    trex_default_duration: HashMap<u32, u32>,
}

fn parse_moov_timing(moov: &[u8]) -> Mp4Timing {
    let mut timing = Mp4Timing {
        timescales: HashMap::new(),
        trex_default_duration: HashMap::new(),
    };
    fn walk_boxes(buf: &[u8], mut on_box: impl FnMut([u8; 4], &[u8])) {
        let mut pos = 0usize;
        while pos + 8 <= buf.len() {
            let size32 = u32::from_be_bytes(buf[pos..pos + 4].try_into().unwrap()) as usize;
            let kind: [u8; 4] = buf[pos + 4..pos + 8].try_into().unwrap();
            let (hdr, size) = if size32 == 1 && pos + 16 <= buf.len() {
                (
                    16usize,
                    u64::from_be_bytes(buf[pos + 8..pos + 16].try_into().unwrap()) as usize,
                )
            } else {
                (8usize, size32)
            };
            if size < hdr || pos + size > buf.len() {
                break;
            }
            on_box(kind, &buf[pos + hdr..pos + size]);
            pos += size;
        }
    }

    walk_boxes(moov, |kind, payload| {
        if &kind == b"trak" {
            let mut track_id = None;
            let mut timescale = None;
            walk_boxes(payload, |tk_kind, tk_payload| {
                if &tk_kind == b"tkhd" && tk_payload.len() >= 24 {
                    let ver = tk_payload[0];
                    let off = if ver == 1 { 20 } else { 12 };
                    if tk_payload.len() >= off + 4 {
                        track_id = Some(u32::from_be_bytes(
                            tk_payload[off..off + 4].try_into().unwrap(),
                        ));
                    }
                } else if &tk_kind == b"mdia" {
                    walk_boxes(tk_payload, |m_kind, m_payload| {
                        if &m_kind == b"mdhd" && m_payload.len() >= 20 {
                            let ver = m_payload[0];
                            let off = if ver == 1 { 20 } else { 12 };
                            if m_payload.len() >= off + 4 {
                                timescale = Some(u32::from_be_bytes(
                                    m_payload[off..off + 4].try_into().unwrap(),
                                ));
                            }
                        }
                    });
                }
            });
            if let (Some(id), Some(ts)) = (track_id, timescale) {
                timing.timescales.insert(id, ts.max(1));
            }
        } else if &kind == b"mvex" {
            walk_boxes(payload, |mv_kind, mv_payload| {
                if &mv_kind == b"trex" && mv_payload.len() >= 16 {
                    let id = u32::from_be_bytes(mv_payload[4..8].try_into().unwrap());
                    let dur = u32::from_be_bytes(mv_payload[12..16].try_into().unwrap());
                    timing.trex_default_duration.insert(id, dur);
                }
            });
        }
    });
    timing
}

fn parse_moof_durations(moof: &[u8], timing: &Mp4Timing, track_ticks: &mut HashMap<u32, u64>) {
    let mut pos = 0usize;
    while pos + 8 <= moof.len() {
        let size = u32::from_be_bytes(moof[pos..pos + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = moof[pos + 4..pos + 8].try_into().unwrap();
        if size < 8 || pos + size > moof.len() {
            break;
        }
        if &kind == b"traf" {
            let traf = &moof[pos + 8..pos + size];
            let mut t_pos = 0usize;
            let mut track_id = None;
            let mut default_dur = None;
            while t_pos + 8 <= traf.len() {
                let c_sz = u32::from_be_bytes(traf[t_pos..t_pos + 4].try_into().unwrap()) as usize;
                let c_kind: [u8; 4] = traf[t_pos + 4..t_pos + 8].try_into().unwrap();
                if c_sz < 8 || t_pos + c_sz > traf.len() {
                    break;
                }
                let cp = &traf[t_pos + 8..t_pos + c_sz];
                if &c_kind == b"tfhd" && cp.len() >= 8 {
                    let flags = u32::from_be_bytes([0, cp[1], cp[2], cp[3]]);
                    let id = u32::from_be_bytes(cp[4..8].try_into().unwrap());
                    track_id = Some(id);
                    let mut off = 8usize;
                    if flags & 0x00_0001 != 0 {
                        off += 8;
                    }
                    if flags & 0x00_0002 != 0 {
                        off += 4;
                    }
                    if flags & 0x00_0008 != 0 && cp.len() >= off + 4 {
                        default_dur =
                            Some(u32::from_be_bytes(cp[off..off + 4].try_into().unwrap()));
                    }
                } else if &c_kind == b"trun"
                    && cp.len() >= 8
                    && let Some(id) = track_id
                {
                    let flags = u32::from_be_bytes([0, cp[1], cp[2], cp[3]]);
                    let count = u32::from_be_bytes(cp[4..8].try_into().unwrap());
                    let mut off = 8usize;
                    if flags & 0x00_0001 != 0 {
                        off += 4;
                    }
                    if flags & 0x00_0004 != 0 {
                        off += 4;
                    }
                    let fallback_dur = default_dur
                        .or_else(|| timing.trex_default_duration.get(&id).copied())
                        .unwrap_or(0);
                    let has_dur = flags & 0x00_0100 != 0;
                    let stride = (usize::from(has_dur)
                        + usize::from(flags & 0x00_0200 != 0)
                        + usize::from(flags & 0x00_0400 != 0)
                        + usize::from(flags & 0x00_0800 != 0))
                        * 4;
                    let mut ticks = 0u64;
                    if !has_dur {
                        ticks = u64::from(count) * u64::from(fallback_dur);
                    } else {
                        for _ in 0..count {
                            if off + stride > cp.len() {
                                break;
                            }
                            ticks +=
                                u64::from(u32::from_be_bytes(cp[off..off + 4].try_into().unwrap()));
                            off += stride;
                        }
                    }
                    *track_ticks.entry(id).or_default() += ticks;
                }
                t_pos += c_sz;
            }
        }
        pos += size;
    }
}

fn recover_fmp4(
    mut reader: BufReader<File>,
    file_len: u64,
    destination: &Path,
) -> Result<u64, &'static str> {
    let mut offset = 0u64;
    let mut ftyp: Option<BoxHeader> = None;
    let mut moov: Option<BoxHeader> = None;
    let mut timing: Option<Mp4Timing> = None;
    let mut pending_moof: Option<(BoxHeader, Vec<u8>)> = None;
    let mut pairs: Vec<(BoxHeader, BoxHeader)> = Vec::new();
    let mut track_ticks: HashMap<u32, u64> = HashMap::new();

    while let Some(bx) = read_box_header(&mut reader, offset, file_len) {
        offset = bx.offset + bx.size;
        match &bx.kind {
            b"ftyp" if ftyp.is_none() => ftyp = Some(bx),
            b"moov" if moov.is_none() => {
                let payload_len = bx.size - bx.header_len;
                if payload_len > 16 * 1024 * 1024 {
                    return Err(ERR_HEADER);
                }
                let mut payload = vec![0u8; payload_len as usize];
                reader
                    .seek(SeekFrom::Start(bx.offset + bx.header_len))
                    .map_err(|_| ERR_HEADER)?;
                if reader.read_exact(&mut payload).is_err() {
                    return Err(ERR_HEADER);
                }
                timing = Some(parse_moov_timing(&payload));
                moov = Some(bx);
            }
            b"moof" if moov.is_some() => {
                let payload_len = bx.size - bx.header_len;
                if payload_len > 16 * 1024 * 1024 {
                    break;
                }
                let mut payload = vec![0u8; payload_len as usize];
                reader
                    .seek(SeekFrom::Start(bx.offset + bx.header_len))
                    .map_err(|_| ERR_EMPTY)?;
                if reader.read_exact(&mut payload).is_err() {
                    break;
                }
                pending_moof = Some((bx, payload));
            }
            b"mdat" => {
                if let Some((moof_bx, moof_payload)) = pending_moof.take() {
                    if let Some(t) = timing.as_ref() {
                        parse_moof_durations(&moof_payload, t, &mut track_ticks);
                    }
                    pairs.push((moof_bx, bx));
                }
            }
            _ => {
                pending_moof = None;
            }
        }
    }

    let (Some(ftyp), Some(moov), Some(t)) = (ftyp, moov, timing) else {
        return Err(ERR_HEADER);
    };
    if pairs.is_empty() {
        return Err(ERR_EMPTY);
    }

    let max_ms = track_ticks
        .iter()
        .filter_map(|(id, &ticks)| {
            let ts = u64::from(*t.timescales.get(id)?);
            Some((u128::from(ticks) * 1000 / u128::from(ts)) as u64)
        })
        .max()
        .unwrap_or(pairs.len() as u64 * 1000)
        .max(1);

    let mut guard = RemoveOnDrop {
        path: destination,
        keep: false,
    };
    let file = create_file(destination).map_err(|_| ERR_WRITE)?;
    let mut out = BufWriter::new(file);
    copy_span(&mut reader, &mut out, ftyp.offset, ftyp.size).map_err(|_| ERR_WRITE)?;
    copy_span(&mut reader, &mut out, moov.offset, moov.size).map_err(|_| ERR_WRITE)?;
    for (moof_bx, mdat_bx) in &pairs {
        copy_span(&mut reader, &mut out, moof_bx.offset, moof_bx.size).map_err(|_| ERR_WRITE)?;
        copy_span(&mut reader, &mut out, mdat_bx.offset, mdat_bx.size).map_err(|_| ERR_WRITE)?;
    }
    out.flush().map_err(|_| ERR_WRITE)?;
    out.get_ref().sync_all().map_err(|_| ERR_WRITE)?;
    guard.keep = true;
    Ok(max_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Take;

    fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let size = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(size as usize);
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    fn build_synthetic_mkv(clusters: u64) -> Vec<u8> {
        let mut data = Vec::new();
        ebml_group(&mut data, ID_EBML, |out| {
            ebml_number(out, 0x4286, 1);
            ebml_number(out, 0x42F7, 1);
            ebml_number(out, 0x42F2, 4);
            ebml_number(out, 0x42F3, 8);
            ebml_field(out, 0x4282, b"matroska");
            ebml_number(out, 0x4287, 4);
            ebml_number(out, 0x4285, 2);
        });
        data.extend_from_slice(&[
            0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ]);
        ebml_group(&mut data, ID_INFO, |out| {
            ebml_number(out, ID_TIMESCALE, 1000);
        });
        ebml_group(&mut data, ID_TRACKS, |out| {
            ebml_group(out, 0xAE, |out| {
                ebml_number(out, 0xD7, 1);
                ebml_number(out, 0x73C5, 1);
                ebml_number(out, 0x83, 1);
                ebml_field(out, 0x86, b"V_UNCOMPRESSED");
                ebml_group(out, 0xE0, |out| {
                    ebml_number(out, 0xB0, 1280);
                    ebml_number(out, 0xBA, 720);
                });
            });
        });
        for i in 0..clusters {
            ebml_group(&mut data, ID_CLUSTER, |out| {
                ebml_number(out, ID_TIMESTAMP, i * 33_333);
                let mut sb = vec![0x81, 0, 0, 0x80];
                sb.extend_from_slice(&[42u8; 64]);
                ebml_field(out, ID_SIMPLE_BLOCK, &sb);
            });
        }
        data
    }

    #[test]
    fn recovers_truncated_mkv_without_touching_source_or_existing_dest() {
        let root = Take::new(&std::env::temp_dir(), true).unwrap();
        let clean = build_synthetic_mkv(5);
        let mut truncated = clean.clone();
        // Append incomplete cluster header + truncated payload.
        truncated.extend_from_slice(&clean[clean.len() - 40..clean.len() - 12]);
        let broken = root.dir.join("Broken.mkv");
        fs::write(&broken, &truncated).unwrap();

        let existing = root.dir.join("Existing.mkv");
        fs::write(&existing, b"keep").unwrap();
        assert!(recover(&broken, &existing).is_err());

        let dst = root.dir.join("Recovered.mkv");
        let ms = recover(&broken, &dst).unwrap();
        assert!(ms >= 100, "unexpected recovered ms {ms}");
        assert_eq!(fs::read(&broken).unwrap(), truncated);
        let recovered = fs::read(&dst).unwrap();
        assert!(recovered.windows(4).any(|w| w == ID_CUES.to_be_bytes()));
        assert!(recovered.windows(14).any(|w| w == b"V_UNCOMPRESSED"));

        let dir = root.dir.clone();
        drop(root);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn recovers_truncated_studio_movie_mkv() {
        use crate::{VideoProfile, portable::mkv::Movie};
        use studio_audio::Format;
        let root = Take::new(&std::env::temp_dir(), true).unwrap();
        let fmt = Format {
            rate: 48_000,
            channels: 2,
        };
        let mut movie = Movie::new_with_part_limit(
            &root.dir,
            Some(fmt),
            VideoProfile::HD720P30,
            crate::DEFAULT_VIDEO_PART_MAX_BYTES,
        )
        .unwrap();
        let frame = vec![0u8; VideoProfile::HD720P30.pixel_format.buffer_bytes(1280, 720)];
        for i in 0..5u64 {
            movie.write(i * 33_333, &frame, &[0u8; 64]).unwrap();
        }
        drop(movie);
        let src = root.dir.join("Video-001.mkv");
        let orig_bytes = fs::read(&src).unwrap();
        let mut truncated = orig_bytes.clone();
        truncated.extend_from_slice(&orig_bytes[orig_bytes.len() - 40..orig_bytes.len() - 12]);
        let broken = root.dir.join("Broken.mkv");
        fs::write(&broken, &truncated).unwrap();
        let dst = root.dir.join("Recovered.mkv");
        let ms = recover(&broken, &dst).unwrap();
        assert!(ms >= 100, "unexpected recovered ms {ms}");
        let recovered = fs::read(&dst).unwrap();
        assert!(recovered.windows(4).any(|w| w == ID_CUES.to_be_bytes()));
        assert!(recovered.windows(14).any(|w| w == b"V_UNCOMPRESSED"));
        let dir = root.dir.clone();
        drop(root);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recovers_complete_fragments_from_truncated_fmp4_and_rejects_bad_inputs() {
        let root = Take::new(&std::env::temp_dir(), true).unwrap();
        let mut fmp4 = Vec::new();
        fmp4.extend_from_slice(&mp4_box(b"ftyp", b"iso5\x00\x00\x02\x00iso5mp41"));

        // Minimal moov with tkhd(id=1) + mdia->mdhd(timescale=1000) + mvex->trex(id=1, dur=500).
        let mut tkhd = vec![0u8; 84];
        tkhd[15] = 1; // track_ID = 1 at offset 12..16
        let mut mdhd = vec![0u8; 24];
        mdhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        let mdia = mp4_box(b"mdia", &mp4_box(b"mdhd", &mdhd));
        let mut trak_payload = mp4_box(b"tkhd", &tkhd);
        trak_payload.extend_from_slice(&mdia);
        let mut trex = vec![0u8; 20];
        trex[7] = 1; // track_ID = 1
        trex[12..16].copy_from_slice(&500u32.to_be_bytes());
        let mut moov_payload = mp4_box(b"trak", &trak_payload);
        moov_payload.extend_from_slice(&mp4_box(b"mvex", &mp4_box(b"trex", &trex)));
        fmp4.extend_from_slice(&mp4_box(b"moov", &moov_payload));

        let build_moof = |samples: u32| {
            let mut tfhd = vec![0u8; 8];
            tfhd[4..8].copy_from_slice(&1u32.to_be_bytes());
            let mut trun = vec![0u8; 8];
            trun[4..8].copy_from_slice(&samples.to_be_bytes());
            let mut traf = mp4_box(b"tfhd", &tfhd);
            traf.extend_from_slice(&mp4_box(b"trun", &trun));
            mp4_box(b"moof", &mp4_box(b"traf", &traf))
        };
        let moof1 = build_moof(2); // 2 * 500 = 1000 ms
        let mdat1 = mp4_box(b"mdat", &[1u8; 64]);
        let moof2 = build_moof(3); // 3 * 500 = 1500 ms
        let mdat2 = mp4_box(b"mdat", &[2u8; 64]);
        fmp4.extend_from_slice(&moof1);
        fmp4.extend_from_slice(&mdat1);
        fmp4.extend_from_slice(&moof2);
        fmp4.extend_from_slice(&mdat2);
        let clean_len = fmp4.len();
        // Add incomplete third fragment (complete moof + truncated mdat).
        fmp4.extend_from_slice(&build_moof(4));
        fmp4.extend_from_slice(&mdat1[..10]);

        let src = root.dir.join("Interrupted.mp4");
        let dst = root.dir.join("Recovered.mp4");
        fs::write(&src, &fmp4).unwrap();
        let ms = recover(&src, &dst).unwrap();
        assert_eq!(ms, 2500);
        assert_eq!(fs::read(&dst).unwrap(), fmp4[..clean_len]);

        let garbage = root.dir.join("Bad.mp4");
        let bad_dst = root.dir.join("BadOut.mp4");
        fs::write(&garbage, b"not-a-movie").unwrap();
        assert!(recover(&garbage, &bad_dst).is_err());
        assert!(!bad_dst.exists());

        let dir = root.dir.clone();
        drop(root);
        fs::remove_dir_all(dir).unwrap();
    }
}

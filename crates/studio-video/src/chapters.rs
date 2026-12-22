//! Broadcast and post-production chapter/cue export from `Cues.jsonl`:
//! - Podcasting 2.0 JSON chapters (`Chapters.json`)
//! - YouTube description timestamps (`Chapters-YouTube.txt`)
//! - Reaper marker CSV (`Markers-Reaper.csv`)
//! - Audacity label track (`Markers-Audacity.txt`)
//! - Embedded RIFF WAV `cue ` / `LIST adtl` `labl` chunks
//! - Embedded Matroska `Chapters` (`0x1043A770`)
//! - Embedded MP4/MOV `udta` -> `chpl` chapters
//!
//! All exports write exclusively to brand-new files (`create_new(true)`).

use crate::{
    create_file,
    recover_portable::{
        ClusterMeta, ID_CLUSTER, ID_CUES, ID_EBML, ID_INFO, ID_SEEK_HEAD, ID_SEGMENT, ID_TAGS,
        ID_TIMESCALE, ID_TRACKS, RemoveOnDrop, copy_span, ebml_field, ebml_group, ebml_hdr,
        ebml_number, inspect_cluster, parse_info_timescale, read_ebml_id, read_ebml_size,
    },
};
use std::{
    fs::{self, DirBuilder, File},
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

const ID_CHAPTERS: u32 = 0x1043_A770;
const ID_EDITION_ENTRY: u32 = 0x45B9;
const ID_CHAPTER_ATOM: u32 = 0xB6;
const ID_CHAPTER_UID: u32 = 0x73C4;
const ID_CHAPTER_TIME_START: u32 = 0x91;
const ID_CHAPTER_DISPLAY: u32 = 0x80;
const ID_CHAP_STRING: u32 = 0x85;
const ID_CHAP_LANGUAGE: u32 = 0x437C;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CueEntry {
    pub title: String,
    pub movie_ms: u64,
    pub master_frame: Option<u64>,
    pub sample_rate: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportSummary {
    pub cues: usize,
    pub wav_exported: bool,
    pub video_exported: Option<String>,
}

fn sanitise_title(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

const MAX_CUES_BYTES: u64 = 16 * 1024 * 1024;

pub fn read_cues(path: &Path, include_automatic: bool) -> Result<Vec<CueEntry>, &'static str> {
    let file = File::open(path).map_err(|_| "Could not read Cues.jsonl.")?;
    let mut bytes = Vec::new();
    file.take(MAX_CUES_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Could not read Cues.jsonl.")?;
    if bytes.len() as u64 > MAX_CUES_BYTES {
        return Err("Cues.jsonl is too large to read safely.");
    }
    let raw = String::from_utf8(bytes).map_err(|_| "Could not read Cues.jsonl.")?;
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        let Some(title) = v["title"].as_str().map(sanitise_title) else {
            continue;
        };
        if title.is_empty() || (!include_automatic && title.starts_with("Studio · ")) {
            continue;
        }
        let Some(ms) = v["movie_ms"].as_u64() else {
            continue;
        };
        out.push(CueEntry {
            title,
            movie_ms: ms,
            master_frame: v["master_frame"].as_u64(),
            sample_rate: v["sample_rate"]
                .as_u64()
                .and_then(|r| u32::try_from(r).ok()),
        });
    }
    out.sort_by_key(|c| c.movie_ms);
    Ok(out)
}

pub fn format_podcast_json(cues: &[CueEntry]) -> String {
    let chapters: Vec<_> = cues
        .iter()
        .map(|c| {
            serde_json::json!({
                "startTime": (c.movie_ms as f64) / 1000.0,
                "title": c.title,
            })
        })
        .collect();
    let doc = serde_json::json!({
        "version": "1.2.0",
        "chapters": chapters,
    });
    let mut text = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".into());
    text.push('\n');
    text
}

pub fn format_youtube_timestamps(cues: &[CueEntry]) -> String {
    fn stamp(ms: u64) -> String {
        let total_s = ms / 1000;
        let h = total_s / 3600;
        let m = (total_s / 60) % 60;
        let s = total_s % 60;
        if h > 0 {
            format!("{h}:{m:02}:{s:02}")
        } else {
            format!("{m:02}:{s:02}")
        }
    }
    let mut lines = Vec::new();
    if let Some(first) = cues.first()
        && first.movie_ms >= 1000
    {
        lines.push("00:00 Start".to_owned());
    }
    for cue in cues {
        lines.push(format!("{} {}", stamp(cue.movie_ms), cue.title));
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

pub fn format_reaper_csv(cues: &[CueEntry]) -> String {
    fn reaper_time(ms: u64) -> String {
        let total_s = ms / 1000;
        let rem_ms = ms % 1000;
        let h = total_s / 3600;
        let m = (total_s / 60) % 60;
        let s = total_s % 60;
        if h > 0 {
            format!("{h}:{m:02}:{s:02}.{rem_ms:03}")
        } else {
            format!("{m}:{s:02}.{rem_ms:03}")
        }
    }
    fn csv_escape(s: &str) -> String {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        for ch in s.chars() {
            if ch == '"' {
                out.push_str("\"\"");
            } else {
                out.push(ch);
            }
        }
        out.push('"');
        out
    }
    let mut out = String::from("#,Name,Start,End,Length,Color\n");
    for (i, cue) in cues.iter().enumerate() {
        out.push_str(&format!(
            "M{},{},{},,,\n",
            i + 1,
            csv_escape(&cue.title),
            reaper_time(cue.movie_ms)
        ));
    }
    out
}

pub fn format_audacity_labels(cues: &[CueEntry]) -> String {
    let mut out = String::new();
    for cue in cues {
        let sec = (cue.movie_ms as f64) / 1000.0;
        let title = cue.title.replace('\t', " ");
        out.push_str(&format!("{sec:.6}\t{sec:.6}\t{title}\n"));
    }
    out
}

/// Write a brand-new WAV copy with embedded RIFF `cue ` and `LIST` (`adtl` / `labl`) markers.
pub fn export_wav_with_cues(
    source: &Path,
    destination: &Path,
    cues: &[CueEntry],
) -> Result<usize, &'static str> {
    if !matches!(destination.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound) {
        return Err("Choose a new destination file for WAV chapter export.");
    }
    let file_len = fs::metadata(source)
        .map_err(|_| "Cannot read source WAV.")?
        .len();
    if file_len < 44 {
        return Err("Invalid source WAV file.");
    }
    let mut src = BufReader::new(File::open(source).map_err(|_| "Cannot open source WAV.")?);
    let mut riff = [0u8; 12];
    src.read_exact(&mut riff).map_err(|_| "Cannot read WAV.")?;
    if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
        return Err("Source file is not a RIFF WAVE file.");
    }

    // Scan top-level chunks up to end of `data`, extracting `fmt ` sample rate.
    let mut fmt_rate = 48_000u32;
    let mut pos = 12u64;
    let mut copy_end = 12u64;
    while pos + 8 <= file_len {
        src.seek(SeekFrom::Start(pos))
            .map_err(|_| "WAV seek error.")?;
        let mut hdr = [0u8; 8];
        if src.read_exact(&mut hdr).is_err() {
            break;
        }
        let id: [u8; 4] = hdr[0..4].try_into().unwrap();
        let sz = u32::from_le_bytes(hdr[4..8].try_into().unwrap()) as u64;
        let padded = sz + (sz & 1);
        if pos + 8 + sz > file_len {
            break;
        }
        if &id == b"fmt " && sz >= 8 {
            let mut fmt_bytes = [0u8; 8];
            if src.read_exact(&mut fmt_bytes).is_ok() {
                let r = u32::from_le_bytes(fmt_bytes[4..8].try_into().unwrap());
                if r > 0 {
                    fmt_rate = r;
                }
            }
        }
        if &id != b"cue " && &id != b"LIST" {
            copy_end = (pos + 8 + padded).min(file_len);
        } else {
            break;
        }
        pos += 8 + padded;
    }
    if copy_end <= 12 {
        return Err("WAV has no audio data chunk.");
    }

    let mut cue_payload = Vec::new();
    let count = u32::try_from(cues.len()).unwrap_or(u32::MAX);
    cue_payload.extend_from_slice(&count.to_le_bytes());

    let mut adtl_payload = Vec::from(b"adtl".as_slice());
    for (idx, cue) in cues.iter().enumerate().take(count as usize) {
        let cue_id = (idx + 1) as u32;
        let offset_frames = match (cue.master_frame, cue.sample_rate) {
            (Some(frame), Some(rate)) if rate == fmt_rate => frame,
            _ => (cue.movie_ms * u64::from(fmt_rate)) / 1000,
        };
        let pos32 = u32::try_from(offset_frames).unwrap_or(u32::MAX);
        cue_payload.extend_from_slice(&cue_id.to_le_bytes());
        cue_payload.extend_from_slice(&pos32.to_le_bytes());
        cue_payload.extend_from_slice(b"data");
        cue_payload.extend_from_slice(&0u32.to_le_bytes());
        cue_payload.extend_from_slice(&0u32.to_le_bytes());
        cue_payload.extend_from_slice(&pos32.to_le_bytes());

        let mut label_bytes = cue.title.as_bytes().to_vec();
        label_bytes.push(0);
        let sub_sz = (4 + label_bytes.len()) as u32;
        adtl_payload.extend_from_slice(b"labl");
        adtl_payload.extend_from_slice(&sub_sz.to_le_bytes());
        adtl_payload.extend_from_slice(&cue_id.to_le_bytes());
        adtl_payload.extend_from_slice(&label_bytes);
        if (sub_sz & 1) != 0 {
            adtl_payload.push(0);
        }
    }

    let mut guard = RemoveOnDrop {
        path: destination,
        keep: false,
    };
    let file = create_file(destination).map_err(|_| "Cannot create chaptered WAV.")?;
    let mut dst = BufWriter::new(file);
    copy_span(&mut src, &mut dst, 0, copy_end).map_err(|_| "Failed writing WAV copy.")?;
    let mut extra_len = 0u64;
    if !cues.is_empty() {
        dst.write_all(b"cue ").map_err(|_| "Write error.")?;
        dst.write_all(&(cue_payload.len() as u32).to_le_bytes())
            .map_err(|_| "Write error.")?;
        dst.write_all(&cue_payload).map_err(|_| "Write error.")?;
        extra_len += 8 + cue_payload.len() as u64;
        if (cue_payload.len() & 1) != 0 {
            dst.write_all(&[0]).map_err(|_| "Write error.")?;
            extra_len += 1;
        }
        dst.write_all(b"LIST").map_err(|_| "Write error.")?;
        dst.write_all(&(adtl_payload.len() as u32).to_le_bytes())
            .map_err(|_| "Write error.")?;
        dst.write_all(&adtl_payload).map_err(|_| "Write error.")?;
        extra_len += 8 + adtl_payload.len() as u64;
    }
    dst.flush().map_err(|_| "Flush error.")?;
    let total_len = copy_end + extra_len;
    let riff_sz = u32::try_from(total_len.saturating_sub(8)).unwrap_or(u32::MAX);
    dst.seek(SeekFrom::Start(4)).map_err(|_| "Seek error.")?;
    dst.write_all(&riff_sz.to_le_bytes())
        .map_err(|_| "Header patch error.")?;
    dst.flush().map_err(|_| "Flush error.")?;
    dst.get_ref().sync_all().map_err(|_| "Sync error.")?;
    guard.keep = true;
    Ok(cues.len())
}

fn mkv_seek_head(cues_rel: u64, chapters_rel: Option<u64>) -> Vec<u8> {
    let mut data = Vec::new();
    ebml_group(&mut data, ID_SEEK_HEAD, |out| {
        ebml_group(out, 0x4DBB, |out| {
            ebml_field(out, 0x53AB, &ID_CUES.to_be_bytes());
            ebml_field(out, 0x53AC, &cues_rel.to_be_bytes());
        });
        if let Some(ch_pos) = chapters_rel {
            ebml_group(out, 0x4DBB, |out| {
                ebml_field(out, 0x53AB, &ID_CHAPTERS.to_be_bytes());
                ebml_field(out, 0x53AC, &ch_pos.to_be_bytes());
            });
        }
    });
    data
}

fn encode_mkv_chapters(cues: &[CueEntry]) -> Vec<u8> {
    let mut body = Vec::new();
    ebml_group(&mut body, ID_EDITION_ENTRY, |out| {
        for (i, cue) in cues.iter().enumerate() {
            ebml_group(out, ID_CHAPTER_ATOM, |out| {
                ebml_number(out, ID_CHAPTER_UID, (i + 1) as u64);
                ebml_number(out, ID_CHAPTER_TIME_START, cue.movie_ms * 1_000_000);
                ebml_group(out, ID_CHAPTER_DISPLAY, |out| {
                    ebml_field(out, ID_CHAP_STRING, cue.title.as_bytes());
                    ebml_field(out, ID_CHAP_LANGUAGE, b"und");
                });
            });
        }
    });
    let mut wrapped = Vec::new();
    ebml_hdr(&mut wrapped, ID_CHAPTERS, body.len());
    wrapped.extend_from_slice(&body);
    wrapped
}

/// Write a brand-new MKV copy with embedded Matroska `Chapters`.
pub fn export_mkv_with_chapters(
    source: &Path,
    destination: &Path,
    cues: &[CueEntry],
) -> Result<usize, &'static str> {
    if !matches!(destination.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound) {
        return Err("Choose a new destination file for MKV chapter export.");
    }
    let file_len = fs::metadata(source)
        .map_err(|_| "Cannot open source MKV.")?
        .len();
    let mut reader = BufReader::new(File::open(source).map_err(|_| "Cannot open source MKV.")?);
    let Ok(ebml_id) = read_ebml_id(&mut reader) else {
        return Err("Invalid source MKV.");
    };
    let Ok(Some(ebml_sz)) = read_ebml_size(&mut reader) else {
        return Err("Invalid source MKV.");
    };
    if ebml_id != ID_EBML {
        return Err("Invalid source MKV.");
    }
    let seg_hdr_pos = reader
        .stream_position()
        .map_err(|_| "Invalid source MKV.")?
        .saturating_add(ebml_sz);
    reader
        .seek(SeekFrom::Start(seg_hdr_pos))
        .map_err(|_| "Invalid source MKV.")?;
    let Ok(seg_id) = read_ebml_id(&mut reader) else {
        return Err("Invalid source MKV.");
    };
    let Ok(seg_size) = read_ebml_size(&mut reader) else {
        return Err("Invalid source MKV.");
    };
    if seg_id != ID_SEGMENT {
        return Err("Invalid source MKV.");
    }
    let seg_start = reader
        .stream_position()
        .map_err(|_| "Invalid source MKV.")?;
    let seg_end = seg_size
        .and_then(|s| seg_start.checked_add(s))
        .map_or(file_len, |e| e.min(file_len));

    let mut tick_ns = 1_000_000u64;
    let mut tracks_raw = None;
    let mut tags_raw = None;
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
            ID_INFO if sz <= 1024 * 1024 => {
                let mut buf = vec![0u8; sz as usize];
                if reader.read_exact(&mut buf).is_err() {
                    break;
                }
                if let Some(ts) = parse_info_timescale(&buf) {
                    tick_ns = ts.max(1);
                }
            }
            ID_TRACKS if sz <= 1024 * 1024 => {
                let mut raw = Vec::new();
                ebml_hdr(&mut raw, ID_TRACKS, sz as usize);
                let h = raw.len();
                raw.resize(h + sz as usize, 0);
                if reader.read_exact(&mut raw[h..]).is_err() {
                    break;
                }
                tracks_raw = Some(raw);
            }
            ID_TAGS if sz <= 1024 * 1024 => {
                let mut raw = Vec::new();
                ebml_hdr(&mut raw, ID_TAGS, sz as usize);
                let h = raw.len();
                raw.resize(h + sz as usize, 0);
                if reader.read_exact(&mut raw[h..]).is_err() {
                    break;
                }
                tags_raw = Some(raw);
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
        return Err("Source MKV missing Tracks.");
    };
    if clusters.is_empty() {
        return Err("Source MKV contains no complete clusters.");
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

    let mut guard = RemoveOnDrop {
        path: destination,
        keep: false,
    };
    let mut out =
        BufWriter::new(create_file(destination).map_err(|_| "Cannot create chaptered MKV.")?);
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
    let placeholder = mkv_seek_head(0, (!cues.is_empty()).then_some(0)).len();
    ebml_field(&mut hdr, 0xEC, &vec![0u8; placeholder - 5]);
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
    if let Some(tags) = tags_raw {
        hdr.extend_from_slice(&tags);
    }
    out.write_all(&hdr).map_err(|_| "MKV write error.")?;

    let mut rel_pos = hdr.len() as u64 - out_seg_start;
    let mut cues_idx = Vec::new();
    let cue_gap = (1_000_000_000 / tick_ns).max(1);
    let mut next_cue = 0u64;
    let any_keyframe = clusters.iter().any(|c| c.has_video_keyframe);
    for (idx, c) in clusters.iter().enumerate() {
        let should_cue = (any_keyframe && c.has_video_keyframe && c.ts >= next_cue)
            || (!any_keyframe && idx == 0);
        if should_cue {
            ebml_group(&mut cues_idx, 0xBB, |out| {
                ebml_number(out, 0xB3, c.ts);
                ebml_group(out, 0xB7, |out| {
                    ebml_number(out, 0xF7, 1);
                    ebml_number(out, 0xF1, rel_pos);
                });
            });
            next_cue = c.ts.saturating_add(cue_gap);
        }
        copy_span(&mut reader, &mut out, c.offset, c.total_len).map_err(|_| "MKV write error.")?;
        rel_pos += c.total_len;
    }

    let cues_rel = rel_pos;
    let mut cues_hdr = Vec::new();
    ebml_hdr(&mut cues_hdr, ID_CUES, cues_idx.len());
    out.write_all(&cues_hdr).map_err(|_| "MKV write error.")?;
    out.write_all(&cues_idx).map_err(|_| "MKV write error.")?;
    rel_pos += (cues_hdr.len() + cues_idx.len()) as u64;

    let chapters_rel = if !cues.is_empty() {
        let ch = encode_mkv_chapters(cues);
        out.write_all(&ch).map_err(|_| "MKV write error.")?;
        Some(rel_pos)
    } else {
        None
    };

    out.flush().map_err(|_| "MKV write error.")?;
    out.seek(SeekFrom::Start(out_seg_start))
        .map_err(|_| "MKV seek error.")?;
    out.write_all(&mkv_seek_head(cues_rel, chapters_rel))
        .map_err(|_| "MKV write error.")?;
    let mut dur_patch = Vec::new();
    ebml_field(&mut dur_patch, 0x4489, &(total_ticks as f64).to_be_bytes());
    out.seek(SeekFrom::Start(out_dur_pos))
        .map_err(|_| "MKV seek error.")?;
    out.write_all(&dur_patch).map_err(|_| "MKV write error.")?;
    out.flush().map_err(|_| "MKV write error.")?;
    out.get_ref().sync_all().map_err(|_| "MKV sync error.")?;
    guard.keep = true;
    Ok(cues.len())
}

pub(crate) fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

fn build_chpl_box(cues: &[CueEntry]) -> Vec<u8> {
    let count = cues.len().min(255) as u8;
    let mut payload = Vec::new();
    payload.extend_from_slice(&[1, 0, 0, 0]); // version = 1, flags = 0
    payload.extend_from_slice(&0u32.to_be_bytes()); // reserved
    payload.push(count);
    for cue in cues.iter().take(usize::from(count)) {
        let start_100ns = cue.movie_ms.saturating_mul(10_000);
        let mut bytes = cue.title.as_bytes();
        if bytes.len() > 255 {
            let mut end = 255;
            while !cue.title.is_char_boundary(end) {
                end -= 1;
            }
            bytes = &bytes[..end];
        }
        payload.extend_from_slice(&start_100ns.to_be_bytes());
        payload.push(bytes.len() as u8);
        payload.extend_from_slice(bytes);
    }
    mp4_box(b"chpl", &payload)
}

pub(crate) fn shift_mp4_chunk_offsets_in_place(
    moov_payload: &mut [u8],
    threshold: u64,
    delta: i64,
) {
    if delta == 0 {
        return;
    }
    let mut pos = 0usize;
    while pos + 8 <= moov_payload.len() {
        let size = u32::from_be_bytes(moov_payload[pos..pos + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = moov_payload[pos + 4..pos + 8].try_into().unwrap();
        if size < 8 || pos + size > moov_payload.len() {
            break;
        }
        let body = &mut moov_payload[pos + 8..pos + size];
        match &kind {
            b"trak" | b"mdia" | b"minf" | b"stbl" => {
                shift_mp4_chunk_offsets_in_place(body, threshold, delta);
            }
            b"stco" if body.len() >= 8 => {
                let count = u32::from_be_bytes(body[4..8].try_into().unwrap()) as usize;
                for i in 0..count {
                    let off = 8 + i * 4;
                    if off + 4 > body.len() {
                        break;
                    }
                    let cur = u32::from_be_bytes(body[off..off + 4].try_into().unwrap()) as i64;
                    if cur as u64 >= threshold {
                        let shifted = (cur + delta).clamp(0, i64::from(u32::MAX)) as u32;
                        body[off..off + 4].copy_from_slice(&shifted.to_be_bytes());
                    }
                }
            }
            b"co64" if body.len() >= 8 => {
                let count = u32::from_be_bytes(body[4..8].try_into().unwrap()) as usize;
                for i in 0..count {
                    let off = 8 + i * 8;
                    if off + 8 > body.len() {
                        break;
                    }
                    let cur = u64::from_be_bytes(body[off..off + 8].try_into().unwrap());
                    if cur >= threshold {
                        let shifted = (cur as i128 + i128::from(delta)).max(0) as u64;
                        body[off..off + 8].copy_from_slice(&shifted.to_be_bytes());
                    }
                }
            }
            _ => {}
        }
        pos += size;
    }
}

/// Write a brand-new MP4/MOV copy with an embedded Nero `udta`/`chpl` chapter atom.
pub fn export_mp4_with_chapters(
    source: &Path,
    destination: &Path,
    cues: &[CueEntry],
) -> Result<usize, &'static str> {
    if !matches!(destination.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound) {
        return Err("Choose a new destination file for MP4 chapter export.");
    }
    let file_len = fs::metadata(source)
        .map_err(|_| "Cannot open source MP4.")?
        .len();
    let mut reader = BufReader::new(File::open(source).map_err(|_| "Cannot open source MP4.")?);

    // Scan top-level boxes.
    let mut offset = 0u64;
    let mut boxes = Vec::new();
    let mut first_mdat_offset = None;
    let mut orig_moov = None;
    while offset + 8 <= file_len {
        reader
            .seek(SeekFrom::Start(offset))
            .map_err(|_| "MP4 seek error.")?;
        let mut head = [0u8; 8];
        if reader.read_exact(&mut head).is_err() {
            break;
        }
        let sz32 = u32::from_be_bytes(head[0..4].try_into().unwrap()) as u64;
        let kind: [u8; 4] = head[4..8].try_into().unwrap();
        let (hdr, size) = if sz32 == 1 && offset + 16 <= file_len {
            let mut ext = [0u8; 8];
            if reader.read_exact(&mut ext).is_err() {
                break;
            }
            (16u64, u64::from_be_bytes(ext))
        } else if sz32 == 0 {
            break;
        } else {
            (8u64, sz32)
        };
        if size < hdr || offset.checked_add(size).is_none_or(|e| e > file_len) {
            break;
        }
        if &kind == b"mdat" && first_mdat_offset.is_none() {
            first_mdat_offset = Some(offset);
        }
        if &kind == b"moov" && orig_moov.is_none() {
            orig_moov = Some((offset, hdr, size));
        }
        boxes.push((kind, offset, hdr, size));
        offset += size;
    }

    let Some((moov_off, moov_hdr, moov_sz)) = orig_moov else {
        return Err("Source MP4 missing moov atom.");
    };
    if moov_sz > 32 * 1024 * 1024 {
        return Err("Source MP4 moov atom too large.");
    }
    let mut moov_payload = vec![0u8; (moov_sz - moov_hdr) as usize];
    reader
        .seek(SeekFrom::Start(moov_off + moov_hdr))
        .map_err(|_| "MP4 read error.")?;
    reader
        .read_exact(&mut moov_payload)
        .map_err(|_| "MP4 read error.")?;

    let mut new_moov_children = Vec::new();
    let mut udta_children = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= moov_payload.len() {
        let sz = u32::from_be_bytes(moov_payload[pos..pos + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = moov_payload[pos + 4..pos + 8].try_into().unwrap();
        if sz < 8 || pos + sz > moov_payload.len() {
            break;
        }
        if &kind == b"udta" {
            let udta = &moov_payload[pos + 8..pos + sz];
            let mut u_pos = 0usize;
            while u_pos + 8 <= udta.len() {
                let u_sz = u32::from_be_bytes(udta[u_pos..u_pos + 4].try_into().unwrap()) as usize;
                let u_kind: [u8; 4] = udta[u_pos + 4..u_pos + 8].try_into().unwrap();
                if u_sz < 8 || u_pos + u_sz > udta.len() {
                    break;
                }
                if &u_kind != b"chpl" {
                    udta_children.extend_from_slice(&udta[u_pos..u_pos + u_sz]);
                }
                u_pos += u_sz;
            }
        } else {
            new_moov_children.extend_from_slice(&moov_payload[pos..pos + sz]);
        }
        pos += sz;
    }
    if !cues.is_empty() {
        udta_children.extend_from_slice(&build_chpl_box(cues));
    }
    if !udta_children.is_empty() {
        new_moov_children.extend_from_slice(&mp4_box(b"udta", &udta_children));
    }

    let mut new_moov = mp4_box(b"moov", &new_moov_children);
    let old_moov_end = moov_off + moov_sz;
    let delta = new_moov.len() as i64 - moov_sz as i64;
    if delta != 0 && first_mdat_offset.is_some_and(|mdat_off| moov_off < mdat_off) {
        shift_mp4_chunk_offsets_in_place(&mut new_moov[8..], old_moov_end, delta);
    }

    let mut guard = RemoveOnDrop {
        path: destination,
        keep: false,
    };
    let mut out =
        BufWriter::new(create_file(destination).map_err(|_| "Cannot create chaptered MP4.")?);
    for (kind, b_off, b_hdr, b_sz) in boxes {
        if &kind == b"moov" {
            out.write_all(&new_moov).map_err(|_| "MP4 write error.")?;
        } else if (&kind == b"moof" || &kind == b"mfra")
            && b_off >= old_moov_end
            && delta != 0
            && b_sz > b_hdr
        {
            let payload_len = b_sz - b_hdr;
            if payload_len > crate::timecode::MAX_MP4_BOX_BYTES {
                return Err("Source MP4 box too large.");
            }
            let mut payload = vec![0u8; payload_len as usize];
            reader
                .seek(SeekFrom::Start(b_off + b_hdr))
                .map_err(|_| "MP4 seek error.")?;
            reader
                .read_exact(&mut payload)
                .map_err(|_| "MP4 read error.")?;
            if &kind == b"moof" {
                crate::timecode::shift_moof_base_offsets_in_place(
                    &mut payload,
                    old_moov_end,
                    delta,
                );
            } else {
                crate::timecode::shift_mfra_offsets_in_place(&mut payload, old_moov_end, delta);
            }
            out.write_all(&mp4_box(&kind, &payload))
                .map_err(|_| "MP4 write error.")?;
        } else {
            copy_span(&mut reader, &mut out, b_off, b_sz).map_err(|_| "MP4 copy error.")?;
        }
    }
    out.flush().map_err(|_| "MP4 flush error.")?;
    out.get_ref().sync_all().map_err(|_| "MP4 sync error.")?;
    guard.keep = true;
    Ok(cues.len().min(255))
}

fn write_private_text(path: &Path, text: &str) -> Result<(), &'static str> {
    let mut file = create_file(path).map_err(|_| "Cannot write chapter export file.")?;
    file.write_all(text.as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|_| "Cannot finish chapter export file.")
}

/// Export all cue/chapter deliverables for a completed take into a brand-new `export_dir`.
pub fn export_take_chapters(
    take_dir: &Path,
    export_dir: &Path,
) -> Result<ExportSummary, &'static str> {
    let cues = read_cues(&take_dir.join("Cues.jsonl"), false)?;
    let builder = DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut private = builder;
        private.mode(0o700);
        private
    };
    builder
        .create(export_dir)
        .map_err(|_| "Choose a new folder name for chapter exports.")?;

    write_private_text(
        &export_dir.join("Chapters.json"),
        &format_podcast_json(&cues),
    )?;
    write_private_text(
        &export_dir.join("Chapters-YouTube.txt"),
        &format_youtube_timestamps(&cues),
    )?;
    write_private_text(
        &export_dir.join("Markers-Reaper.csv"),
        &format_reaper_csv(&cues),
    )?;
    write_private_text(
        &export_dir.join("Markers-Audacity.txt"),
        &format_audacity_labels(&cues),
    )?;

    let mut summary = ExportSummary {
        cues: cues.len(),
        wav_exported: false,
        video_exported: None,
    };

    let wav_src = take_dir.join("Audio-001.wav");
    if wav_src.is_file() {
        export_wav_with_cues(&wav_src, &export_dir.join("Audio-001-chapters.wav"), &cues)?;
        summary.wav_exported = true;
    }

    for (src_name, dst_name, is_mkv) in [
        ("Video-001.mp4", "Video-001-chapters.mp4", false),
        ("Video-001.mov", "Video-001-chapters.mov", false),
        ("Video-001.mkv", "Video-001-chapters.mkv", true),
        ("Video.mp4", "Video-chapters.mp4", false),
        ("Video.mkv", "Video-chapters.mkv", true),
    ] {
        let vid_src = take_dir.join(src_name);
        if vid_src.is_file() {
            let vid_dst = export_dir.join(dst_name);
            if is_mkv {
                export_mkv_with_chapters(&vid_src, &vid_dst, &cues)?;
            } else {
                export_mp4_with_chapters(&vid_src, &vid_dst, &cues)?;
            }
            summary.video_exported = Some(dst_name.to_owned());
            break;
        }
    }
    let _: PathBuf = export_dir.to_path_buf();
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Take, recover_portable::ID_TIMESTAMP};
    use std::process::Command;

    #[test]
    fn parses_cues_filters_automatic_notes_and_formats_all_text_exports() {
        let root = Take::new(&std::env::temp_dir(), true).unwrap();
        let cues_path = root.dir.join("Cues.jsonl");
        fs::write(
            &cues_path,
            concat!(
                "{\"title\":\"Studio · Camera lost\",\"movie_ms\":500}\n",
                "{\"title\":\"Encore\",\"movie_ms\":65250,\"master_frame\":3132000,\"sample_rate\":48000}\n",
                "{\"title\":\"Opening\\tSong\",\"movie_ms\":2500,\"master_frame\":120000,\"sample_rate\":48000}\n",
            ),
        )
        .unwrap();

        let cues = read_cues(&cues_path, false).unwrap();
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].title, "Opening Song");
        assert_eq!(cues[1].title, "Encore");

        let pod = format_podcast_json(&cues);
        let parsed: serde_json::Value = serde_json::from_str(&pod).unwrap();
        assert_eq!(parsed["version"], "1.2.0");
        assert_eq!(parsed["chapters"][0]["startTime"], 2.5);
        assert_eq!(parsed["chapters"][1]["title"], "Encore");

        let yt = format_youtube_timestamps(&cues);
        assert_eq!(yt, "00:00 Start\n00:02 Opening Song\n01:05 Encore\n");

        let reaper = format_reaper_csv(&cues);
        assert!(reaper.contains("M1,\"Opening Song\",0:02.500,,,"));
        assert!(reaper.contains("M2,\"Encore\",1:05.250,,,"));

        let audacity = format_audacity_labels(&cues);
        assert!(audacity.contains("2.500000\t2.500000\tOpening Song\n"));
        assert!(audacity.contains("65.250000\t65.250000\tEncore\n"));

        let dir = root.dir.clone();
        drop(root);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn embeds_wav_cue_chunks_mkv_chapters_and_mp4_chpl_verified_by_ffprobe() {
        let root = Take::new(&std::env::temp_dir(), true).unwrap();
        let cues = vec![
            CueEntry {
                title: "Set 1".into(),
                movie_ms: 0,
                master_frame: Some(0),
                sample_rate: Some(48_000),
            },
            CueEntry {
                title: "Midnight Song".into(),
                movie_ms: 1500,
                master_frame: Some(72_000),
                sample_rate: Some(48_000),
            },
        ];

        // 1) WAV cue + LIST adtl embedding.
        let src_wav = root.dir.join("Audio-001.wav");
        let mut wav = studio_audio::WavWriter::new(
            &root.dir,
            studio_audio::Format {
                rate: 48_000,
                channels: 2,
            },
        )
        .unwrap();
        wav.write(&[0.1f32, -0.1].repeat(480)).unwrap();
        wav.finish().unwrap();
        drop(wav);
        let dst_wav = root.dir.join("Audio-chapters.wav");
        assert_eq!(export_wav_with_cues(&src_wav, &dst_wav, &cues).unwrap(), 2);
        let wav_bytes = fs::read(&dst_wav).unwrap();
        assert!(wav_bytes.windows(4).any(|w| w == b"cue "));
        assert!(wav_bytes.windows(4).any(|w| w == b"adtl"));
        assert!(wav_bytes.windows(13).any(|w| w == b"Midnight Song"));
        assert!(export_wav_with_cues(&src_wav, &dst_wav, &cues).is_err());

        // 2) Synthetic MKV with chapters.
        let mut mkv = Vec::new();
        ebml_group(&mut mkv, ID_EBML, |out| {
            ebml_number(out, 0x4286, 1);
            ebml_number(out, 0x42F7, 1);
            ebml_number(out, 0x42F2, 4);
            ebml_number(out, 0x42F3, 8);
            ebml_field(out, 0x4282, b"matroska");
            ebml_number(out, 0x4287, 4);
            ebml_number(out, 0x4285, 2);
        });
        mkv.extend_from_slice(&[
            0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ]);
        ebml_group(&mut mkv, ID_INFO, |out| {
            ebml_number(out, ID_TIMESCALE, 1000)
        });
        ebml_group(&mut mkv, ID_TRACKS, |out| {
            ebml_group(out, 0xAE, |out| {
                ebml_number(out, 0xD7, 1);
                ebml_number(out, 0x73C5, 1);
                ebml_number(out, 0x83, 1);
                ebml_field(out, 0x86, b"V_UNCOMPRESSED");
                ebml_field(out, 0x63A2, b"NV12");
                ebml_group(out, 0xE0, |out| {
                    ebml_number(out, 0xB0, 64);
                    ebml_number(out, 0xBA, 64);
                    ebml_field(out, 0x2EB524, b"NV12");
                });
            });
        });
        ebml_group(&mut mkv, ID_CLUSTER, |out| {
            ebml_number(out, ID_TIMESTAMP, 0);
            let mut sb = vec![0x81, 0, 0, 0x80];
            sb.resize(4 + 64 * 64 * 3 / 2, 128);
            ebml_field(out, 0xA3, &sb);
        });
        let src_mkv = root.dir.join("Src.mkv");
        let dst_mkv = root.dir.join("Out-chapters.mkv");
        fs::write(&src_mkv, &mkv).unwrap();
        assert_eq!(
            export_mkv_with_chapters(&src_mkv, &dst_mkv, &cues).unwrap(),
            2
        );

        // 3) Synthetic MP4 with udta/chpl.
        let mut mp4 = Vec::new();
        mp4.extend_from_slice(&mp4_box(b"ftyp", b"mp42\x00\x00\x00\x00mp42isom"));
        let mut mvhd = vec![0u8; 96];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&2000u32.to_be_bytes());
        mp4.extend_from_slice(&mp4_box(b"moov", &mp4_box(b"mvhd", &mvhd)));
        let src_mp4 = root.dir.join("Src.mp4");
        let dst_mp4 = root.dir.join("Out-chapters.mp4");
        fs::write(&src_mp4, &mp4).unwrap();
        assert_eq!(
            export_mp4_with_chapters(&src_mp4, &dst_mp4, &cues).unwrap(),
            2
        );

        if Command::new("ffprobe").arg("-version").output().is_ok() {
            for media in [&dst_mkv, &dst_mp4] {
                let probe = Command::new("ffprobe")
                    .args(["-v", "error", "-show_chapters", "-of", "json"])
                    .arg(media)
                    .output()
                    .unwrap();
                assert!(
                    probe.status.success(),
                    "{}",
                    String::from_utf8_lossy(&probe.stderr)
                );
                let json: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
                let chapters = json["chapters"].as_array().unwrap();
                assert_eq!(chapters.len(), 2, "{media:?}: {json}");
                assert_eq!(chapters[0]["tags"]["title"], "Set 1");
                assert_eq!(chapters[1]["tags"]["title"], "Midnight Song");
            }
        }

        let dir = root.dir.clone();
        drop(root);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn export_mp4_chapters_shifts_fragmented_moof_and_mfra_offsets() {
        let root = Take::new(&std::env::temp_dir(), true).unwrap();
        let ftyp = mp4_box(b"ftyp", b"mp42\x00\x00\x00\x00mp42isom");
        let mut mvhd = vec![0u8; 96];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&2000u32.to_be_bytes());
        let moov = mp4_box(b"moov", &mp4_box(b"mvhd", &mvhd));

        let orig_moof_off = (ftyp.len() + moov.len()) as u64;
        let mut tfhd = Vec::new();
        tfhd.extend_from_slice(&[0, 0, 0, 1]); // base-data-offset-present
        tfhd.extend_from_slice(&1u32.to_be_bytes());
        tfhd.extend_from_slice(&orig_moof_off.to_be_bytes());
        let moof = mp4_box(b"moof", &mp4_box(b"traf", &mp4_box(b"tfhd", &tfhd)));
        let mdat = mp4_box(b"mdat", &[0x11, 0x22, 0x33, 0x44]);

        let mut tfra = Vec::new();
        tfra.extend_from_slice(&[1, 0, 0, 0]); // version = 1
        tfra.extend_from_slice(&1u32.to_be_bytes()); // track_id
        tfra.extend_from_slice(&0u32.to_be_bytes()); // 1-byte traf/trun/sample lengths
        tfra.extend_from_slice(&1u32.to_be_bytes()); // entry count
        tfra.extend_from_slice(&0u64.to_be_bytes()); // time
        tfra.extend_from_slice(&orig_moof_off.to_be_bytes()); // moof_offset
        tfra.extend_from_slice(&[1, 1, 1]);
        let mfra = mp4_box(b"mfra", &mp4_box(b"tfra", &tfra));

        let mut fmp4 = Vec::new();
        fmp4.extend_from_slice(&ftyp);
        fmp4.extend_from_slice(&moov);
        fmp4.extend_from_slice(&moof);
        fmp4.extend_from_slice(&mdat);
        fmp4.extend_from_slice(&mfra);

        let src = root.dir.join("frag.mp4");
        let dst = root.dir.join("frag-chapters.mp4");
        fs::write(&src, &fmp4).unwrap();

        let cues = vec![CueEntry {
            title: "Encore".into(),
            movie_ms: 500,
            master_frame: None,
            sample_rate: None,
        }];
        assert_eq!(export_mp4_with_chapters(&src, &dst, &cues).unwrap(), 1);

        let out = fs::read(&dst).unwrap();
        let expected_delta = out.len() as u64 - fmp4.len() as u64;
        assert!(expected_delta > 0);
        let shifted_moof_off = orig_moof_off + expected_delta;
        let expected_bytes = shifted_moof_off.to_be_bytes();
        let moof_pos = out.windows(4).position(|w| w == b"moof").unwrap() - 4;
        assert_eq!(moof_pos as u64, shifted_moof_off);
        // Both tfhd base_data_offset and tfra moof_offset must equal shifted_moof_off.
        assert_eq!(out.windows(8).filter(|w| *w == expected_bytes).count(), 2);

        if Command::new("ffmpeg").arg("-version").output().is_ok()
            && Command::new("ffprobe").arg("-version").output().is_ok()
        {
            let real_src = root.dir.join("real-frag.mp4");
            let real_dst = root.dir.join("real-frag-chapters.mp4");
            let status = Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=c=black:s=64x64:d=0.2",
                    "-r",
                    "30",
                    "-c:v",
                    "libx264",
                    "-movflags",
                    "+frag_keyframe+empty_moov",
                    "-f",
                    "mp4",
                ])
                .arg(&real_src)
                .arg("-y")
                .status()
                .unwrap();
            if status.success() {
                assert_eq!(
                    export_mp4_with_chapters(&real_src, &real_dst, &cues).unwrap(),
                    1
                );
                let dec = Command::new("ffmpeg")
                    .args(["-v", "error", "-i"])
                    .arg(&real_dst)
                    .args(["-f", "null", "-"])
                    .status()
                    .unwrap();
                assert!(
                    dec.success(),
                    "fragmented MP4 failed decode after chapter export"
                );
            }
        }

        let dir = root.dir.clone();
        drop(root);
        fs::remove_dir_all(dir).unwrap();
    }
}

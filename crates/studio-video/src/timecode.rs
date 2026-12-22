//! Embeds an ISO BMFF SMPTE timecode track (`tmcd`) into finalised MP4 files.
use crate::{
    chapters::{mp4_box, shift_mp4_chunk_offsets_in_place},
    create_file,
    recover_portable::{RemoveOnDrop, copy_span},
};
use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

pub(crate) const MAX_MP4_BOX_BYTES: u64 = 64 * 1024 * 1024;
static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

struct Mp4BoxSpan {
    offset: u64,
    hdr: u64,
    size: u64,
    kind: [u8; 4],
}

fn scan_top_level_boxes(
    reader: &mut BufReader<File>,
    file_len: u64,
) -> io::Result<Vec<Mp4BoxSpan>> {
    let mut offset = 0u64;
    let mut spans = Vec::new();
    while offset + 8 <= file_len {
        reader.seek(SeekFrom::Start(offset))?;
        let mut head = [0u8; 8];
        reader.read_exact(&mut head)?;
        let sz32 = u32::from_be_bytes(head[0..4].try_into().unwrap()) as u64;
        let kind: [u8; 4] = head[4..8].try_into().unwrap();
        let (hdr, size) = if sz32 == 1 && offset + 16 <= file_len {
            let mut ext = [0u8; 8];
            reader.read_exact(&mut ext)?;
            (16, u64::from_be_bytes(ext))
        } else if sz32 == 0 {
            (8, file_len - offset)
        } else {
            (8, sz32)
        };
        if size < hdr || offset + size > file_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid MP4 box size",
            ));
        }
        spans.push(Mp4BoxSpan {
            offset,
            hdr,
            size,
            kind,
        });
        offset += size;
    }
    Ok(spans)
}

fn find_handler_type(trak_payload: &[u8]) -> Option<[u8; 4]> {
    let mut pos = 0usize;
    while pos + 8 <= trak_payload.len() {
        let size = u32::from_be_bytes(trak_payload[pos..pos + 4].try_into().ok()?) as usize;
        let kind: [u8; 4] = trak_payload[pos + 4..pos + 8].try_into().ok()?;
        if size < 8 || pos + size > trak_payload.len() {
            break;
        }
        let body = &trak_payload[pos + 8..pos + size];
        if &kind == b"mdia" {
            let mut mpos = 0usize;
            while mpos + 8 <= body.len() {
                let msize = u32::from_be_bytes(body[mpos..mpos + 4].try_into().ok()?) as usize;
                let mkind: [u8; 4] = body[mpos + 4..mpos + 8].try_into().ok()?;
                if msize < 8 || mpos + msize > body.len() {
                    break;
                }
                if &mkind == b"hdlr" && msize >= 20 {
                    return body[mpos + 16..mpos + 20].try_into().ok();
                }
                mpos += msize;
            }
        }
        pos += size;
    }
    None
}

fn parse_mvhd_duration_and_next_id(payload: &[u8]) -> Option<(u32, u32, u32)> {
    if payload.len() < 4 {
        return None;
    }
    let version = payload[0];
    let (timescale, duration, next_id_off) = if version == 1 {
        if payload.len() < 112 {
            return None;
        }
        let ts = u32::from_be_bytes(payload[20..24].try_into().ok()?);
        let dur = u64::from_be_bytes(payload[24..32].try_into().ok()?);
        (ts, dur.min(u64::from(u32::MAX)) as u32, payload.len() - 4)
    } else {
        if payload.len() < 100 {
            return None;
        }
        let ts = u32::from_be_bytes(payload[12..16].try_into().ok()?);
        let dur = u32::from_be_bytes(payload[16..20].try_into().ok()?);
        (ts, dur, payload.len() - 4)
    };
    let next_id = u32::from_be_bytes(payload[next_id_off..next_id_off + 4].try_into().ok()?);
    Some((timescale, duration, next_id))
}

fn build_tmcd_trak(
    track_id: u32,
    tkhd_duration: u32,
    fps_num: u32,
    fps_den: u32,
    nom_fps: u8,
) -> (Vec<u8>, usize) {
    // 1. tkhd (84B payload -> 92B box)
    let mut tkhd = Vec::with_capacity(84);
    tkhd.extend_from_slice(&[0, 0, 0, 2]); // version=0, flags=2 (in movie)
    tkhd.extend_from_slice(&0u32.to_be_bytes()); // creation
    tkhd.extend_from_slice(&0u32.to_be_bytes()); // modification
    tkhd.extend_from_slice(&track_id.to_be_bytes());
    tkhd.extend_from_slice(&0u32.to_be_bytes()); // reserved
    tkhd.extend_from_slice(&tkhd_duration.to_be_bytes());
    tkhd.extend_from_slice(&[0u8; 8]); // reserved
    tkhd.extend_from_slice(&[0u8; 8]); // layer, alternate_group, volume, reserved
    for val in [
        0x0001_0000u32,
        0,
        0,
        0,
        0x0001_0000u32,
        0,
        0,
        0,
        0x4000_0000u32,
    ] {
        tkhd.extend_from_slice(&val.to_be_bytes());
    }
    tkhd.extend_from_slice(&0u32.to_be_bytes()); // width
    tkhd.extend_from_slice(&0u32.to_be_bytes()); // height
    let tkhd_box = mp4_box(b"tkhd", &tkhd);

    // 2. mdhd (24B payload -> 32B box)
    let mut mdhd = Vec::with_capacity(24);
    mdhd.extend_from_slice(&[0u8; 12]); // v/f + ctime + mtime
    mdhd.extend_from_slice(&fps_num.to_be_bytes());
    mdhd.extend_from_slice(&fps_den.to_be_bytes());
    mdhd.extend_from_slice(&0x15c7u16.to_be_bytes()); // "eng"
    mdhd.extend_from_slice(&0u16.to_be_bytes());
    let mdhd_box = mp4_box(b"mdhd", &mdhd);

    // 3. hdlr (40B payload -> 48B box)
    let mut hdlr = Vec::with_capacity(40);
    hdlr.extend_from_slice(&[0u8; 8]);
    hdlr.extend_from_slice(b"tmcd");
    hdlr.extend_from_slice(&[0u8; 12]);
    hdlr.extend_from_slice(b"TimeCodeHandler\0");
    let hdlr_box = mp4_box(b"hdlr", &hdlr);

    // 4. minf -> nmhd + dinf + stbl
    let nmhd_box = mp4_box(b"nmhd", &[0u8; 4]);
    let url_box = mp4_box(b"url ", &[0, 0, 0, 1]);
    let mut dref = Vec::with_capacity(8 + url_box.len());
    dref.extend_from_slice(&0u32.to_be_bytes());
    dref.extend_from_slice(&1u32.to_be_bytes());
    dref.extend_from_slice(&url_box);
    let dinf_box = mp4_box(b"dinf", &mp4_box(b"dref", &dref));

    // stsd (44B payload -> 52B box)
    let mut tmcd_entry = Vec::with_capacity(28);
    tmcd_entry.extend_from_slice(&[0u8; 6]); // reserved
    tmcd_entry.extend_from_slice(&1u16.to_be_bytes()); // data_ref_index
    tmcd_entry.extend_from_slice(&0u32.to_be_bytes()); // reserved
    tmcd_entry.extend_from_slice(&0u32.to_be_bytes()); // flags (non-drop)
    tmcd_entry.extend_from_slice(&fps_num.to_be_bytes());
    tmcd_entry.extend_from_slice(&fps_den.to_be_bytes());
    tmcd_entry.push(nom_fps);
    tmcd_entry.extend_from_slice(&[0u8; 3]);
    let tmcd_entry_box = mp4_box(b"tmcd", &tmcd_entry);
    let mut stsd = Vec::with_capacity(8 + tmcd_entry_box.len());
    stsd.extend_from_slice(&0u32.to_be_bytes());
    stsd.extend_from_slice(&1u32.to_be_bytes());
    stsd.extend_from_slice(&tmcd_entry_box);
    let stsd_box = mp4_box(b"stsd", &stsd);

    let mut stts = Vec::with_capacity(16);
    stts.extend_from_slice(&0u32.to_be_bytes());
    stts.extend_from_slice(&1u32.to_be_bytes());
    stts.extend_from_slice(&1u32.to_be_bytes());
    stts.extend_from_slice(&fps_den.to_be_bytes());
    let stts_box = mp4_box(b"stts", &stts);

    let mut stsc = Vec::with_capacity(20);
    stsc.extend_from_slice(&0u32.to_be_bytes());
    stsc.extend_from_slice(&1u32.to_be_bytes());
    stsc.extend_from_slice(&1u32.to_be_bytes());
    stsc.extend_from_slice(&1u32.to_be_bytes());
    stsc.extend_from_slice(&1u32.to_be_bytes());
    let stsc_box = mp4_box(b"stsc", &stsc);

    let mut stsz = Vec::with_capacity(12);
    stsz.extend_from_slice(&0u32.to_be_bytes());
    stsz.extend_from_slice(&4u32.to_be_bytes()); // constant 4-byte sample
    stsz.extend_from_slice(&1u32.to_be_bytes());
    let stsz_box = mp4_box(b"stsz", &stsz);

    let mut co64 = Vec::with_capacity(16);
    co64.extend_from_slice(&0u32.to_be_bytes());
    co64.extend_from_slice(&1u32.to_be_bytes());
    co64.extend_from_slice(&0u64.to_be_bytes()); // patched once final offset known
    let co64_box = mp4_box(b"co64", &co64);

    let mut stbl_payload = Vec::new();
    stbl_payload.extend_from_slice(&stsd_box);
    stbl_payload.extend_from_slice(&stts_box);
    stbl_payload.extend_from_slice(&stsc_box);
    stbl_payload.extend_from_slice(&stsz_box);
    let co64_offset_in_stbl = stbl_payload.len() + 16; // 8B co64 hdr + 4B v/f + 4B count
    stbl_payload.extend_from_slice(&co64_box);
    let stbl_box = mp4_box(b"stbl", &stbl_payload);

    let mut minf_payload = Vec::new();
    minf_payload.extend_from_slice(&nmhd_box);
    minf_payload.extend_from_slice(&dinf_box);
    let co64_offset_in_minf = minf_payload.len() + 8 + co64_offset_in_stbl;
    minf_payload.extend_from_slice(&stbl_box);
    let minf_box = mp4_box(b"minf", &minf_payload);

    let mut mdia_payload = Vec::new();
    mdia_payload.extend_from_slice(&mdhd_box);
    mdia_payload.extend_from_slice(&hdlr_box);
    let co64_offset_in_mdia = mdia_payload.len() + 8 + co64_offset_in_minf;
    mdia_payload.extend_from_slice(&minf_box);
    let mdia_box = mp4_box(b"mdia", &mdia_payload);

    let mut trak_payload = Vec::new();
    trak_payload.extend_from_slice(&tkhd_box);
    let co64_offset_in_trak = 8 + trak_payload.len() + 8 + co64_offset_in_mdia;
    trak_payload.extend_from_slice(&mdia_box);
    (mp4_box(b"trak", &trak_payload), co64_offset_in_trak)
}

pub(crate) fn shift_moof_base_offsets_in_place(
    moof_payload: &mut [u8],
    threshold: u64,
    delta: i64,
) {
    if delta == 0 {
        return;
    }
    let mut pos = 0usize;
    while pos + 8 <= moof_payload.len() {
        let size = u32::from_be_bytes(moof_payload[pos..pos + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = moof_payload[pos + 4..pos + 8].try_into().unwrap();
        if size < 8 || pos + size > moof_payload.len() {
            break;
        }
        let body = &mut moof_payload[pos + 8..pos + size];
        if &kind == b"traf" {
            let mut tpos = 0usize;
            while tpos + 8 <= body.len() {
                let tsize = u32::from_be_bytes(body[tpos..tpos + 4].try_into().unwrap()) as usize;
                let tkind: [u8; 4] = body[tpos + 4..tpos + 8].try_into().unwrap();
                if tsize < 8 || tpos + tsize > body.len() {
                    break;
                }
                let tbody = &mut body[tpos + 8..tpos + tsize];
                if &tkind == b"tfhd" && tbody.len() >= 16 {
                    let flags = u32::from_be_bytes(tbody[0..4].try_into().unwrap()) & 0x00ff_ffff;
                    if (flags & 0x0000_0001) != 0 {
                        let cur = u64::from_be_bytes(tbody[8..16].try_into().unwrap());
                        if cur >= threshold {
                            let shifted = (cur as i128 + i128::from(delta)).max(0) as u64;
                            tbody[8..16].copy_from_slice(&shifted.to_be_bytes());
                        }
                    }
                }
                tpos += tsize;
            }
        }
        pos += size;
    }
}

pub(crate) fn shift_mfra_offsets_in_place(mfra_payload: &mut [u8], threshold: u64, delta: i64) {
    if delta == 0 {
        return;
    }
    let mut pos = 0usize;
    while pos + 8 <= mfra_payload.len() {
        let size = u32::from_be_bytes(mfra_payload[pos..pos + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = mfra_payload[pos + 4..pos + 8].try_into().unwrap();
        if size < 8 || pos + size > mfra_payload.len() {
            break;
        }
        let body = &mut mfra_payload[pos + 8..pos + size];
        if &kind == b"tfra" && body.len() >= 16 {
            let version = body[0];
            let traf_len = usize::from(((body[11] >> 4) & 3) + 1);
            let trun_len = usize::from(((body[11] >> 2) & 3) + 1);
            let sample_len = usize::from((body[11] & 3) + 1);
            let count = u32::from_be_bytes(body[12..16].try_into().unwrap()) as usize;
            let suffix = traf_len + trun_len + sample_len;
            let mut off = 16usize;
            for _ in 0..count {
                if version == 1 {
                    if off + 16 + suffix > body.len() {
                        break;
                    }
                    let cur = u64::from_be_bytes(body[off + 8..off + 16].try_into().unwrap());
                    if cur >= threshold {
                        let shifted = (cur as i128 + i128::from(delta)).max(0) as u64;
                        body[off + 8..off + 16].copy_from_slice(&shifted.to_be_bytes());
                    }
                    off += 16 + suffix;
                } else {
                    if off + 8 + suffix > body.len() {
                        break;
                    }
                    let cur = u32::from_be_bytes(body[off + 4..off + 8].try_into().unwrap()) as i64;
                    if cur as u64 >= threshold {
                        let shifted = (cur + delta).clamp(0, i64::from(u32::MAX)) as u32;
                        body[off + 4..off + 8].copy_from_slice(&shifted.to_be_bytes());
                    }
                    off += 8 + suffix;
                }
            }
        }
        pos += size;
    }
}

/// Embed a valid ISO BMFF `tmcd` timecode track referencing the first video
/// track into a completed `.mp4` recording atomically via a temp sibling file.
pub fn embed_mp4_timecode(
    path: &Path,
    start_frame: u32,
    fps_num: u32,
    fps_den: u32,
) -> io::Result<()> {
    let fps_num = fps_num.max(1);
    let fps_den = fps_den.max(1);
    let nom_fps = ((fps_num + fps_den / 2) / fps_den).clamp(1, 255) as u8;

    let file_len = fs::metadata(path)?.len();
    let mut reader = BufReader::new(File::open(path)?);
    let spans = scan_top_level_boxes(&mut reader, file_len)?;
    let moov_span = spans
        .iter()
        .find(|b| &b.kind == b"moov")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing moov"))?;

    let old_moov_end = moov_span.offset + moov_span.size;
    let old_moov_payload_len = moov_span.size - moov_span.hdr;
    if old_moov_payload_len > MAX_MP4_BOX_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "MP4 box too large",
        ));
    }
    let mut old_moov_payload = vec![0u8; old_moov_payload_len as usize];
    reader.seek(SeekFrom::Start(moov_span.offset + moov_span.hdr))?;
    reader.read_exact(&mut old_moov_payload)?;

    // Parse existing moov children to check for existing tmcd, locate mvhd & video trak.
    let mut children = Vec::new();
    let mut cpos = 0usize;
    let mut mvhd_info = None;
    let mut first_video_idx = None;
    while cpos + 8 <= old_moov_payload.len() {
        let size =
            u32::from_be_bytes(old_moov_payload[cpos..cpos + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = old_moov_payload[cpos + 4..cpos + 8].try_into().unwrap();
        if size < 8 || cpos + size > old_moov_payload.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "corrupt moov child",
            ));
        }
        let body = old_moov_payload[cpos + 8..cpos + size].to_vec();
        if &kind == b"trak" {
            match find_handler_type(&body).as_ref() {
                Some(b"tmcd") => return Ok(()),
                Some(b"vide") if first_video_idx.is_none() => {
                    first_video_idx = Some(children.len())
                }
                _ => {}
            }
        } else if &kind == b"mvhd" {
            mvhd_info = parse_mvhd_duration_and_next_id(&body);
        }
        children.push((kind, body));
        cpos += size;
    }

    let (mvhd_ts, mvhd_dur, next_track_id) = mvhd_info
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing or invalid mvhd"))?;
    let video_idx = first_video_idx
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no video trak"))?;
    let tmcd_id = next_track_id.max(3);

    // Build updated mvhd & attach tref/tmcd to the first video trak.
    if let Some((_, mvhd_body)) = children.iter_mut().find(|(k, _)| k == b"mvhd") {
        let off = mvhd_body.len() - 4;
        mvhd_body[off..off + 4].copy_from_slice(&(tmcd_id + 1).to_be_bytes());
    }
    let tref_box = mp4_box(b"tref", &mp4_box(b"tmcd", &tmcd_id.to_be_bytes()));
    children[video_idx].1.extend_from_slice(&tref_box);

    let tkhd_dur = if mvhd_dur > 0 {
        mvhd_dur
    } else if mvhd_ts > 0 {
        (u64::from(mvhd_ts) * u64::from(fps_den) / u64::from(fps_num)).max(1) as u32
    } else {
        1
    };

    let mut existing_children_bytes = Vec::with_capacity(old_moov_payload.len() + 64);
    for (kind, body) in &children {
        existing_children_bytes.extend_from_slice(&mp4_box(kind, body));
    }
    let (mut tmcd_trak, co64_in_tmcd) =
        build_tmcd_trak(tmcd_id, tkhd_dur, fps_num, fps_den, nom_fps);

    let new_moov_size = 8 + existing_children_bytes.len() + tmcd_trak.len();
    let delta_moov = new_moov_size as i64 - moov_span.size as i64;

    // Shift pre-existing track offsets ONLY (never double-shifting our new tmcd trak).
    shift_mp4_chunk_offsets_in_place(&mut existing_children_bytes, old_moov_end, delta_moov);

    let trailing_mfra_offset = spans
        .last()
        .filter(|s| &s.kind == b"mfra" && s.offset >= old_moov_end)
        .map(|s| s.offset);
    let mdat_insert_orig_off = trailing_mfra_offset.unwrap_or(file_len);
    let our_mdat_final_off = (mdat_insert_orig_off as i128 + i128::from(delta_moov)) as u64;
    let our_sample_offset = our_mdat_final_off + 8;
    tmcd_trak[co64_in_tmcd..co64_in_tmcd + 8].copy_from_slice(&our_sample_offset.to_be_bytes());

    let mut new_moov_payload = Vec::with_capacity(existing_children_bytes.len() + tmcd_trak.len());
    new_moov_payload.extend_from_slice(&existing_children_bytes);
    new_moov_payload.extend_from_slice(&tmcd_trak);
    let new_moov_box = mp4_box(b"moov", &new_moov_payload);

    let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(
        ".{}.tc-tmp-{}-{seq}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("video"),
        std::process::id()
    ));
    let mut guard = RemoveOnDrop {
        path: &tmp,
        keep: false,
    };
    {
        let mut out = BufWriter::new(create_file(&tmp)?);
        let mdat_box = mp4_box(b"mdat", &start_frame.to_be_bytes());
        let mut wrote_mdat = false;
        for span in spans {
            if trailing_mfra_offset == Some(span.offset) {
                let payload_len = span.size - span.hdr;
                if payload_len > MAX_MP4_BOX_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "MP4 box too large",
                    ));
                }
                out.write_all(&mdat_box)?;
                wrote_mdat = true;
                let mut mfra_payload = vec![0u8; payload_len as usize];
                reader.seek(SeekFrom::Start(span.offset + span.hdr))?;
                reader.read_exact(&mut mfra_payload)?;
                shift_mfra_offsets_in_place(&mut mfra_payload, old_moov_end, delta_moov);
                out.write_all(&mp4_box(b"mfra", &mfra_payload))?;
            } else if &span.kind == b"moov" {
                out.write_all(&new_moov_box)?;
            } else if &span.kind == b"moof" && span.size > span.hdr {
                let payload_len = span.size - span.hdr;
                if payload_len > MAX_MP4_BOX_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "MP4 box too large",
                    ));
                }
                let mut moof_payload = vec![0u8; payload_len as usize];
                reader.seek(SeekFrom::Start(span.offset + span.hdr))?;
                reader.read_exact(&mut moof_payload)?;
                shift_moof_base_offsets_in_place(&mut moof_payload, old_moov_end, delta_moov);
                out.write_all(&mp4_box(b"moof", &moof_payload))?;
            } else {
                copy_span(&mut reader, &mut out, span.offset, span.size)?;
            }
        }
        if !wrote_mdat {
            out.write_all(&mdat_box)?;
        }
        out.flush()?;
        out.get_ref().sync_all()?;
    }
    fs::rename(&tmp, path)?;
    guard.keep = true;
    Ok(())
}

/// Embeds a SMPTE timecode track (`tmcd`) into a finalised `.mp4` file.
///
/// # Safety
///
/// `path`, when non-null, must point to a valid NUL-terminated UTF-8 string
/// readable for the duration of this call.
#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sf_embed_mp4_timecode(
    path: *const std::ffi::c_char,
    start_frame: u32,
    fps_num: u32,
    fps_den: u32,
) -> bool {
    if path.is_null() {
        return false;
    }
    // SAFETY: caller provides a NUL-terminated UTF-8 filesystem path synchronously.
    let Ok(cstr) = (unsafe { std::ffi::CStr::from_ptr(path) }).to_str() else {
        return false;
    };
    embed_mp4_timecode(Path::new(cstr), start_frame, fps_num, fps_den).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn embeds_tmcd_track_into_regular_and_fragmented_mp4_cleanly() {
        if Command::new("ffmpeg").arg("-version").output().is_err()
            || Command::new("ffprobe").arg("-version").output().is_err()
        {
            return;
        }
        let dir = std::env::temp_dir().join(format!("studio-tmcd-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();

        let start_frame = 12 * 3600 * 30 + 34 * 60 * 30 + 56 * 30;
        for (name, extra) in [
            ("regular.mp4", vec!["-movflags", "+faststart"]),
            (
                "fragmented.mp4",
                vec!["-movflags", "+frag_keyframe+empty_moov"],
            ),
        ] {
            let path = dir.join(name);
            let mut cmd = Command::new("ffmpeg");
            cmd.args([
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
            ]);
            cmd.args(&extra);
            cmd.args(["-f", "mp4"]).arg(&path).arg("-y");
            if !cmd.status().is_ok_and(|s| s.success()) {
                // Skip if stripped headless ffmpeg build lacks libx264 on this host.
                let _ = fs::remove_dir_all(&dir);
                return;
            }
            embed_mp4_timecode(&path, start_frame, 30, 1).unwrap();
            let probe = Command::new("ffprobe")
                .args(["-v", "error", "-show_streams", "-of", "json"])
                .arg(&path)
                .output()
                .unwrap();
            assert!(probe.status.success());
            let info: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
            let streams = info["streams"].as_array().unwrap();
            assert!(
                streams
                    .iter()
                    .any(|s| s["codec_tag_string"] == "tmcd"
                        && s["tags"]["timecode"] == "12:34:56:00"),
                "{name}: {info}"
            );
            assert!(
                streams
                    .iter()
                    .any(|s| s["codec_type"] == "video" && s["tags"]["timecode"] == "12:34:56:00"),
                "{name}: {info}"
            );
            let dec = Command::new("ffmpeg")
                .args(["-v", "error", "-i"])
                .arg(&path)
                .args(["-f", "null", "-"])
                .status()
                .unwrap();
            assert!(dec.success(), "decode failed after tmcd embed on {name}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn oversized_mp4_box_headers_fail_cleanly_without_panicking() {
        let dir = std::env::temp_dir().join(format!("studio-tmcd-oversize-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        let path = dir.join("oversize.mp4");
        let box_len = MAX_MP4_BOX_BYTES + 1024;
        {
            let mut file = File::create(&path).unwrap();
            file.write_all(&(box_len as u32).to_be_bytes()).unwrap();
            file.write_all(b"moov").unwrap();
            file.set_len(box_len).unwrap();
        }
        let err = embed_mp4_timecode(&path, 0, 30, 1).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        fs::remove_dir_all(&dir).unwrap();
    }
}

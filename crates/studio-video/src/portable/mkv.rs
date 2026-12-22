//! Two fixed Matroska tracks. Every camera frame is a keyframe. Small,
//! complete clusters remain readable if recording ends before the index.
use crate::{ColourSpace, PixelFormat, VideoProfile, create_file};
use chrono::{Local, Timelike};
use std::{
    fs::File,
    io::{self, BufWriter, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use studio_audio::Format;

const CUES: u32 = 0x1c53bb6b;
const SECOND: u64 = 1_000_000;

fn header(out: &mut Vec<u8>, id: u32, size: usize) {
    let id_bytes = id.to_be_bytes();
    out.extend_from_slice(&id_bytes[(id.leading_zeros() / 8) as usize..]);
    // Fixed four-byte EBML size, reserving the all-ones unknown length.
    assert!(size < 0x0fff_ffff);
    out.extend_from_slice(&(0x1000_0000 | size as u32).to_be_bytes());
}

fn field(out: &mut Vec<u8>, id: u32, bytes: &[u8]) {
    header(out, id, bytes.len());
    out.extend_from_slice(bytes);
}

fn number(out: &mut Vec<u8>, id: u32, n: u64) {
    field(
        out,
        id,
        &n.to_be_bytes()[((n.leading_zeros() / 8) as usize).min(7)..],
    );
}

fn group(out: &mut Vec<u8>, id: u32, append: impl FnOnce(&mut Vec<u8>)) {
    header(out, id, 0);
    let start = out.len();
    append(out);
    let size = out.len() - start;
    assert!(size < 0x0fff_ffff);
    out[start - 4..start].copy_from_slice(&(0x1000_0000 | size as u32).to_be_bytes());
}

fn fourcc_for_pixel_format(fmt: PixelFormat) -> Option<&'static [u8; 4]> {
    match fmt {
        PixelFormat::Nv12 => Some(b"NV12"),
        PixelFormat::P010 => Some(b"P010"),
        PixelFormat::Yuyv => Some(b"YUY2"),
        PixelFormat::Uyvy => Some(b"UYVY"),
        PixelFormat::Bgra => Some(b"BGRA"),
        PixelFormat::Mjpeg => None,
    }
}

#[derive(Clone)]
pub(crate) struct EncodedTrack {
    pub is_hevc: bool,
    pub codec_private: Vec<u8>,
}

fn tracks(
    out: &mut Vec<u8>,
    audio: Option<Format>,
    profile: VideoProfile,
    encoded: Option<&EncodedTrack>,
) -> u64 {
    let mut interval = 0;
    let codec_id: &[u8] = if let Some(enc) = encoded {
        if enc.is_hevc {
            b"V_MPEGH/ISO/HEVC"
        } else {
            b"V_MPEG4/ISO/AVC"
        }
    } else if profile.pixel_format == PixelFormat::Mjpeg {
        b"V_MJPEG"
    } else {
        b"V_UNCOMPRESSED"
    };
    let (matrix, primaries, transfer) = match profile.colour {
        ColourSpace::Rec709 => (1u64, 1u64, 1u64),
        ColourSpace::Rec2020Hlg => (9, 9, 18),
        ColourSpace::Rec2020Pq => (9, 9, 16),
    };
    let bits = if profile.pixel_format.is_10bit() {
        10u64
    } else {
        8u64
    };
    group(out, 0x1654ae6b, |out| {
        group(out, 0xae, |out| {
            number(out, 0xd7, 1);
            number(out, 0x73c5, 1);
            number(out, 0x83, 1);
            field(out, 0x86, codec_id);
            if let Some(enc) = encoded {
                if !enc.codec_private.is_empty() {
                    field(out, 0x63a2, &enc.codec_private);
                }
            } else if let Some(fourcc) = fourcc_for_pixel_format(profile.pixel_format) {
                field(out, 0x63a2, fourcc);
            }
            // DefaultDuration is a playback hint in nanoseconds. Retain
            // variable packet timestamps and patch the mean on clean close.
            field(out, 0x23e383, &profile.frame_duration_ns().to_be_bytes());
            interval = (out.len() - 8) as u64;
            group(out, 0xe0, |out| {
                number(out, 0xb0, u64::from(profile.width));
                number(out, 0xba, u64::from(profile.height));
                if encoded.is_none()
                    && let Some(fourcc) = fourcc_for_pixel_format(profile.pixel_format)
                {
                    field(out, 0x2eb524, fourcc);
                }
                group(out, 0x55b0, |out| {
                    number(out, 0x55b1, matrix);
                    number(out, 0x55b2, bits);
                    number(out, 0x55b9, 1);
                    number(out, 0x55ba, transfer);
                    number(out, 0x55bb, primaries);
                });
            });
        });
        if let Some(format) = audio {
            group(out, 0xae, |out| {
                number(out, 0xd7, 2);
                number(out, 0x73c5, 2);
                number(out, 0x83, 2);
                field(out, 0x86, b"A_PCM/INT/LIT");
                group(out, 0xe1, |out| {
                    field(out, 0xb5, &f64::from(format.rate).to_be_bytes());
                    number(out, 0x9f, u64::from(format.channels));
                    number(out, 0x6264, 24);
                });
            });
        }
    });
    interval
}

fn seek_head(position: u64) -> Vec<u8> {
    let mut data = Vec::new();
    group(&mut data, 0x114d9b74, |out| {
        group(out, 0x4dbb, |out| {
            field(out, 0x53ab, &CUES.to_be_bytes());
            field(out, 0x53ac, &position.to_be_bytes());
        });
    });
    data
}

fn reserve(out: &mut Vec<u8>, len: usize) {
    // A Void uses a one-byte ID and the same four-byte size as all fields.
    field(out, 0xec, &vec![0; len - 5]);
}

pub(crate) struct Movie {
    dir: PathBuf,
    format: Option<Format>,
    profile: VideoProfile,
    encoded: Option<EncodedTrack>,
    part_max_bytes: u64,
    part_index: u32,
    total_bytes: u64,
    out: BufWriter<File>,
    segment: u64,
    position: u64,
    duration: u64,
    interval: u64,
    av_sync_offset_ms: i32,
    pictures: u64,
    first_picture: u64,
    last_picture: u64,
    index: Vec<u8>,
    next_cue: u64,
    scratch: Vec<u8>,
}

fn current_smpte_timecode(profile: VideoProfile) -> String {
    let now = Local::now();
    let fps_num = u64::from(profile.fps_num.max(1));
    let fps_den = u64::from(profile.fps_den.max(1));
    let nominal_fps = ((fps_num + fps_den / 2) / fps_den).max(1);
    let frame =
        (u64::from(now.nanosecond()) * fps_num / (1_000_000_000 * fps_den)).min(nominal_fps - 1);
    format!(
        "{:02}:{:02}:{:02}:{:02}",
        now.hour(),
        now.minute(),
        now.second(),
        frame
    )
}

fn open_part(
    dir: &Path,
    part_index: u32,
    format: Option<Format>,
    profile: VideoProfile,
    encoded: Option<&EncodedTrack>,
) -> io::Result<(BufWriter<File>, u64, u64, u64, u64)> {
    let mut out = BufWriter::new(create_file(
        &dir.join(format!("Video-{part_index:03}.mkv")),
    )?);
    let mut data = Vec::new();
    group(&mut data, 0x1a45dfa3, |out| {
        number(out, 0x4286, 1);
        number(out, 0x42f7, 1);
        number(out, 0x42f2, 4);
        number(out, 0x42f3, 8);
        field(out, 0x4282, b"matroska");
        number(out, 0x4287, 4);
        number(out, 0x4285, 2);
    });
    data.extend_from_slice(&[
        0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    ]);
    let segment = data.len() as u64;
    // Reserve space for a SeekHead pointing at the final cue table.
    reserve(&mut data, seek_head(0).len());
    let mut duration_field = Vec::new();
    field(&mut duration_field, 0x4489, &0f64.to_be_bytes());
    group(&mut data, 0x1549a966, |out| {
        number(out, 0x2ad7b1, 1000); // one tick per microsecond
        field(out, 0x4d80, b"Sapflow Studio");
        field(out, 0x5741, b"Sapflow Studio");
        reserve(out, duration_field.len()); // replaced with Duration on clean close
    });
    let duration = (data.len() - duration_field.len()) as u64;
    let interval = tracks(&mut data, format, profile, encoded);
    let tc = current_smpte_timecode(profile);
    group(&mut data, 0x1254c367, |out| {
        group(out, 0x7373, |out| {
            group(out, 0x63c0, |_| {});
            group(out, 0x67c8, |out| {
                field(out, 0x45a3, b"TIMECODE");
                field(out, 0x4487, tc.as_bytes());
            });
        });
    });
    out.write_all(&data)?;
    let position = data.len() as u64 - segment;
    Ok((out, segment, position, duration, interval))
}

#[allow(clippy::too_many_arguments)]
fn finish_part_writer(
    out: &mut BufWriter<File>,
    segment: u64,
    position: u64,
    duration: u64,
    interval: u64,
    pictures: u64,
    first_picture: u64,
    last_picture: u64,
    index: &[u8],
    us: u64,
) -> io::Result<()> {
    if index.is_empty() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let mut data = Vec::new();
    header(&mut data, CUES, index.len());
    out.write_all(&data)?;
    out.write_all(index)?;
    out.flush()?;
    out.get_ref().sync_data()?;
    let mut data = seek_head(position);
    out.seek(SeekFrom::Start(segment))?;
    out.write_all(&data)?;
    data.clear();
    field(&mut data, 0x4489, &(us as f64).to_be_bytes());
    out.seek(SeekFrom::Start(duration))?;
    out.write_all(&data)?;
    if pictures > 1 && last_picture > first_picture {
        let ns = (last_picture - first_picture) * 1000 / (pictures - 1);
        out.seek(SeekFrom::Start(interval))?;
        out.write_all(&ns.to_be_bytes())?;
    }
    out.flush()?;
    out.get_ref().sync_all()
}

impl Movie {
    pub fn bytes(&self) -> u64 {
        self.total_bytes + self.segment + self.position
    }
    #[cfg(test)]
    pub fn parts(&self) -> u32 {
        self.part_index
    }
    #[cfg(test)]
    pub fn new(dir: &Path, format: Option<Format>, profile: VideoProfile) -> io::Result<Self> {
        Self::new_with_part_limit(dir, format, profile, crate::DEFAULT_VIDEO_PART_MAX_BYTES)
    }
    #[cfg(test)]
    pub fn new_with_part_limit(
        dir: &Path,
        format: Option<Format>,
        profile: VideoProfile,
        part_max_bytes: u64,
    ) -> io::Result<Self> {
        Self::new_with_sync(dir, format, profile, part_max_bytes, 0)
    }

    pub fn new_with_sync(
        dir: &Path,
        format: Option<Format>,
        profile: VideoProfile,
        part_max_bytes: u64,
        av_sync_offset_ms: i32,
    ) -> io::Result<Self> {
        Self::new_internal(
            dir,
            format,
            profile,
            None,
            part_max_bytes,
            av_sync_offset_ms,
        )
    }

    #[cfg(test)]
    pub fn new_encoded(
        dir: &Path,
        format: Option<Format>,
        profile: VideoProfile,
        encoded: EncodedTrack,
        part_max_bytes: u64,
    ) -> io::Result<Self> {
        Self::new_encoded_with_sync(dir, format, profile, encoded, part_max_bytes, 0)
    }

    pub fn new_encoded_with_sync(
        dir: &Path,
        format: Option<Format>,
        profile: VideoProfile,
        encoded: EncodedTrack,
        part_max_bytes: u64,
        av_sync_offset_ms: i32,
    ) -> io::Result<Self> {
        Self::new_internal(
            dir,
            format,
            profile,
            Some(encoded),
            part_max_bytes,
            av_sync_offset_ms,
        )
    }

    fn new_internal(
        dir: &Path,
        format: Option<Format>,
        profile: VideoProfile,
        encoded: Option<EncodedTrack>,
        part_max_bytes: u64,
        av_sync_offset_ms: i32,
    ) -> io::Result<Self> {
        let (out, segment, position, duration, interval) =
            open_part(dir, 1, format, profile, encoded.as_ref())?;
        Ok(Self {
            dir: dir.to_path_buf(),
            format,
            profile,
            encoded,
            part_max_bytes,
            part_index: 1,
            total_bytes: 0,
            out,
            segment,
            position,
            duration,
            interval,
            av_sync_offset_ms,
            pictures: 0,
            first_picture: 0,
            last_picture: 0,
            index: vec![],
            next_cue: 0,
            scratch: vec![],
        })
    }

    fn roll_part(&mut self, us: u64) -> io::Result<()> {
        if self.part_index >= 999 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let end_us = us.max(self.last_picture);
        finish_part_writer(
            &mut self.out,
            self.segment,
            self.position,
            self.duration,
            self.interval,
            self.pictures,
            self.first_picture,
            self.last_picture,
            &self.index,
            end_us,
        )?;
        self.total_bytes += self.segment + self.position;
        self.part_index += 1;
        let (out, segment, position, duration, interval) = open_part(
            &self.dir,
            self.part_index,
            self.format,
            self.profile,
            self.encoded.as_ref(),
        )?;
        self.out = out;
        self.segment = segment;
        self.position = position;
        self.duration = duration;
        self.interval = interval;
        self.pictures = 0;
        self.first_picture = 0;
        self.last_picture = 0;
        self.index.clear();
        self.next_cue = 0;
        Ok(())
    }

    fn write_track_cluster(
        &mut self,
        us: u64,
        track: u8,
        flag: u8,
        bytes: &[u8],
    ) -> io::Result<()> {
        let data = &mut self.scratch;
        data.clear();
        header(data, 0x1f43b675, 0);
        number(data, 0xe7, us);
        header(data, 0xa3, bytes.len() + 4);
        data.extend_from_slice(&[track, 0, 0, flag]);
        data.extend_from_slice(bytes);
        let size = data.len() - 8;
        data[4..8].copy_from_slice(&(0x1000_0000 | size as u32).to_be_bytes());
        self.out.write_all(data)?;
        self.position += data.len() as u64;
        Ok(())
    }

    pub fn write(&mut self, us: u64, video: &[u8], pcm: &[u8]) -> io::Result<()> {
        self.write_sample(us, video, true, pcm)
    }

    pub fn write_sample(
        &mut self,
        us: u64,
        video: &[u8],
        keyframe: bool,
        pcm: &[u8],
    ) -> io::Result<()> {
        let shifted_video_us =
            if video.is_empty() || (self.encoded.is_some() && self.pictures == 0 && !keyframe) {
                None
            } else {
                let shifted = i128::from(us) + i128::from(self.av_sync_offset_ms) * 1000;
                (shifted >= 0).then_some(shifted as u64)
            };
        let can_roll = self.encoded.is_none() || keyframe;
        if let Some(v_us) = shifted_video_us
            && can_roll
            && self.part_max_bytes > 0
            && self.segment + self.position >= self.part_max_bytes
            && self.pictures > 0
        {
            self.roll_part(v_us)?;
        }
        let video_flag = if self.encoded.is_some() && !keyframe {
            0x00u8
        } else {
            0x80u8
        };
        if self.av_sync_offset_ms == 0 {
            if let Some(v_us) = shifted_video_us {
                if self.pictures == 0 {
                    self.first_picture = v_us;
                }
                self.last_picture = v_us;
                self.pictures += 1;
                if (self.encoded.is_none() || keyframe) && v_us >= self.next_cue {
                    group(&mut self.index, 0xbb, |out| {
                        number(out, 0xb3, v_us);
                        group(out, 0xb7, |out| {
                            number(out, 0xf7, 1);
                            number(out, 0xf1, self.position);
                        });
                    });
                    self.next_cue = v_us + SECOND;
                }
            }
            let video_bytes = if shifted_video_us.is_some() {
                video
            } else {
                &[]
            };
            if video_bytes.is_empty() && pcm.is_empty() {
                return Ok(());
            }
            let data = &mut self.scratch;
            data.clear();
            header(data, 0x1f43b675, 0);
            number(data, 0xe7, us);
            for (track, flag, bytes) in [(0x81u8, video_flag, video_bytes), (0x82u8, 0x80u8, pcm)] {
                if !bytes.is_empty() {
                    header(data, 0xa3, bytes.len() + 4);
                    data.extend_from_slice(&[track, 0, 0, flag]);
                    data.extend_from_slice(bytes);
                }
            }
            let size = data.len() - 8;
            data[4..8].copy_from_slice(&(0x1000_0000 | size as u32).to_be_bytes());
            self.out.write_all(data)?;
            self.position += data.len() as u64;
            return Ok(());
        }

        let record_and_write_video = |this: &mut Self, v_us: u64| -> io::Result<()> {
            if this.pictures == 0 {
                this.first_picture = v_us;
            }
            this.last_picture = v_us;
            this.pictures += 1;
            if (this.encoded.is_none() || keyframe) && v_us >= this.next_cue {
                group(&mut this.index, 0xbb, |out| {
                    number(out, 0xb3, v_us);
                    group(out, 0xb7, |out| {
                        number(out, 0xf7, 1);
                        number(out, 0xf1, this.position);
                    });
                });
                this.next_cue = v_us + SECOND;
            }
            this.write_track_cluster(v_us, 0x81u8, video_flag, video)
        };
        if self.av_sync_offset_ms < 0 {
            if let Some(v_us) = shifted_video_us {
                record_and_write_video(self, v_us)?;
            }
            if !pcm.is_empty() {
                self.write_track_cluster(us, 0x82u8, 0x80u8, pcm)?;
            }
        } else {
            if !pcm.is_empty() {
                self.write_track_cluster(us, 0x82u8, 0x80u8, pcm)?;
            }
            if let Some(v_us) = shifted_video_us {
                record_and_write_video(self, v_us)?;
            }
        }
        Ok(())
    }

    pub fn finish(mut self, us: u64) -> io::Result<()> {
        finish_part_writer(
            &mut self.out,
            self.segment,
            self.position,
            self.duration,
            self.interval,
            self.pictures,
            self.first_picture,
            self.last_picture,
            &self.index,
            us.max(self.last_picture),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Take;

    #[test]
    fn compressed_h264_and_hevc_mkv_tracks_roll_only_on_keyframes() {
        let fmt = Format {
            rate: 48_000,
            channels: 2,
        };
        for (is_hevc, needle) in [
            (false, b"V_MPEG4/ISO/AVC".as_slice()),
            (true, b"V_MPEGH/ISO/HEVC".as_slice()),
        ] {
            let root = Take::new(&std::env::temp_dir(), true).unwrap();
            let track = EncodedTrack {
                is_hevc,
                codec_private: vec![1, 2, 3, 4],
            };
            let mut movie =
                Movie::new_encoded(&root.dir, Some(fmt), VideoProfile::UHD4K60, track, 1).unwrap();
            // Frame 0 (IDR): first part receives frame even though next delta exceeds part_max.
            movie
                .write_sample(0, &[0, 0, 0, 2, 0x65, 1], true, &[0; 6])
                .unwrap();
            // Frame 1 (delta): must stay in part 1 (never roll on a P-frame!).
            movie
                .write_sample(16_667, &[0, 0, 0, 2, 0x41, 2], false, &[0; 6])
                .unwrap();
            assert_eq!(movie.parts(), 1);
            // Frame 2 (IDR): rolls cleanly into Video-002.mkv.
            movie
                .write_sample(33_333, &[0, 0, 0, 2, 0x65, 3], true, &[0; 6])
                .unwrap();
            assert_eq!(movie.parts(), 2);
            movie.finish(50_000).unwrap();
            let part1 = std::fs::read(root.dir.join("Video-001.mkv")).unwrap();
            assert!(part1.windows(needle.len()).any(|w| w == needle));
            assert!(root.dir.join("Video-002.mkv").is_file());
            let dir = root.dir.clone();
            drop(root);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn embeds_smpte_timecode_tag_and_applies_static_av_sync_offset() {
        use crate::portable::picture::Pattern;
        let fmt = Format {
            rate: 48_000,
            channels: 2,
        };
        let profile = VideoProfile {
            pixel_format: PixelFormat::Mjpeg,
            ..VideoProfile::HD720P30
        };
        for offset_ms in [-100i32, 120i32] {
            let mut pat = Pattern::new();
            let root = Take::new(&std::env::temp_dir(), true).unwrap();
            let mut movie = Movie::new_with_sync(
                &root.dir,
                Some(fmt),
                profile,
                crate::DEFAULT_VIDEO_PART_MAX_BYTES,
                offset_ms,
            )
            .unwrap();
            let f0 = pat.frame(0).unwrap();
            let f1 = pat.frame(150_000).unwrap();
            movie.write_sample(0, &f0.data, true, &[1; 6]).unwrap();
            movie
                .write_sample(150_000, &f1.data, true, &[2; 6])
                .unwrap();
            let written_pics = movie.pictures;
            movie.finish(200_000).unwrap();

            let path = root.dir.join("Video-001.mkv");
            let bytes = std::fs::read(&path).unwrap();
            assert!(bytes.windows(8).any(|w| w == b"TIMECODE"));
            if let Ok(out) = std::process::Command::new("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-show_entries",
                    "format_tags=TIMECODE",
                    "-of",
                    "default=nw=1:nk=1",
                ])
                .arg(&path)
                .output()
                && out.status.success()
            {
                let tc = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                let parts: Vec<&str> = tc.split(':').collect();
                assert_eq!(parts.len(), 4, "bad TIMECODE {tc:?}");
                assert!(
                    parts
                        .iter()
                        .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_digit()))
                );
            }
            if offset_ms < 0 {
                // Frame 0 (at 0 us - 100ms = -100ms) skipped; Frame 1 shifted to 50_000 us.
                assert_eq!(written_pics, 1);
            } else {
                assert_eq!(written_pics, 2);
            }
            let dir = root.dir.clone();
            drop(root);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

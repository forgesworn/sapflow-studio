//! Optional independent check on generated PCM only. FFmpeg consumes the
//! writer's actual packed bytes. No device, network, media files or logs.
use super::*;
use std::io::Write;
use std::process::{Command, Stdio};

fn reference(format: Format, signal: &[f32]) -> [f64; 4] {
    let mut bytes = Vec::new();
    crate::pcm24(signal, &mut bytes);
    let mut ffmpeg = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "s24le",
            "-ar",
        ])
        .arg(format.rate.to_string())
        .arg("-ac")
        .arg(format.channels.to_string())
        .args([
            "-i",
            "pipe:0",
            "-af",
            "ebur128=metadata=1:peak=true,aselect=eq(n\\,39),ametadata=print:file=-",
            "-f",
            "null",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("FFmpeg with ebur128");
    let sent = ffmpeg.stdin.take().unwrap().write_all(&bytes);
    let output = ffmpeg.wait_with_output().expect("scan PCM");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    sent.expect("pipe PCM");
    let metadata = String::from_utf8(output.stdout).unwrap();
    let field = |key: &str| {
        metadata
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .unwrap_or_else(|| panic!("missing {key} in {metadata}"))
            .parse::<f64>()
            .unwrap()
    };
    [
        field("lavfi.r128.M="),
        field("lavfi.r128.S="),
        field("lavfi.r128.I="),
        20. * field("lavfi.r128.true_peak=").log10(),
    ]
}

#[test]
#[ignore = "requires FFmpeg with ebur128 and true peak support on PATH"]
fn generated_pcm_against_ffmpeg_ebur128() {
    let mut errors = Vec::new();
    for (rate, channels, hz, name) in [
        (48000, 2, 1000., "stereo"),
        (44100, 1, 1000., "mono"),
        (96000, 2, 50., "bass"),
        (48000, 2, 3740., "gated"),
        (48000, 2, 1000., "gate boundary"),
        (44100, 2, 11025., "intersample"),
        (48000, 2, 18000., "treble"),
    ] {
        let format = Format { rate, channels };
        let mut signal = Vec::with_capacity(4 * rate as usize * channels as usize);
        for i in 0..4 * rate {
            let second = i / rate;
            let amplitude = match name {
                "gated" => [0.00001, 0.42, 0.001, 0.12][second as usize],
                // 3.6 s quiet then 400 ms loud. The 37 overlapping windows
                // contain 2.5 loud-window equivalents, putting the relative
                // gate just inside the quiet material's old 0.1 LU bin.
                "gate boundary" if i < 36 * rate / 10 => 10_f64.powf(-30.02 / 20.),
                "gate boundary" => {
                    ((37. * 10_f64.powf(-20.047 / 10.) - 34.5 * 10_f64.powf(-30.02 / 10.)) / 2.5)
                        .sqrt()
                }
                "intersample" => 1.12,
                "treble" => 0.9,
                _ => 0.1,
            };
            let offset = match name {
                "intersample" => PI / 4.,
                "treble" => PI / 8.,
                _ => 0.,
            };
            // Avoid an accidental edge transient in a steady-state peak test.
            let envelope = if name == "gate boundary" {
                1.
            } else {
                f64::from(i.min(4 * rate - 1 - i).min(256)) / 256.
            };
            let sample = (amplitude
                * envelope
                * (2. * PI * hz * f64::from(i) / f64::from(rate) + offset).sin())
                as f32;
            signal.push(sample);
            if channels == 2 {
                signal.push(if name == "stereo" { sample } else { -sample });
            }
        }
        let mut meter = Meter::new(format);
        for block in signal.chunks(751 * usize::from(channels)) {
            meter.observe(block);
        }
        let m = meter.finish();
        let studio = [
            m.momentary_lufs,
            m.short_term_lufs,
            m.integrated_lufs,
            m.true_peak_dbtp,
        ]
        .map(|value| f64::from(value.unwrap()));
        let external = reference(format, &signal);
        println!(
            "{name} {rate} Hz {channels} ch [M S I dBTP] Studio {studio:.3?}, FFmpeg {external:.3?}"
        );
        for (i, (ours, theirs)) in studio.into_iter().zip(external).enumerate() {
            if !ours.is_finite()
                || !theirs.is_finite()
                || (ours - theirs).abs() > [0.05, 0.05, 0.10, 0.15][i]
            {
                errors.push((name, i, ours, theirs));
            }
        }
    }
    assert!(errors.is_empty(), "{errors:?}");
}

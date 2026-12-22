# Studio 0.15.0-rc.1 · private rehearsal

Keep the previous app and open a copy of the show. Follow the
[package and upgrade checks](PACKAGING.md). No operator needs to replace
an installed version to test this build.

## What changes during a show

- The video desk shares its selected mix with the 24-bit WAV, movie and
  stream. Choose dry channels, a room microphone, private pre-roll,
  monitoring and a second WAV volume in the [audio guide](AUDIO-DESK.md).
- Mac capture anchors pictures to sound. A late or frozen camera can
  cause holding pictures. A driver clock jump leaves the programme
  running and records the affected sample positions for review.
- Save a checked programme mix separately from a venue. Loading the
  mix creates a draft. Check the input labels, room mic, dry tracks and
  private lead-in before applying. Never assume yesterday's patch remains.
- Opted-in audio rescue keeps a bounded 12-second queue. A deliberate
  handover waits for the previous publication to release the stream.
  A second break during recovery gets an early retry. The server can
  confirm missing AAC packets only within its continuity window.
- An [independent SRT spare](SECONDARY.md) carries the same stereo AAC.
  A second receiver on the same Internet access cannot cover a failure
  of that access. Verify separate routes and V4V standby readiness.
- Test the [live controls](LIVE-CONTROLS.md) for the chosen platform.
  Mac camera switching and titles need separate visual acceptance.
  Check cues, cards, private holds and the audience signal independently.

## What to do when the picture fails

Keep the desk recording. Watch **Main WAV** and **Backup** separately
while you listen through the mixer. A working preview or an animated
meter cannot confirm that either file is safe. If a disk is behind,
leave it connected until the copy finishes or reports an error. Check
the other volume independently. Preserve the take directory, including
unfinished movie parts, isolated channels and the delivery report.

With audio rescue enabled, a changed encoder format or a stalled picture
can send the programme to sound only. Wait for a healthy camera and
request a picture restore once. The sender waits for a usable keyframe
and a second frame on the music clock. If the picture is still too late,
it keeps the music and abandons that attempt. Another camera request
cannot repair a gap which has already reached listeners.

Use the normal recording stop for the last note. On an established
connection Studio drains the remaining encoded music, including audio
held back for a late picture. If sound and picture end far apart, the
desk reports the fault after sending the sound. **Stop sending** cancels
delivery and may leave the recipient with a shorter copy. Neither action
verifies the public player. Check the retained WAV, the receiver's last
packet and a listener recording before preparing a replay.

If a cue drive stops responding, Studio allows two seconds for pending
marks after the take. Leave the device connected. Treat a cue warning
or missing stop entry as an incomplete cue sheet and check both copies
against the WAV. On a low-space rehearsal the private video encoder can
take up to half a second to release pictures already submitted. Inspect
the saved rehearsal separately from the continuing desk recording.

### Check the missing tail

A current Sapflow receiver advertises `sf1Close` on the primary RTMP
connection. Studio checks the final sealed AAC count on that connection
before showing **Sent**. The last socket write alone cannot confirm a
matching count. An older receiver may give a progress count only on a
reconnect or server shutdown. In that case **Sent** covers the sender's
own work. Always verify the receiver file and the audience separately.

A normal operator stop cannot start another publish. If the encoder
finishes while an authorised rescue is already in progress, the sender
has a single closing budget of up to 15 seconds. A receiver may confirm
which packets to resend. Unknown delivery never justifies duplicating
the last phrase. If Studio reports a failure, preserve the receiver's
files, both drives and the check reports.

Treat master frames, encoded packets, receiver receipts and decoded
samples as four separate counts. For each channel, subtract the recorded
encoder lead and trailing padding from the decoded AAC length once.
A decoder may already have removed some or all of that padding. Check
its handling against the first pilot before doing any subtraction.

The previous ten-minute test recorded 28,801,600 stereo frames. Its
receiver decoded 28,794,880 frames. The apparent 6,720-frame difference
(140 ms at 48 kHz) concealed eight absent 1,024-frame packets. The AAC
stream also carried 1,088 frames of encoder lead and 384 of end padding.
The corrected receiver kept all 28,128 packets. Use the encoder receipt
and the ordered access units to check a new take. Do not apply those
particular lead or padding numbers to a different take.

## Before trusting a gig

Rehearse with the actual mixer, gain structure, venue headphones, cameras,
storage, power and two networks. Make an independent recording. Place a
visible and audible reference at both ends. Listen to both channels on
a second device, including during a link cut. Confirm that the private
hold keeps both picture and sound private. Stop normally and decode each
master, stream copy and recovered part. Compare the final note and cue
times. Rehearse an interrupted take in a separate disposable directory.

Report an unexplained difference as an open fault. Record the app build,
platform, frame range, symptom and reproduction steps privately. Keep
the original take and both copies. Release and venue acceptance are
separate decisions.

## Choose a desk rehearsal on a Mac

Use private scratch on a local disk with at least 30 GB free per concurrent
set. Close unnecessary encoders and set `SAPFLOW` to the absolute path of a
matching server with concert audio support. These commands use generated
sources only. They need Python 3, the Xcode toolchain, OpenSSL, FFmpeg and
ffprobe. They do not open a real microphone or play through speakers.

```sh
cargo build --locked --release -p studio-video --features audit-encoder --example movie-check
movie="$PWD/target/release/examples/movie-check"
python3 -B scripts/check-picture-clock.test.py
python3 -B scripts/check-festival.test.py
export STUDIO_TEST_MUSIC=1 STUDIO_TEST_PICTURE_CLOCK=1 STUDIO_TEST_TS_CONCERT=1
export STUDIO_TEST_SEPARATE_SYNC=1
caffeinate -i python3 -B scripts/check-festival.py --desk --quick "$movie" "$SAPFLOW"
```

The short check records four 92-second sets, plus time for independent
decoding. It exercises the opening 7, 10, 8 and 10 second blackouts,
including two cuts during recovery. It cannot qualify long-term drift,
rollovers, later cuts or resource growth. Both schedules require an
explicit selection. Update existing command lines before running them.

For one half-hour test, set `STUDIO_TEST_CUT_OFFSET_MS=791` and
`STUDIO_TEST_BLACKOUT_SECONDS=10` in the environment and run
`bash scripts/check-desk-gig.sh "$movie" "$SAPFLOW" 1800`. A take that
ends exactly at the file boundary may use only one WAV per drive.
Verify rollover separately by recording past the boundary and checking
both files on each drive.
Only select `--full-day` in place of `--quick` for a planned endurance
exercise. It takes over eight hours and includes the later cuts.

The score rehearsal uses a 3 kHz cue with the same 100 ms duration and
level as the standard 1 kHz cue. The standard cue can leak into the 880 Hz
channel check when a new file starts between beats. Calibration slides a
50 ms window one sample at a time across 32 seconds of generated music and
noise. It must reproduce leakage at 1 kHz and pass at 3 kHz. The 440 and
880 Hz pilots retain their original levels and channel separation limits.
Check the encoder digests before diagnosing any pilot failure.

Each desk set has a new temporary APFS
volume for the second WAV, a private RTMPS path and an independent
passphrase-protected SRT audio path. Both volumes share a physical disk.
An early failure is reported again at the end. Do not discard failed sets.
Between sets the runner decodes the take, then removes its generated files.
Keep a short private summary of revisions, commands, results and exceptions.

| Result | What to check |
|---|---|
| WAV and isolated inputs | Every 24-bit sample must match across each half-hour roll. Compare both copies and cue records. Pre-roll stays separate. |
| Movie | The decoded left and right channels must match the correct WAV window at zero lag. Report any exposed AAC padding separately. |
| Receiver | Both copies must match the exact encoder packet sequence and receipt. Subtract only the reported leading and trailing codec frames. |
| Pictures | Read the source counter from each decoded picture. Expect only six deliberately omitted local frames. The white card replaces the counter during the cut. Receiver omissions include time spent in audio-only mode. Require the camera card, fresh pictures after each failure and a moving picture in the last second. The standalone desk script enables the music and picture checks automatically. |
| Monitor | Check both pilot tones, the playback deadlines, queue depth and rebuffer count. The silent monitor exercises the mix and output clock. Physical output still requires a headphone test. |

For failures, first determine whether the WAV was affected. Keep a separate
record for the monitor, movie, each receiver and the public player. A good
local master cannot prove an uninterrupted public stream. Preserve existing
takes and use a fresh folder for repairs. See [live checks](LIVE-CONTROLS.md)
and the [recovery guide](REPAIR.md).

## 4K+ master, adaptive streaming and cross-platform status

The 4K+ dynamic video profiles (`720p` through `4K+60` and 10-bit HLG/PQ HDR),
VideoToolbox HEVC/ProRes rolling parts, SD card qualification, adaptive
400 kb/s to 4K60 ladder, Enhanced RTMP/SRT HEVC, cross-platform Linux/Windows
hardware encoding and parity controls, chapter/timecode exports, shutdown
handlers, AccessKit checks, and touring bundles are verified by automated M1,
Apple Silicon VideoToolbox (`m4`), Debian ARM64 Linux container, and Windows
cross-compilation checks. Physical 4K60 capture cards, physical `V30`/`V60`/`V90`
SD cards, live 4G uplinks, native Linux/Windows desktop GPU and screen-reader
runs (VoiceOver/Orca), and matching-server `--quick` desk rehearsals remain
separate acceptance gates before a live venue show.

# Repair a Studio WAV from its backup

Use this after a take if one drive lost part of the performance. Both WAVs must
come from the same Studio recording. If the writer stopped unexpectedly, run
**Recover WAV…** first and use the recovered file. Keep the original folders.

1. Wait for recording to stop on both drives. On the local rehearsal desk,
   choose **Repair WAV…**.
   Choose the same numbered part, for example `Audio-002.wav`, in the main and
   backup folders. If the backup stopped first, put the shorter part in
   **Main WAV…**.
2. Choose **Compare parts**. Listen to both files in a player or editor. Times
   start at the beginning of the part. Hover over a passage for its exact
   zero-based frame numbers. A stereo frame contains both channels.
3. Tick only the passages you want from the backup. **Append missing tail** is
   a separate choice. To leave out conversation after the performance, click
   the number beside **Stop before frame** and enter the first frame to exclude. For example,
   60 seconds into a 48 kHz part is frame 2880000.
4. Check the output duration. The copy retains **all** of the main part outside
   the chosen passages, including any private sound already there. Check the
   full content, confirm your choices and select **Save verified copy…**.
   Choose a private local folder with space for another WAV.
5. Wait for **Verified copy saved**. Listen at each join and at the end. If
   using this for a replay, check the picture and cue times separately.

Each save creates a new numbered `Studio repair` folder containing
`Repaired.wav` and `Repair.json`. Studio checks both files against the comparison
as it copies the selected samples. It syncs the WAV and checks a full readback
against the expected SHA-256. The report records the digest, format, frame
counts, every difference and where each chosen repair ended. Frame ends in the
report are exclusive. An interrupted save may leave a partial folder. Keep the
originals and compare again if the app did not confirm verification.

## What the comparison checks

Studio compares corresponding samples in one complete 24-bit Studio WAV part
at a time, up to 30 minutes. Rate and channel count must match. Interior repairs
need matching audio on both sides. A missing ending needs matching audio
before the cut. Each match needs at least a quarter second and 32 changing
frames above approximately −60 dBFS. Shorter matching stretches within damage
are grouped into a single passage. Studio refuses ambiguous alignment and more
than 64 passages. A repeated signal can match in unrelated takes, so check the
source and the music yourself.

The copy preserves the sample rate, channel order and 24-bit values. There is
no resampling, automatic mixing, upload or change to the original files, cues,
movie or server replay. This cannot recover sound lost before both writers,
align an independent recorder or repair a compressed stream.

Run the synthetic checks with `cargo test --locked -p sapflow-studio --bin sapflow-studio repair::`.

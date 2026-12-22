# Sapflow Studio

A laptop rehearsal desk, recorder and local OBS companion. Use the Preview and Programme controls you already know, mark each act with **M** and keep the cues alongside the take. Record a camera with a separate 24-bit audio master on Mac, Linux and Windows. On all three, rehearse privately or send to your own streaming server. These controls work with OBS closed.

See the [private concert candidate notes](CONCERT.md) for upgrades, rehearsals and remaining venue checks.

## Choose a session

Open **Start a session**. **Gig** opens the camera and mixer checks.
**Podcast** opens the independent [audio desk](AUDIO-DESK.md) with
optional pre-roll, dry channels, audience blend and headphone monitoring.
**Broadcast** leads to the destination review after preview. **Repair WAV…**
[compares stopped recordings](REPAIR.md). The camera desk and independent
audio desk each own their input. In preview, use **Programme mix…** for
[channel routing, audience mic, monitoring and private pre-roll](AUDIO-DESK.md).
Keep the private lead-in out of the release. The same guide covers live
programme cards and isolated mono tracks.

**Save venue…** records the mode, camera name and mixer name in a new file.
**Open venue…** requires exactly one match for each name. Recheck the cables
and start preview yourself. In **Programme mix…**, choose **Save applied mix…**
to keep the routing separately (including any operator-named dry stems).
**Load mix…** opens a draft. Review the programme pair, room mic, dry tracks
and private pre-roll before applying. For multi-venue setups, **Import bundle…**
and **Export bundle…** read and write a portable `studio-tour-bundle-1` JSON
file holding venue device names, mix routing and dry stem names, and prepared
interval cards (strictly omitting keys, passphrases, stream addresses, device
IDs and local paths). Importing populates drafts only and never opens capture,
applies a mix or cuts a card on air automatically.
Keep all three file types private.
To connect a V4V show, choose **Download Sapflow Studio setup** in the
organiser view, then **Import V4V event…** in Stream setup. Check both
addresses and enter the stream key separately. For a second receiver, see
[Send a second feed](SECONDARY.md). Check both feeds before going live.

## Soundcheck before a gig

1. Choose **Video & stream…**, your camera and your mixer under **Sound**, then **Start preview → Gig check…**. This opens the checks without recording or connecting to a server. **No audio** makes a silent take. **Test pattern** uses generated tones and leaves your mixer untested.
2. Send sound down the left cable, then the right. Check **L** and **R** against the mixer. Play the loudest passage with both channels up. If Studio reports a quiet side, check the cable, pan and routing. Matching channels may be intentional mono. If sound may cancel, check polarity and listen in mono.
3. Leave room for louder passages. Held peaks turn amber at −3 dBFS. A full-scale sample shows **CLIP** on the affected side. Lower the mixer gain, then use **Reset peaks** in Gig check or **Check again** on the desk to clear the preview readings. Starting a take resets them automatically. Clips stay visible throughout the take.
4. Select **Choose main folder…**. Studio estimates combined video, WAV and dry-stem recording time from free space on the selected volume, and offers **Test card speed** (a 64 MB non-compressible probe removed immediately) reporting sustained MB/s and SD speed class (`V30` / `V60` / `V90`) against your chosen archive bitrate. For a second copy, select **Back up WAV…** (and optionally **Mirror video** for best-effort video mirroring) on a separate drive. Look for **Write passed** for each folder.
5. Choose **Rehearse privately**. Play for at least five seconds and stop. Listen to the WAV and received `Stream.mp4` on headphones (tap **H** to toggle headphone mute safely without starting unconsented output). Check stereo placement, the opening note and sync against a clap or the built-in **Calibrate A/V sync** flash and pulse test, adjusting the pre-take **A/V sync offset** (`-500` to `+500 ms`) if needed before locking a take. For the same inputs and audio format, **New take → Start preview** shows **Last rehearsal** after Studio saved the WAV, received the private stream and detected sustained signal on each selected channel without clipping or a quiet passage warning. Changing the routing or video settings clears that check. Extra channels need a fresh manual rehearsal.
6. For a real broadcast, use **Stream setup…** in Gig check or **Stream to server…** on the desk. Check the destination, live sound, drives, rehearsal and connection before choosing **Send and record**. Monitor the receiver independently.

Studio writes, syncs and removes a 4 KiB test file in a temporary subfolder on each selected volume. This happens in the background. After a minute, refresh the reading with **Recheck drives** or **Recheck first**. Confirm the results and choose the action again. Rechecking alone cannot start a rehearsal or broadcast. A short write cannot establish sustained speed or reserve space. A failed write, a backup on the main volume or 15 minutes or less of estimated WAV space on either selected drive prevents starting from Gig check. Change the backup drive or use **Remove** to proceed with one copy.

The meters show sample peaks. They cannot detect distortion earlier in the signal chain. Studio checks for sustained sound in 100 ms windows over the last two seconds. It looks for nearly identical or opposite channels over a full second. The checks give advice and leave the sound unchanged.

During a take, watch **24-bit WAV** and **Stream** separately. After a second without progress Studio warns about stalled input, a stalled WAV write or a network wait during sending. If a private rehearsal stops receiving complete segments for three seconds, **Waiting for segment** turns amber. **Sending** reports local media writes. **Received** refers to the private receiver on this laptop. Neither confirms audience playback.

## If the laptop struggles

**Stream frames skipped** means Studio left pictures out of the stream. **Local frames skipped** refers to the local movie encoder. A private Mac rehearsal shares the movie encoder when capture and stream profiles match, so the same skipped pictures can show in both counts. The picture may hold briefly. Check that the WAV clock and receiver are still advancing. If the count keeps climbing, close other heavy apps and watch the receiver.

On Linux and Windows, the stream encoder can queue up to three seconds of audio or 512 blocks, whichever comes first (about 1.15 MB at 48 kHz stereo). As the queue fills, Studio steps down stream resolution, frame rate and bitrate or drops stale stream frames rather than stalling the local 24-bit WAV. On Mac, hardware queues skip incoming pictures cleanly before blocking audio.

The AAC target stays at 320 kb/s stereo by default, with an opt-in **Use 192 kb/s AAC for severe 4G links** mode when sending over constrained cellular uplinks. The WAV keeps its own 24-bit recording path. A sustained stall, encoder error, missing input or full drive can still interrupt a take. Check the individual results after saving and listen to both copies.

## Keep a second WAV on another drive

Before the take, select **Back up WAV…** in the camera preview or **Record audio…**. Choose a folder on a separate drive, then choose the main recording folder as usual. Allow around 1.04 GB per hour on each drive for 48 kHz stereo WAV, plus video and stream files on the main drive. When **Back up WAV…** is active on the camera desk, you can also tick **Mirror video** for best-effort secondary video mirroring. **Remove** switches back to one destination. Choose again for each new take.

Studio checks for different mounted volumes and checks the chosen backup volume again at start. If it cannot open the requested backup, it refuses to start recording or sending. Two volumes can still share the same physical disk. Use separate hardware and keep an independent recorder for an irreplaceable show.

- The backup folder starts with `WAV backup -` and the main take name. It gets its own 24-bit WAV parts, timed cues and any audio check report (plus mirrored video parts only when **Mirror video** is enabled). Both WAV writers get the same input samples; **Mirror video** sheds frames rather than ever delaying the WAV or primary video.
- Watch **Main WAV** and **Backup**. **Behind** means the backup has at least a second of audio queued. **Low space** on the backup calls for attention. The main recording and picture continue. Each writer has its own 30-second limit. If one stops accepting blocks, the other continues. A failed WAV cannot resume later in the take.
- Wait for both results before disconnecting a drive. **Check files** can mean one complete WAV and one incomplete WAV. On the camera desk use **Copy backup folder path**. For audio alone, the save dialogue gives both results and **Record audio…** has **Copy backup path**. Check cue logs as well as listening to the end.
- A second drive cannot compensate for lost input, a bad mix, a whole-machine failure or a filesystem call that never returns. A stuck drive can delay finishing even after the other WAV has saved.

## If the drive falls behind

Studio gives the 24-bit WAV first call on the recording drive. These checks run automatically on the camera desk and in **Record audio…**. Keep a separate recorder running for a one-off performance.

- **WAV buffering** shows how much sound is waiting in memory after a second of backlog. Keep Studio open. The meters follow the input and the WAV clock follows completed writes. Low-signal warnings based on the WAV can arrive late. Stop waits for queued audio to reach the file.
- At five seconds of backlog, **Local video off** means Studio has stopped adding to the local movie for this take. The WAV can catch up. Watch the separate stream indicator. A working server broadcast keeps going. Studio leaves the picture and sound settings on that connection alone.
- **Low space** shows an estimate for WAV alone. Studio checks the selected drive before a video take with sound and about once a second while writing. It budgets 15 minutes of WAV at the actual rate and channel count plus 64 MiB of headroom. If space is already that low, choose another drive or use **Record audio…**. If it falls that low during a take, Studio stops the local video and ends any private rehearsal copy on that drive. A **Short copy** can play normally but ends early. The estimate can change quickly. No space is preallocated and a drive that cannot report free space gets no estimate.
- **WAV incomplete** means you should check the movie soundtrack and the receiver as well. If the WAV alone fails, Studio keeps a working movie. If the movie writer alone fails, Studio keeps writing the WAV. Press **M** as usual. The cue time follows the take even after the local video ends.
- Choose **Stop and save** and wait. Under **Check files**, look at the individual WAV and stream results. Keep the entire folder. After the recording stops, use **Recover WAV…** to copy any complete frames beyond the last checkpoint.

The WAV queue holds up to 30 seconds of audio, about 11.5 MB of float samples at 48 kHz stereo. Its second limit is 8,192 blocks and cues. If either limit is reached, Studio flags an incomplete file and drains the accepted audio in order. It never joins later audio across the gap. A full, unplugged or unresponsive drive can still lose audio or delay finishing. The queue lives in memory and cannot survive loss of power. Studio never switches folders or deletes files to make space.

## If the mix drops out

**Check audio** appears along the bottom of either desk. It names the quiet side, or both channels, and shows how long the warning has been open. Check the mixer output, cables and pan. Listen on headphones and check the receiver separately. The warning is visual only. Recording, gain, cues and the stream continue unchanged.

- **No sound yet** after five seconds means Studio has yet to hear sustained sound. Check the mixer if the set has started. A silent lead-in leaves the review list empty.
- **Sound returned** stays visible until you dismiss it or a new warning arrives. Dismissing it keeps the times for review. An active warning cannot be dismissed.
- **Review audio** after saving points to `Audio checks.txt` beside the WAV. Each row gives the WAV part, the time within that part, the time from the start of the take, the return time and the channel. **Unconfirmed** means the take ended before Studio confirmed the return. Overlapping losses count as one passage on screen. The file lists each channel separately. Check for intentional pauses and panning before deciding a take is faulty.

Studio watches the selected WAV input in 100 ms windows. Three consecutive windows around −54 dBFS RMS or louder on either channel start monitoring. Ten consecutive windows below −60 dBFS RMS on one channel trigger a warning. Three stronger windows on that channel confirm recovery. Mono has a single channel. Background noise can mask a disconnected input. Short glitches, encoding faults and downstream interruptions can escape this check.

The list is written only at the end of a take with a detected loss, after the WAV checkpoint. A crash can leave no list. Studio keeps at most 32,768 channel entries and reports a full list or a failed save separately. Automatic checks leave `Cues.jsonl` for your own markers.

## Record a gig on Linux or Windows

1. Finish any standalone WAV take, disconnect Studio from OBS and choose **Video & stream…**. Select a camera and choose a **Video format** from `720p · 30 fps` up to `4K UHD · 60 fps` or `DCI 4K · 60 fps`, requesting native `NV12`, `P010` (10-bit HLG/PQ HDR), `YUYV` or `UYVY` with `MJPEG` fallback where needed. Linux uses V4L2 with bounded non-blocking device teardown, and Windows uses Media Foundation. Some Linux devices also list a metadata entry; if preview fails, try the other entry for that camera. For a private rehearsal without using any devices, select **Test pattern**.
2. **Sound** starts at **No audio**. For a gig, select the mixer, choose **Start preview** and check its rate and channel count along the bottom. Studio keeps the system input rate and supports PipeWire-safe capture and monitoring alongside direct ALSA `hw:` endpoints on Linux, keeping device teardown off the UI thread. The first two channels or a single mono channel are the default. Use **Programme mix…** to select channels, custom dry-stem names, room mic blend, pre-roll and monitoring.
3. Choose an **Archive codec** (`H.264`, `HEVC (8-bit)` or `HEVC (10-bit)`) independent of **Stream output** and **Stream preset**, then choose **Record MKV…** and a private folder. Studio writes rolling parts (`Video-001.mkv`, at most 3.5 GiB per part) using hardware VAAPI/NVENC on Linux or Media Foundation/NVENC/QSV/AMF on Windows when available, falling back to MJPEG or OpenH264 only where needed. Watch for **RECORDING**, an advancing clock and **Recording** beside **24-bit WAV** with sound selected. Check SD card speed with **Test card speed** before recording high-bitrate 4K onto removable media.
4. During the take, press **M** for numbered cues, **1**–**3** to cut to prepared interval cards A–C, **0** to return to camera, **H** to toggle headphone mute, or open **Programme title…** for lower thirds. Choose **Stop recording… → Stop and save** and wait for **SAVED**. Both MKV and fMP4 parts embed SMPTE timecode metadata, and **Export chapters…** exports cue sheets and chaptered media copies from `Cues.jsonl`. Use **Recover video…** on an interrupted MKV or fragmented MP4 part.

With a mixer selected, sound drives the clock and Studio writes `Clock-check.jsonl` across Mac, Linux and Windows takes. Both the MKV soundtrack and separate WAV use the same uncompressed 24-bit PCM conversion. The WAV changes part every 30 minutes while video parts roll cleanly every 3.5 GiB. A bounded RAM write queue shields SD wear-levelling stalls; if backlog reaches the threshold or free space tightens against the combined video + WAV + stem budget, Studio sheds local video first while keeping the WAV running until you stop cleanly or on `SIGTERM`/`SIGINT`/Windows console shutdown.

## Rehearse a stream on Linux or Windows

1. In **Video & stream…**, start preview with **Test pattern** or your camera and mixer. Choose **48 kHz** or **44.1 kHz** on the mixer for streaming. Studio keeps the input rate. A mono input feeds both programme channels. To keep additional isolated mono files with custom names, choose dry channels in **Programme mix…**. With **No audio** the stream is silent.
2. Choose **Rehearse stream…** and a private folder. This uses a Sapflow receiver on the same computer. No stream key or internet connection is needed. Watch for the segment count to advance and check both meters. Give it at least five seconds. Stop and save.
3. Look for **Received stream**, then use **Copy folder path** and open `Stream.mp4` in your player. Listen to the opening and ending, the stereo image and a visible clap (or calibrate pre-take **A/V sync offset** with **Calibrate A/V sync**). Compare with `Video-001.mkv` and `Audio-001.wav`. **SAVED** refers to the local recording. A failed stream can leave a partial copy.
4. For a real destination, start a new preview, choose **Stream to server…** and follow the server steps below. For local recording only, use **Record MKV…**. **Recover video…** handles both fragmented `.mp4`/`.mov` and `.mkv` takes across all three platforms.

The portable stream prefers hardware H.264/HEVC encoding (VAAPI/NVENC on Linux; Media Foundation HW / NVENC / QSV / AMF on Windows) with low-resolution OpenH264 software H.264 fallback, and targets 320 kb/s stereo AAC-LC (or 192 kb/s AAC when opted in for severe 4G links). The independent 24-bit WAV and MKV soundtracks come straight from the captured samples. There is no automatic gain, compression of the dynamics or speech filtering. When the network slows, Studio steps smoothly down its resolution/fps/bitrate ladder (`4K60` down through `1080p`, `720p`, `480p` and `360p15` near 400 kb/s) cleanly before touching audio.

## Gig audio on Mac

Allow about **1.04 GB per hour extra** for the WAV plus space for each video. Follow the [soundcheck](#soundcheck-before-a-gig) with the intended mixer.

With sound selected, every Mac video take saves **Audio-001.wav** from the captured mix before AAC encoding. This is 48 kHz stereo 24-bit PCM with a new numbered part every 30 minutes. Capture requests interleaved 32-bit float from the system. Actual detail depends on the mixer, input and driver. There is no automatic gain, limiter or loudness processing in Studio.

The Mac stream keeps one AAC packet for decoder overlap so the opening note comes through at full level. RTMP can send the opening keyframe for decoding before it is due on screen. Its presentation time follows the music, including after a reconnect. A player may show a blank or hold the last picture while early audio plays.

The MP4 and stream each target 320 kb/s stereo AAC-LC. Quiet or simple material can use fewer bits. When an external stream backs up, Studio reduces its video target and picture detail first, then steps the picture back up after sustained recovery. The local movie keeps its own video encoder. A prolonged stall or very poor uplink can still interrupt the stream. The WAV and local video keep recording while the inputs, encoders and disk are healthy.

## Rehearse a stream on Mac

1. Choose **Video & stream… → Test pattern → Start preview**. Or select your camera and optional sound input. Preview stays on this Mac.
2. Choose **Rehearse stream…** and a private folder with space for two copies. Studio records the original and sends the same encoded picture with separate AAC sound, if selected, to a private Sapflow receiver on this Mac. No server setup or key is needed.
3. Allow at least five seconds. Check the segment count advances. Press **M** to mark the recording, then **Stop recording… → Stop and save**.
4. Look for **Received stream**. Studio decodes the first frame from `Stream.mp4` and checks for sound in up to the first three seconds. The opening sound check flags peaks below roughly −60 dBFS. A quiet opening may be intentional. Choose **Play stream copy** to open the file in your default player. Check the speaker volume before playing test tones.
5. Use **Show in Finder** to compare with `Video.mp4`. The cues refer to the original. Check the join between acts, the end and a visible clap. The received copy is made from Sapflow's low-latency HLS segments. The last frame or audio packet may end at a slightly different point.

The opening check only samples the received file. It cannot confirm lip-sync, long-term continuity or an audience connection. A failed rehearsal may leave an empty or partial `Stream.mp4`. Check the original separately. Running out of disk space can affect both copies.

## Send to a server on Mac, Linux or Windows

1. From preview, choose **Stream to server…**. Use the same **Server** and **Stream key** fields as OBS. For a V4V gig, use the RTMPS details issued for the intended event. Keep any query parameters on the key.
2. For **RTMPS**, enter an address such as `rtmps://stream.example.invalid/live` with your own host. Use a single application name, an optional port and no credentials in the address. The default port is 443. **Check connection** opens a TLS connection without sending the key, picture or sound. It checks reachability and the certificate. The result expires after two minutes. Only the stream itself can test publication and playback.
3. For an existing server on this computer choose **Local RTMP** instead. Enter the port for its `live` application. This option uses unencrypted IPv4 loopback. Studio does not launch the server. Changing the destination clears the key.
4. With sound selected, tick **Switch to audio only if the link struggles** if your receiver accepts AAC-only streams (off by default). Choose **Use 192 kb/s AAC for severe 4G links** only on tight cellular connections (320 kb/s remains default), and optionally tick **Prefer HEVC stream (Enhanced RTMP, H.264 fallback)** when sending to an Enhanced RTMP (`hvc1`) or HEVC SRT receiver. Studio falls back cleanly to H.264 if the server does not negotiate `hvc1` and never downgrades RTMPS to plain RTMP. You can also paste a Sapflow playback playlist in **Check audience sound**. Leave it blank to skip the check.
5. Before starting preview or streaming, choose a **Stream preset** (**Pub / 4G**, **Venue / Fibre** or **Stadium / Master**) and optional independent **Stream output** profile (`Match capture`, `4K UHD · 60 fps`, `1080p · 60 fps`, `1080p · 30 fps`, or `720p · 30 fps`). Local archive encoding remains decoupled from stream bandwidth. Enter the key and select **Choose folder…** or **Review gig check** if you already chose a folder. Studio checks the drives again. Review the destination and inputs. **Back** returns to setup and **Cancel** clears the key. **Send and record** starts both outputs. The receiving server can distribute the feed immediately, retain it or replace a live stream. A test pattern sent this way can also go live.
6. **Sending** means the server accepted publication and Studio wrote media to the connection. Check playback independently. **Cancel sending** during setup or **Stop sending only** during the stream leaves the local take running. End the take before trying a different destination. Studio never downgrades from RTMPS to plain RTMP.

### When the link struggles

Once the receiver has accepted media, Studio retries a broken connection to the same destination with the same key. It makes up to nine attempts, or seventeen with sound and audio-only fallback enabled. Both schedules allow about 40 seconds of waiting, plus connection time. The extra attempts come early, while Studio can still send the queued music. The retry count resets after ten healthy seconds. A refused key, failed certificate check or initial connection failure stops sending. **Stop sending only** cancels retries and keeps the local take going. Ending the take also cancels retries.

Studio reduces video before touching sound. If you enabled audio-only fallback and the send queue falls about 1.65 seconds behind, Studio opens an audio-only connection. It keeps the 320 kb/s stereo AAC target. The picture continues to record locally. When the link is stable, choose **Restore video**. Studio waits for a fresh keyframe before switching back. Each switch requires a new connection and can cause a short pause. Test this with the receiving service and its players before a gig.

With audio-only fallback enabled, Studio keeps up to 12 seconds of the newest unsent stereo AAC in memory, limited to 576 packets and 1 MiB. The encoder keeps its original sample clock.

On a quick first reconnect Studio asks for a fresh keyframe. You may see a still picture for up to 750 ms while the queued music plays. The next picture returns to the original timing. If the link or picture takes too long, Studio tries an audio-only connection. Choose **Restore video** once the link settles.

Listeners can still hear a pause during the outage. A player that plays the recovered music can stay several seconds behind the stage. Other players may skip ahead. Sapflow can confirm the number of AAC packets sealed into its programme at a reconnect. A planned server stop can also return a final count. Studio retains up to 576 packets or 1 MiB for this check. It requeues only a confirmed missing suffix that still fits. A new receiver after a crash, an absent receipt or a contradictory count can leave delivery unverified. Never infer a successful recording or audience playback from these counts. An extended outage, a slow return or leaving fallback disabled can lose live sound. The receiver can split a show into several files when the tracks change. Check the local WAV and movie separately and keep them for the replay.

A missing camera can also trigger the opted-in audio rescue if the video
queue stops progressing. After three quick restore requests, the desk
allows one more every two minutes until its reserve recovers. This limits
recording splits. It never prevents a retreat to audio. Watch the input,
main WAV, backup, stream and return separately. Studio logs incidents and
recoveries in the cue file, limiting repeated alerts to protect manual cues.

### Check a recovered broadcast

After an interruption with audio rescue enabled, look in the main take
for `Stream-check.json`. Keep it with the WAV, movie and `Cues.jsonl`.
It covers reconnects on the primary feed. It contains no credentials.

- `reconciled_handoffs` counts receiver replies that could be matched.
  `requeued_units` counts attempted retries. Verify delivery at the receiver.
- `expired_units` counts the packets that could no longer fit in the
  reconnect queue. The earliest and latest expiry fields use the stream
  clock in milliseconds. They can cover several separate gaps.
- `outside_tail_units` counts a confirmed shortfall too large to retry safely.
  Each unit represents 1,024 encoded frames per channel at `sample_rate`.
  Encoder priming and padding affect alignment to the WAV.
- `unverified_handoffs` means that Studio could not establish a safe
  resend point. A crashed sender or a failed disk can leave no report.
  Don't use a missing report or a normal sender exit as proof of playback.
- `stream_video` and `local_master` record the negotiated stream codec,
  minimum rung reached on the adaptive ladder, capture dimensions/rate,
  local `video_parts`, `audio_parts`, `cues_file`, `clock_check_file`,
  and exact `outage_spans` mapped to master PCM frames so a throttled 4G
  stream can be swapped cleanly against the intact local 4K + WAV master
  after the show.

If any check fails, keep both drives and the separate receiver files.
Inspect the suspected interval against the local master, including the
music before and after the cut. Repair only a working copy. Review the
whole result and all private cuts before approving any publication.

### What can the audience hear?

For a V4V public show, use the HTTPS address ending in
`/live-programme/<event>/stereo.m3u8`. Studio samples the audience stereo
rendition. A private slate should show quiet even with a healthy venue feed.
For a direct check use the ingest receiver instead.

Use the public Sapflow low-latency HLS URL ending in `index.m3u8` or `stream.m3u8`. Studio checks the playlist when sending begins. It samples the latest part on this laptop, decodes stereo AAC silently and reports sound on each side, even while the publisher reconnects. It checks for advancing parts before reporting sound. A channel below approximately −60 dBFS in the sample is marked quiet. After five seconds without fresh decoded audio the indicator warns you. An unavailable check does not interrupt sending or recording.

The check downloads short parts, which can also contain video. It can miss brief dropouts. Sound on both channels does not prove the mix is correct, identify the event or guarantee playback on another device. Listen on headphones at the venue and check a separate player before doors open.

Remote compatibility requires a server offering the simple RTMP handshake over TLS (or Enhanced RTMP `hvc1` for HEVC / encrypted SRT). External streaming uses hardware encoders where available across Mac, Linux and Windows, with OpenH264 low-resolution fallback on Linux and Windows. Rather than stalling audio at a fixed 720p, Studio adapts smoothly across its resolution, frame rate and bitrate ladder from 4K60 stadium fibre down through 1080p, 720p and 480p to 360p15 near 400 kb/s before switching to audio-only rescue if opted in. Check the receiving service's limits before relying on the stream.

## Record video on Mac

1. Open the packaged app. On the local desk, choose **Video & stream…** below the pictures. Disconnect Studio from OBS and finish any independent WAV take first.
2. Pick a camera under **Picture** and choose a **Video format** (`720p · 30 fps` through `4K UHD · 60 fps` / `DCI 4K · 60 fps`, SDR `NV12` or 10-bit `P010` Rec.2020 HLG/PQ) and an **Archive codec** (`H.264`, `HEVC (8-bit)`, `HEVC (10-bit)`, or Apple `ProRes 422` / `LT` / `Proxy`), independent of your **Stream output** and **Stream preset**. **Sound** starts at **No audio**. Select a microphone or mixer if you want sound. To rehearse without opening either device, pick **Test pattern**. It generates moving bars, separate left and right tones and a flash with a matching pulse every second. It stays silent at the speakers.
3. Choose **Start preview**. Allow access to the selected inputs if asked. Check the picture, source names and sound level, and optionally run **Calibrate A/V sync** to set the pre-take **A/V sync offset** (`-500` to `+500 ms`). **Change inputs** closes the preview. Use **Refresh inputs** after plugging in a device.
4. Choose **Record MP4…** (or **Record MOV…** for ProRes) and select a folder. Check for **RECORDING**, an advancing clock and your selected codec. Type an act name and press **Enter**, or press **M** outside text fields for a numbered cue, **1**–**3** to cut to interval cards A–C, **0** to return to camera, and **H** to toggle headphone mute.
5. Choose **Stop recording… → Stop and save** (or send a clean `SIGTERM`/`SIGINT`). Wait for **SAVED**, then **Show in Finder** or **Export chapters…** (`Chapters.json`, `Chapters-YouTube.txt`, `Markers-Reaper.csv`, `Markers-Audacity.txt`, and chapter-embedded WAV/MP4/MOV/MKV copies). Play the beginning and end, verify the embedded SMPTE timecode track and check the cue times. If an input stops, the disk falls behind or Studio reports dropped frames, check the file before using it.

Each new take folder contains numbered rolling video parts (`Video-001.mp4` or `.mov` for ProRes, split cleanly at most every 3.5 GiB to remain safe on FAT32/exFAT SD cards and cap crash loss), `Cues.jsonl`, `Clock-check.jsonl` and the numbered `Audio-001.wav` parts (plus any named dry stems and separate `Pre-roll` when selected). The preview is scaled cleanly to 640 × 360 without affecting the local archive resolution. Hardware VideoToolbox / Media Engine encoders handle H.264, 8/10-bit HEVC and ProRes on Apple Silicon with native YUV (`NV12`/`P010`/`YUYV`/`UYVY`) capture and colour metadata tags preserved end to end. With sound selected, locate cues on the programme WAV using `master_frame` and `sample_rate`. Private pre-roll is separate. Each cue also records `title`, `movie_ms`, `frames_written` and `video_pending`. If the local movie stops early, audio and cue timing continue unchanged.

### During a take

See [Live controls](LIVE-CONTROLS.md) for a rehearsal with live titles, interval cards, headphones, shortcuts and separate checks of each output.

With sound selected, a lost picture triggers a neutral holding card while audio keeps the clock across Mac, Linux and Windows. Under **Switch camera**, refresh the list for a newly attached camera (including a Mac Continuity Camera or V4L2/Media Foundation camera). Select the device and switch deliberately. Studio tries to keep the current picture live until a usable frame arrives on the second input, falling back cleanly if the driver cannot run two sessions concurrently. The microphone stays selected throughout.

Under **Take cues**, **Programme title…** adds an artist and optional second line to both outgoing and locally recorded pictures across all three platforms while keeping the local preview clean. Use **Hide title** before the next act.

For hands-free control choose **USB MIDI remote…**, select a class-compliant USB MIDI controller by name and ID, optionally allow video restore, then arm for this take. Channel 1 notes 60–68 or controllers 20–28 trigger Mark (`60`/`20`), Set (`61`/`21`), Song (`62`/`22`), Restore video (`63`/`23`), Headphone mute (`64`/`24`), Cards A–C (`65–67`/`25–27`), and Return to camera (`68`/`28`). Confirming a stop, disarming or changing controllers closes the input.

### After an interruption

Wait for recording to stop. Keep the entire take folder. If sound was recorded, check the WAV alongside the picture. Use **Record audio… → Recover WAV…** for the last interrupted WAV part. A short leading delay is padded cleanly on Mac, and `Clock-check.jsonl` logs any driver clock jump across Mac, Linux and Windows without altering saved WAV samples. Missing audio cannot be reconstructed from timing alone.

Choose **Video & stream… → Recover video…**, select the interrupted Studio `.mp4`, `.mov` or `.mkv` part and choose a new file name. Studio copies complete playable fragments or clusters without re-encoding and leaves the original and all cues in place. Very short interrupted takes may lose the trailing unfinalised fragment. Check the recovered copy and disregard cues beyond its end.

## Record audio

1. Choose **Record audio…**. Select a microphone, a mixer or **Test tone**. The test tone generates two signals internally and stays silent at the speakers.
2. Choose **Check levels**. Only this step opens a selected input. Allow microphone access if the operating system asks. Audio stays in memory until you start a recording. Check both meter bars for a stereo feed. A quiet input can record silence. A clipping warning stays up for 1.5 seconds. Adjust the source gain and check again.
3. Choose **Record WAV…** and select the parent folder. Recording starts once Studio can create a new take there. Watch for **WAV REC** and an advancing clock, or **TEST** when using the generated tone. The clock counts audio frames written, independently of the OBS recording and the cue log timer. A stalled meter means Studio has received no recent update. Check the device and disk.
4. Type an act name and press **Enter** or tap **M** with the text field unfocused. Each cue goes to the desk log and the current take. A stale OBS scene or pending switch is labelled “OBS unconfirmed” and has no OBS clock. Cutting, switching and disconnecting leave the audio input alone.
5. Choose **Stop WAV… → Stop and save**. Studio closes the input and shows the take folder. Open **Record audio… → Copy last folder path** to copy it in the same session. Studio asks you to finish an active take before closing. OBS remains under your control.

### What lands on disk

Each take gets its own time-stamped folder containing `Audio-001.wav` and `Cues.jsonl`. Studio uses the selected device’s default rate from 8 to 192 kHz, recording mono or the first two input channels. Check the mixer’s channel assignments. Stereo at 48 kHz uses about 1.04 GB per hour. Keeping an input at its native bit depth or noise floor depends on the device and driver. The file stores 24-bit PCM.

Studio starts a new numbered WAV every 30 minutes without reopening the input. The file header is updated after approximately one second of new frames, on cues and at a clean stop. The two-second input buffer is bounded. An overrun, device error or sustained loss of frames stops the take with a warning. Check a take after any interruption.

The JSON lines record a start, each accepted cue and a stop or detected interruption when the log can still be written. A missing terminal entry means there is no confirmed finish. Each cue has a cumulative `frame` and `audio_ms`, one-based `part`, frame offset `part_frame`, `title`, `scene` and optional `obs_ms`. Times reflect the recorder processing a cue and the last valid OBS sample. They are useful for locating acts. They do not certify lip-sync. Clearing the desk log leaves the take’s cues intact.

### After a crash

Wait until the writer has stopped. Keep the original folder. Select **Record audio… → Recover WAV…**, select the last Studio WAV, then choose a new file name. Studio checks its own header layout and copies whole audio frames present on disk, including those past the last saved size. It refuses existing destination files. Recovery cannot restore unwritten samples or confirm that every frame reached disk. It does not repair OBS video. Listen at the join and end before using the copy.

## First rehearsal

1. Open the app. The colour illustrations are rehearsal cards. Select a scene with the mouse or keys **1–9**. Only Preview should change.
2. Press **Space** to cut locally or click **Fade**. The previous Programme returns to Preview. **New show** creates an opening card. **Add** creates a new card. **Save copy** writes the rehearsal plan to a new JSON file.
3. Press **M** to start the clock with a cue named after Programme. Or type an act name and press Enter. **Copy timecodes** copies elapsed times and names. **Export** saves the cue log separately. **Clear** starts a fresh log after confirmation.
4. In OBS use **Scene Collection → Export**. Choose **Open / Import OBS** in Studio. Try `fixtures/riverside.json` first. Main stage should show one missing source, one unsupported effect, hidden titles and a camera. Inspect the preview sources before using the collection.
5. Open **Connect OBS** to see pictures on this computer. In OBS enable **Tools → WebSocket Server Settings** and use authentication. Enter the port and password in Studio. The test used OBS 32.0.4 on macOS. OBS settings determine which interfaces its server listens on. Studio only dials the local IPv4 loopback address.
6. Select a scene in Studio. Its still should appear in Preview while OBS stays on Programme. Only **Switch in OBS…** followed by **Switch now** asks OBS to change the programme. This affects any real audience, recording and virtual camera. Test on an idle, disposable collection. **Space** never switches OBS. Disconnecting leaves OBS running.
7. With a test recording in OBS, mark a cue. Hover over its title to see the last sampled recording clock. Stop recording in OBS, then mark another cue after the status updates. The second entry should have a null recording time. Export the log before closing.

## What the preview can and cannot do

- Import reads the ordered scene and source names, source categories, visibility and current scene choices. It resolves source identifiers before falling back to names on older items. Groups and nested scenes are labels. Device bindings, positions, filters, media, browser contents, audio routing, hotkeys, output profiles and plugin state remain in OBS. Scene collections up to 8 MiB, 256 scenes and 4,096 items fit this preview.
- Connected pictures are sampled JPEG stills, roughly one refresh per second. The preview is local to Studio. The programme still represents the current OBS scene, not a decoded stream or audience check. Monitor audio, transitions and sync in OBS. Switch support requires scene UUIDs. Confirmations recheck the collection, source scene and destination before asking OBS to switch. Concurrent operator changes can still race the request. Check the picture before trying again.
- Cue time starts at the first mark. The log stays open across show changes and disconnects until cleared. Use a fresh log per performance. JSON contains `elapsed_ms`, `title`, `scene` and `recording_ms`. OBS may pause or reset its clock between files. Recording times are sampled and unsuitable for frame-accurate edits. A growing clock alone cannot verify a saved recording.
- The separate WAV recorder can run alongside the OBS companion. The camera recorder takes over the desk while active. Studio can mix channels from one audio input. The camera programme has its own cards. The OBS rehearsal plan stays separate and Studio cannot repair OBS media. OBS continues to own its outputs.

## Build and test

See [Private Studio candidates](PACKAGING.md) for reproducible archives,
the Mac preview, the Linux desktop libraries, Windows and upgrade checks.
The Mac preview uses Python 3.11 or later.

Use Rust 1.94 or a compatible toolchain with the native development tools for your platform. The desktop uses eframe with OpenGL, Wayland and X11 support. Linux builds need pkg-config and the ALSA development package (libasound2-dev on Debian). The Linux capture adapter also needs the kernel userspace headers (linux-libc-dev on Debian). The file picker uses the desktop portal. Windows needs Media Foundation. Linux and Windows builds need a C++ toolchain to build OpenH264 from source. Install NASM before building on x86-64 to enable its assembly optimisations. Use a release build for streaming. The scene and cue model lives under `crates/studio-core`. The independent recorder under `crates/studio-audio` uses CPAL for device access and a bounded ring buffer between the input callback and file worker.

```sh
cargo run --locked
./scripts/verify.sh
# Optional checks with the target toolchains and Linux ALSA pkg-config sysroot
./scripts/verify.sh x86_64-unknown-linux-gnu x86_64-pc-windows-gnu
# On Apple Silicon, produce a private ad-hoc signed local preview
cargo fetch --locked --target aarch64-apple-darwin
./scripts/package-mac.sh
```

The generated test below works on all three platforms in a POSIX shell. It mutes the right side, both channels and then the left for two seconds each. A final half-second pause should produce no warning. The example checks the six changes while recording. The Python check needs stock FFmpeg and ffprobe. It verifies the file, cue, WAV and decoded private stream. No camera or microphone is used.

```sh
cargo build --release --locked -p studio-video --example movie-check
scratch=$(mktemp -d)
STUDIO_TEST_LOSS=1 target/release/examples/movie-check "$scratch" --rehearse --seconds=12
python3 scripts/check-loss.py "$scratch"
```

Test drive protection with generated stereo and a private rehearsal. These fixtures use the test pattern. No disk is filled. The check verifies the saved prefixes, WAV sample order, decoded pilot continuity, AAC timestamps and the cue after each incident.

```sh
scratch=$(mktemp -d)
for mode in low slow movie failed; do
  mkdir "$scratch/$mode"
  STUDIO_TEST_DRIVE="$mode" target/release/examples/movie-check "$scratch/$mode" --rehearse --seconds=10
done
python3 scripts/check-drive.py "$scratch"
```

To test dual recording, set `STUDIO_CHECK_BACKUP` to a fresh writable directory on a second mounted volume. Use an empty directory on the first volume for `scratch`. The example first tries two folders on one volume and checks that nothing starts. It then verifies the copies and cues. The independent decoder checks both pilots and the received AAC clock.

```sh
export STUDIO_CHECK_BACKUP="<second-volume-folder>"
scratch=$(mktemp -d)
for mode in clean main-failed failed slow low; do
  mkdir "$scratch/$mode"
  unset STUDIO_TEST_DRIVE STUDIO_TEST_BACKUP
  case "$mode" in
    main-failed) export STUDIO_TEST_DRIVE=failed ;;
    failed|slow|low) export STUDIO_TEST_BACKUP="$mode" ;;
  esac
  cargo run --release --locked -p studio-video --example movie-check -- "$scratch/$mode" --rehearse --seconds=10
done
unset STUDIO_TEST_DRIVE STUDIO_TEST_BACKUP
python3 scripts/check-backup.py "$scratch" "$STUDIO_CHECK_BACKUP"
mkdir "$scratch/audio"
cargo run --release --locked -p studio-video --example movie-check -- "$scratch/audio" --rehearse --seconds=10 --audio-check
unset STUDIO_CHECK_BACKUP
```

On Mac, `crates/studio-video` uses AVFoundation for capture, AAC and MP4 writing, VideoToolbox for hardware H.264 and Accelerate for the preview. The video check uses FFmpeg and ffprobe only as independent test decoders. It checks a generated audiovisual take, video without sound, and a separate forced exit followed by recovery. The app has no FFmpeg runtime dependency.

```sh
cargo test --locked --bin sapflow-studio camera::tests -- --include-ignored --test-threads=1
cargo build --release --locked -p studio-video --example movie-check
target/release/examples/movie-check --devices
python3 scripts/check-video.py target/release/examples/movie-check
```

On Linux and Windows, the same `movie-check` example generates a stereo take and a silent take. The decoder check needs Python 3, ffprobe and FFmpeg. Use fresh scratch directories for each run. The optional pressure fixture blocks movie progress while feeding 24 pictures with stereo sound. It verifies which pictures were dropped and checks all the samples in both files.

```sh
# Linux, or Git Bash with Python on Windows
cargo build --release --locked -p studio-video --example movie-check
scratch=$(mktemp -d)
mkdir "$scratch/takes" "$scratch/pressure"
target/release/examples/movie-check "$scratch/takes"
STUDIO_MKV_PRESSURE_CHECK="$scratch/pressure" cargo test --locked -p studio-video stalled_writer
python3 scripts/check-mkv.py "$scratch/takes" "$scratch/pressure"
mkdir "$scratch/rehearsal"
target/release/examples/movie-check "$scratch/rehearsal" --rehearse
python3 scripts/check-portable.py "$scratch/rehearsal"
STUDIO_GAP_CHECK="$scratch/gap.mp4" STUDIO_RATE_CHECK="$scratch/mono.mp4" cargo test --locked --release -p studio-video --lib
python3 scripts/check-portable.py --gap "$scratch/gap.mp4"
python3 scripts/check-portable.py --mono "$scratch/mono.mp4"
# Python 3.11+ and the Cargo source archives from the build
python3 scripts/codec-sources.py "$scratch/codecs"
# Linux only, real mapping and polling with simulated camera driver responses
cc -O2 -Wall -Wextra -Werror scripts/check-v4l2.c -o "$scratch/check-v4l2"
"$scratch/check-v4l2"
```

The native adapters use the [Linux V4L2 streaming interface](https://docs.kernel.org/userspace-api/media/v4l/mmap.html) and the [Windows Media Foundation source reader](https://learn.microsoft.com/en-us/windows/win32/medfound/processing-media-data-with-the-source-reader). The local writer follows the [Matroska codec mappings](https://www.matroska.org/technical/codec_specs.html) for Motion JPEG and little-endian integer PCM.

All three camera adapters use the portable `crates/studio-stream` library. It pins Sapflow's native RTMP and HLS crates. Sapflow includes [fmp4-kit](https://github.com/forgesworn/fmp4-kit) at `d830efd` for writing live fragments and server recordings, [mpegts-kit](https://github.com/forgesworn/mpegts-kit) at `474deb3` for reading MPEG-TS and [bitstream-kit](https://github.com/forgesworn/bitstream-kit) at `9125ddb` for reading codec headers. Studio's private receiver uses the same writer for `Stream.mp4`. The optional audience sound check reads fMP4 with fmp4-kit and decodes AAC with Symphonia on all three platforms. Linux and Windows link the Rust port of FDK AAC and OpenH264. Keep these preview builds private. Include codec sources and notices with the private preview and review distribution terms before any release. The optional server check uses a disposable loopback-only Sapflow process, random test credentials, generated media and external decoders. It tests HLS during transmission, the server recording, private rehearsal, video-only, refusal, stop and disconnection. Use the same Sapflow revision as Cargo.lock. The RTMPS check also needs OpenSSL with `req -addext`. It creates an ephemeral trust root for the test publisher process only, puts a TLS front end in front of Sapflow and pauses reads for 1.25 seconds. It measures the actual received video and stereo AAC rates under load, checks both channels, verifies AAC timing and rejects an untrusted issuer and a wrong name.

```sh
cargo install --git https://github.com/forgesworn/sapflow.git \
  --rev 5600168435ba9fbf39b4a348bfe6b38af264dd4d --locked \
  --target-dir "$PWD/target" --root "$PWD/target/receiver" -j 3 sapflow
python3 scripts/check-stream.py target/release/examples/movie-check target/receiver/bin/sapflow
# Set STUDIO_CHECK_BACKUP to a second volume to check both WAVs during this test.
# Low space at the publisher while a separate local receiver records the entire performance
python3 scripts/check-stream.py target/release/examples/movie-check target/receiver/bin/sapflow drive
python3 scripts/check-rtmps.py target/release/examples/movie-check target/receiver/bin/sapflow
# Check decoded left, right and both-channel loss on the audience playlist
python3 scripts/check-stream.py target/release/examples/movie-check target/receiver/bin/sapflow viewer
# On Mac, exercise reconnect, audio-only fallback and restore with generated media
python3 scripts/check-gig.py target/release/examples/movie-check target/receiver/bin/sapflow 42
# Also interrupt the first four reconnection attempts during TLS setup
python3 scripts/check-gig.py target/release/examples/movie-check target/receiver/bin/sapflow 60 --outage
# Measure decoded stereo and presented frames in a disposable Chrome profile
python3 scripts/check-audience.py target/release/examples/movie-check target/receiver/bin/sapflow "$CHROME" "$PLAYER_JS"
python3 scripts/check-audience.py target/release/examples/movie-check target/receiver/bin/sapflow "$CHROME" "$PLAYER_JS" --outage
# Seven seconds offline, once with a restarted playlist and once with the feed retained
python3 scripts/check-audience.py target/release/examples/movie-check target/receiver/bin/sapflow "$CHROME" "$PLAYER_JS" --blackout
python3 scripts/check-audience.py target/release/examples/movie-check target/receiver/bin/sapflow "$CHROME" "$PLAYER_JS" --retained
# Restart the playlist with a slow return connection
python3 scripts/check-audience.py target/release/examples/movie-check target/receiver/bin/sapflow "$CHROME" "$PLAYER_JS" --slow
```

For the 60 or 72-second audience test, set `CHROME` to the Chrome executable and `PLAYER_JS` to a trusted self-contained local JavaScript bundle. Expose `window.mountPlayer(element, url)` and mount an autoplaying video inside the supplied element. The test connects that video to a silent Web Audio graph. A standalone hls.js bundle exposing `window.Hls` can serve as a control. A player that cannot switch track layouts should fail this check.

This Mac test uses the same generated gig and native Sapflow receiver as `check-gig.py`. It cuts the connection at 15 seconds. Set `STUDIO_TEST_CUT_OFFSET_MS` to a value from 0 to 999 to move the cut within that second. Use 0, 350 and 700 in separate short runs to check recovery between regular keyframes. The short test blocks the uplink for 2.45 seconds at 27 seconds. The extended tests move that stall to 39 seconds to allow two complete cycles of fallback and video restoration. `--late` lets the first reconnect succeed after a 1.05-second delay, requiring audio-only fallback. `--outage` rejects four reconnects. The `--blackout`, `--retained` and `--slow` cases reject every connection for seven seconds. The slow case also limits upstream RTMP payload to 512 kb/s for the first eight seconds of the resumed connection. The receiver allows four seconds to reconnect except with `--retained`, which allows twelve. Use at least 55 seconds with any of these options in `check-gig.py`.

The meter checks the left and right pilot tones every 50 ms and reports intervals over 200 ms between successful stereo readings. A third pitch identifies each second of the generated source. The test requires 15 to 22 stereo readings per source second in order from 10 to 52 in the short run and 10 to 58 in the extended runs. It checks for advancing pictures after a quick reconnect, stereo without a gap over 200 ms around that cut and the expected changes between video and audio only. For runs under ten minutes the receiver AAC count must be within a quarter of a second of the WAV, including codec padding. These measurements include browser scheduling and can miss short skips and repeats. They do not measure a loudspeaker, real venue acoustics or another browser.

Use a separate test account or an idle Mac for the optional real-OBS check. It needs Python 3, Swift, OBS in Applications, and FFmpeg on PATH to decode the temporary video. It refuses an existing OBS process. It creates a temporary home, random WebSocket password and port, and synthetic colour sources. OBS makes a local recording. The test selects the second scene, verifies the changed picture, checks the cue clock and refuses a stale repeat. It compares the normal OBS scene and profile file hashes before and after. It terminates only the process it launched and removes its fixtures.

```sh
cargo build --locked --bin studio-check
# macOS or Linux, disposable generated tone and forced exit
python3 scripts/check-audio.py target/debug/studio-check
# macOS, also run OBS and verify the local take across a disconnect
python3 scripts/check-obs-mac.py target/debug/studio-check
# Inside a disposable Linux container with ALSA installed
scripts/check-alsa.sh
```

## Compare generated recordings with OBS on Apple silicon

Use an idle Mac with OBS closed. The comparison needs Python 3.11 or later, Clang, Swift, stock FFmpeg and ffprobe, and OBS in Applications. It creates a private temporary home with only a local media source and WebSocket disabled. It records Studio first, then OBS, and removes both takes. Neither uses a physical input. The normal OBS scene and profile hashes must match afterwards.

```sh
cargo build --locked --release -p studio-video --example movie-check
python3 scripts/compare-obs-mac.py target/release/examples/movie-check --seconds 120
python3 scripts/check-pilots.py
# Optional accelerated test of the real 30-minute WAV boundary, about 520 MB of scratch
cargo test --locked --release -p studio-audio --test rollover -- --ignored
```

The generator supplies 720p30 pictures, flashes, different stereo tones and a sync pulse. The script verifies a lossless copy of the source cycle for OBS. Both recordings use hardware H.264 and target 320 kb/s stereo AAC at 48 kHz. Check the reported sound interruptions, timing and short picture stalls. Exit 2 after both reports means at least one audio check detected a problem. The Studio WAV must also match every generated sample after 24-bit conversion. CPU and memory figures cover only the sampled main process. Studio runs its engine with a synthetic source and OBS runs its GUI with a file decoder. This comparison cannot establish relative load on the same camera and mixer.

For sustained private testing, create a fresh folder and run the movie example with the folder path, `--rehearse` and `--seconds=120`. Set `STUDIO_STRESS_PATTERN=1` for extra movement and broadband sound on Mac. The tool accepts 6 to 5400 seconds for local takes and private rehearsals. Check free space before a long run. This command leaves the files in the chosen folder.

For a 90-minute Mac check, use the `check-gig.py` command above with `5400` seconds. Allow at least 19 GB of free temporary space and extra time for decoding. It requires a C compiler, OpenSSL, ffprobe and FFmpeg for independent verification. The fixture uses local TLS, generated sound and pictures, a native Sapflow receiver, short bursts of CPU work and controlled network interruptions. It compares every local WAV sample with the generated source, checks live HLS and counts and decodes the receiver's AAC packets. For each recording it measures the left and right pilot tones in 50 ms windows, skipping the first and last two windows for codec overlap and padding. The difference in duration includes codec padding. It cannot measure an individual listener's playback gap. Generated media is deleted on exit. Save the console output if needed.

For the combined Mac desk test, including a mounted second volume and
clocked picture decoding, follow the [concert rehearsal](CONCERT.md).

## Operator control and privacy

This private build has no default streaming service, account, telemetry or update service. The OBS connector, private rehearsal and **Local RTMP** use IPv4 loopback. Private rehearsal creates a short-lived local listener, verifies its own connection before exchanging bytes and offers no viewer endpoint.

**Check connection** and confirmed sending, including retries, contact the specified RTMPS server. The system resolver may receive the hostname. The destination sees the connection address and TLS handshake. Studio checks the certificate chain and server name on each connection using rustls and roots loaded by rustls-native-certs. A process-level `SSL_CERT_FILE` or `SSL_CERT_DIR` can replace the system roots. The check sends no application data. Confirmed sending gives the operator-selected server the key and encoded media. That server decides access, forwarding, retention and use of logs. Studio leaves the destination and key out of settings, cues and errors. The system clipboard can retain copied details.

If you enter a viewer playlist, Studio also contacts that server directly while sending and reconnecting. It can see your IP address and the requested paths. The system resolver may see its hostname. Use HTTPS and a public link without credentials, tokens, query parameters or redirects. Plain HTTP is accepted only on `127.0.0.1`. The viewer check uses its own trusted web roots. It follows only Sapflow playlist and media names on that path and sends no publishing key or login cookies. Stop sending to end these checks. An in-flight request may take a few seconds to finish.

OBS runs independently and may have its own network sources and destinations. The OBS connector does not request stream keys. Entered passwords are used for the OBS handshake and are not written to a settings file. Stills are held in memory. Soundcheck samples are discarded. A take writes locally to the folder you choose and includes scene and cue names. Choose a private folder outside sync services to keep it on the laptop. Names may contain sensitive information, including user-entered links. Check them before sharing any copy, export or clipboard content.

## Next acceptance checks

On the Mac, test the packaged app with a microphone and a physical stereo mixer, including permission denial and unplugging mid-take. Verify device sharing with OBS before relying on it. Run the same rehearsal on physical Windows and Linux laptops, including a low-power integrated GPU and a Linux Wayland session. Check connect, cancel, a wrong password, disconnect during a switch, keyboard focus, clipboards and file pickers. Check long labels and high display scaling. At a venue, check an actual camera and mixer against a visible clap at both ends of a recording. Compare like-for-like load, drop counts, sync and setup time with OBS before making performance claims.

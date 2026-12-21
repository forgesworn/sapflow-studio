# Desktop rehearsal record

16 December 2026 · local preview 0.1.0

## What was run

The standalone project was built on an Apple M1 using Rust 1.94.1. The Mac UI was inspected at 1170 × 736 and 1024 × 640. The app opens in local rehearsal. Select **Main stage**, cut, press **M**, select **Backstage**, fade, type an act name and press Enter. Copy timecodes and export the log. Verify that the first mark is at zero and neither local mark has a recording time.

The final verification command was `scripts/verify.sh x86_64-unknown-linux-gnu x86_64-pc-windows-gnu`. Ten tests, formatting, Clippy with warnings denied and both compiler checks passed. No Linux or Windows runtime or installer has been tested.

## Real OBS

The test used the installed OBS 32.0.4 on an Apple M4 Max with the temporary home and generated scene collection from `scripts/check-obs-mac.py`. The integration executable uses the same Rust session and cue model as the desk. It exercises the connector directly. The operator's clicks in a connected GUI remain a separate acceptance check.

- A first attempt needed the disposable profile to identify that the OBS welcome dialogue had already been shown. No camera, microphone or screen permission was granted.
- The first comparison found reversed scene order. The connector now orders the test scenes to match the collection.
- The idle test verified authentication, scene and source comparison, two different pictures, a switch with picture readback and refusal of a stale repeat.
- The recording exercise initially allowed only 800 ms after the cut. Only three amber frames were decoded. Holding the second scene for 2.5 seconds gave the encoder more time. The minimum of five decoded frames for each colour stayed unchanged.
- Two recording runs passed with 81 blue and 53 amber frames, then 86 blue and 56 amber frames. The exported recording clock advanced by 2,534 ms and 2,533 ms respectively. Both runs checked the normal scene and profile contents were unchanged and removed the test recording.

These are synthetic colour sources in one local recording. Clock movement and colour counts do not demonstrate audio sync, complete frame coverage, network continuity or usable performance under sustained load. Nothing went to a live service.

## Mac preview

The ad-hoc signed Apple silicon app passed local and M4 signature checks. The executable SHA-256 was `f98ae8e8570263ab6242ef9e647e96647c333091856c8f11cd526d50d7a56ae3` in both places. It was opened through Launch Services in the M4 user's Applications folder. The app produced its demo window image and exited. No OBS or Studio process remained. The local-only screenshot is retained as `evidence/desk-1024.local.png` in the development checkout. The preview is for local use. Distribution, notarisation and publication remain outside this exercise.

## Independent recorder · local preview 0.2.0

16 December 2026. Studio now records a separate input, so the audio can continue while OBS switches scenes or the WebSocket disconnects. The product writes uncompressed WAV directly. There is no remote stream, Sapflow HLS service or FFmpeg encoder involved in the audio path.

### Evidence

- The Mac workspace passed 19 tests, formatting, Clippy with warnings denied and x86-64 Linux and Windows compiler checks. The Linux check used the Debian ALSA development package. An egui desk test handled an M key event during a generated take and checked its saved cue.
- A separate arm64 Debian container passed all seven recorder tests. The optional ALSA fixture then opened a synthetic stereo input through the device backend. The expected 0.5 and 0.25 peaks arrived at 48 kHz. It recorded and read back 14,880 frames. No host audio devices were attached. This exercises the recorder on Linux, without a desktop session or a physical sound card.
- The final disposable Mac rehearsal used OBS 32.0.4 on the M4. The Rust fixture ran Studio's independent 48 kHz stereo tone alongside OBS, switched from blue to amber, disconnected the OBS client and added a third cue a second later. It verified 174,533 audio frames, both tone frequencies and amplitudes, the three cue positions and the exact final frame count in the JSON lines. OBS's recording clock advanced by 2,667 ms. The external FFmpeg decoder counted 66 blue and 84 amber frames in OBS's own temporary video. Scene and profile hashes were unchanged. The temporary files and processes were removed.
- The forced-exit test killed only a synthetic Studio recorder process on the M4. Its interrupted WAV contained 75,111 whole stereo frames. Recovery preserved those frames byte for byte in a new file, including 21,231 frames beyond the last checkpoint, leaving the original unchanged. A separate unit test supplied a partial final stereo frame. The split test used a shortened part length to check boundaries and cue offsets. These tests do not simulate a disk losing power or a full concert.
- The ad-hoc signed Apple silicon executable in the user Applications folder has SHA-256 `184b4fe2828953267582d8f4e468558b652655a3b46a88bda162138c373e79f2`. The installed copy and local package matched. Launch Services opened the installed build and the generated level check showed two meter bars at 1024 × 640. The retained screenshot is `evidence/soundcheck-1024.local.png`. The app exited after the check.

### Operator checks still needed

1. Open **Record audio…** in the installed app. Select a known microphone or mixer, choose **Check levels**, and verify the named source and left/right routing. Refuse permission once and confirm the operator can tell that there is no signal. Recheck after granting access. Cancel and verify that capture stops.
2. Record to a test folder. Confirm the WAV clock advances and quiet, clipping and stalled indications are legible. Mark two acts. Disconnect from a disposable OBS session, add another mark and stop. Check the WAV and cue file independently. Unplug the mixer during a separate take and check the interruption warning.
3. Check the same workflow on physical Linux and Windows laptops. Include a long recording across a split, low disk space and the real file pickers. The Mac rehearsal used generated audio only. Sharing an interface with OBS, physical microphone access, venue sync, video capture and performance under sustained load remain unverified.

## Single-camera recording · local preview 0.3.0

16 December 2026. The Mac desk can record a camera and optional sound locally with OBS closed. AVFoundation handles capture and MP4 writing. Studio checks VideoToolbox's active hardware encoder flag before accepting a movie. FFmpeg and ffprobe were external test decoders. These runs did not use a live service, an OBS profile or any physical input.

### Rehearsal results

- The workspace passed 24 ordinary tests, formatting, Clippy with warnings denied and the x86-64 Linux and Windows compiler checks. A further hardware-only Mac test passed separately. The egui tests clicked the idle desk's video button, checked that setup left capture off, marked a generated take with **M**, checked the saved files and protected both the active take and a recovery worker from window close.
- Device enumeration initially showed no inputs because a numeric flag was being decoded as a boolean. With the bridge corrected, Studio matched System Profiler on both machines. The M1 reported five sound inputs and no cameras. The M4 Max reported one camera and three sound inputs. Enumeration does not establish device access or format compatibility.
- Both Macs recorded 166 frames of 1280 × 720 H.264 at 30 fps with stereo AAC at 48 kHz. Both also recorded 166 frames with sound disabled. The generated 1,200 ms cue matched the frame count. No frames were reported dropped. At five interior flashes, the measured audio lead was 0.3 ms on the M1 and 0.7 ms on the M4. The measurement uses 1 ms audio buckets and a 30 fps generated source sharing a synthetic clock. This checks alignment within one video frame. Physical lip-sync and long-term drift remain unmeasured.
- After 200 frames the test killed only its own fixture. On the M1 the incomplete file had 4.0 seconds of video and about 6.1 seconds of AAC by stream duration. That initial mismatch prompted the addition of **Recover MP4…**. The new copy held 120 frames and 192,448 decoded audio samples per channel. On the M4 the same recovery returned 180 frames and 286,656 samples per channel. The recovered tracks ended within 50 ms of each other on each machine. All interior flashes and tones stayed within one frame. Both originals remained byte-for-byte unchanged and duplicate output names were refused. This covers a process interruption with complete fragments on disk. It does not guarantee recovery after power loss.
- The locally signed Apple silicon executable and the installed M4 copy matched SHA-256 `93e4cff41ae2bf59faf3e87d6ca2e80379879942d170f34053fe83e4d78dc7b4`. Launch Services opened and closed the installed preview. The camera screenshot now waits for generated frames before capture. The 1024 × 640 image is kept privately as `evidence/camera-1024.local.png`.

### Physical rehearsal still needed

Open **Record video…** on the local desk and confirm that the right camera is listed. Preview it first with **No audio**, then try the chosen mixer or microphone. Check permission denial and retry, input loss, storage pressure and whether the app reports a stalled or interrupted take clearly. Make a long recording with a visible clap at each end and a named act cue in between. Check playback, channel routing, sync, heat, dropped frames and battery use. The Linux and Windows builds still use the WAV recorder and OBS companion. Their native camera adapters remain outstanding.

## Private stream rehearsal · local preview 0.4.0

16 December 2026. **Video & stream…** opens the camera desk. The private rehearsal uses Sapflow RTMP over a matched loopback socket pair and Sapflow HLS fragments to make the received copy. A separate mode sends to an operator-selected RTMP server on the same Mac. Original video and cues are local in both modes. The stream uses the same hardware H.264 samples and an independent stereo AAC encoder. The app has no automatic retry or remote ingest destination.

### What was verified

- The Mac workspace passed 32 tests, two additional hardware-only tests, formatting, Clippy with warnings denied and compiler checks for x86-64 Windows and Linux. The egui tests covered cancelling the local server form, the recording close guard, saving cues and showing the decoded stream frame. An isolated arm64 Linux container passed the seven portable streaming tests five times. A test receiver initially closed immediately after the track declaration. The test now reads the AAC header and close command before it exits. The Linux runs did not include a camera, a desktop or real media.
- Both Macs passed 128 repeated private socket starts each. Initial testing found that accepted sockets could retain non-blocking mode and that an immediate accept could race the local connection. The receiver now sets its mode explicitly and waits within a deadline for the intended peer.
- The generated movie fixture used a moving 720p30 pattern and 48 kHz stereo pulses on the M1 and M4 Max. Each private check returned 13 segments and 361 video frames in both files. The received sound led by about 1 ms at eleven interior flashes. The native readback decoded the opening picture and measured an audio peak of 12,530 out of 32,768 on each Mac. The separate video-only check decoded 166 frames in each file with no audio track. Readback handles variable-sized decoded audio buffers in bounded chunks.
- Against the standalone Sapflow server, the fixture fetched the master, media playlist, initialisation and five complete HLS segments during transmission. The viewer sample decoded to 150 frames. Both the finished server recording and original had 361 frames. The generated pulses and flashes coincided to the 1 ms measurement resolution in the HLS sample and server recording on both machines.
- Refusing the test key and shutting down the receiver mid-stream both produced a stream error. In both cases the original retained 166 frames and the cue at 1,200 ms. **Stop sending only** produced a 99-frame server recording while the local MP4 continued to 166 frames. Standalone recording, silent recording and forced-exit recovery passed again. The M1 recovered 120 frames and the M4 recovered 180.
- The sender and server used native Sapflow 0.2.0-rc.1 at `78d0aed48222683b307f68cde2b0b0da9e5f77bf`. The disposable Apple silicon server had SHA-256 `b9b0c5fbdaf7e1e657bc1f62876538da8930d6039df791ffe3e095bf3ead6f41`. The movie fixture had SHA-256 `5b2864bad5f61c40ee39266a0191eff052d81d2d425ca3b302c114448771765d`. FFmpeg 8.0.1 on the M1 and 8.1.2 on the M4 were independent test decoders only.
- The locally signed executable and installed M4 preview matched SHA-256 `719e93620695ae22f1eccec6b393d860fe30931b504d8f22812b54c145f71faa`. Launch Services opened the installed app in synthetic preview mode and it exited. The retained screenshot is `evidence/stream-1024.local.png`. The media runs used the shared engine through the fixture. The packaged GUI file picker and playback launch still need operator review.

### Acceptance boundaries

Use **Video & stream… → Test pattern → Start preview → Rehearse stream…** with a private folder. Mark an act and stop after ten seconds. Confirm the displayed still comes from the stream copy, check the opening sound message and play both files. Check a genuinely quiet input and a stereo mixer next. Check a clap at the beginning and end of a long take. Exercise receiver failure and low storage separately.

The tests used synthetic media with a shared clock. Physical cameras, mixer routing, venue lip-sync, sustained load and internet delivery remain unverified. No public service or normal OBS configuration was used. Windows and Linux still need native video adapters before operators can use these stream controls.

## 0.5.0 · Gig sound and RTMPS

16 December 2026. Build 5 prioritises audio at gigs. The Mac camera desk writes the captured stereo mix to recoverable 24-bit WAV parts alongside video. It targets 320 kb/s AAC-LC at 48 kHz on the movie and stream. A separate hardware encoder adapts the outgoing picture. External sending requires a chosen destination and confirmation. The recording folder is selected before the confirmation. The user can check a TLS handshake independently of a key or a take.

### Evidence from the private build

- The Mac workspace passed 39 ordinary tests plus two hardware tests. The gate included formatting, Clippy with warnings denied and x86-64 Linux and Windows compiler checks. An isolated arm64 Linux container passed 17 audio and streaming tests and a separate virtual ALSA stereo check that read back 14,400 frames at 48 kHz. No Windows runtime or physical Linux laptop was involved.
- Both Macs used the same synthetic publisher fixture with SHA-256 `97dec73178b26575f1786374c9a754bfbfe52fb3f4d457e2f192aa0ac7479166`. Native Sapflow 0.2.0-rc.1 at `78d0aed48222683b307f68cde2b0b0da9e5f77bf` handled RTMP, H.264/AAC packaging, HLS and server recording. The standalone server had SHA-256 `b9b0c5fbdaf7e1e657bc1f62876538da8930d6039df791ffe3e095bf3ead6f41`. Stock FFmpeg 8.0.1 on M1 and 8.1.2 on M4 Max decoded test results independently. The app used neither FFmpeg build.
- A disposable TLS front end on loopback accepted a check with zero application bytes and a separate verified publish. A private CA was supplied to the fixture process only. Both an untrusted issuer and a mismatched name failed without sending RTMP. Both failures left valid local video, cues and WAV. There was no public destination or change to the system trust store.
- The pressure test paused reads for 1.25 seconds two seconds into noisy 720p30 video with a broadband stereo signal, separate 440 and 880 Hz pilots and a 1 kHz sync pulse. Both Macs recorded 451 frames locally and at the receiver. The live HLS sample decoded to 150 frames on each. Both WAVs contained all 721,600 stereo frames. The received audio had 704 AAC packets at continuous timestamps, distinct left and right pilot tones and all 14 interior pulses aligned to the flash within 1 ms. Packetisation, encoder priming and final padding mean the decoded AAC and WAV lengths can differ.

| Mac | Local video | Received video | Local AAC | Received AAC |
| --- | ---: | ---: | ---: | ---: |
| M1 | 7.83 Mb/s | 2.37 Mb/s | 322 kb/s | 323 kb/s |
| M4 Max | 7.84 Mb/s | 2.37 Mb/s | 321 kb/s | 321 kb/s |

These are measured whole-file averages on a deliberately noisy source. The hardware overshot the 4 Mb/s local target. Initially a bitrate property change alone left the actual stream almost as large as the original. Studio now also reduces spatial detail when the send queue builds up. Both runs stepped down to a video target of 0.8 Mb/s, then recovered to 1.25 Mb/s by the end. Earlier testing exposed a one-second protocol deadline on large pictures. Its output age limit now matches the three-second write budget. A longer stall can still stop the stream. Simpler signals used substantially less than the target audio bitrate.

- Private rehearsal, silent rehearsal, ordinary RTMP, refusal, stop sending only, receiver disconnect, standalone recording and forced exit passed on both Macs. Rejection and disconnection preserved the local MP4, cue and stereo WAV. After a forced exit the recovered movie contained 120 frames on M1 and 180 frames on M4. Each interrupted WAV retained 321,600 stereo frames on disk. Unit tests also cover rotation, recovery, a timing gap that retains subsequent PCM, cancellation before sending and a failed input producing no server connection.
- The ad-hoc signed Apple silicon app passed signature verification before and after replacement of the idle 0.4 preview. The installed M4 executable matched SHA-256 `44d09aebcad0b76028c1b81f83b7c09e555e3e6f714ac3becf68ca5ab8f82267`. Launch Services started and exited the installed synthetic preview. Screenshots of the camera desk on M4 and stream setup on M1 are private in `evidence/gig-1024.local.png` and `evidence/rtmps-1024.local.png`.

### Operator acceptance still needed

1. On the M4, open **Video & stream…**. Verify **No audio** by default with a real camera. Choose a physical mixer and check left, right, quiet input, gain, clipping and permission denial. Confirm that input changes do not silently select another device.
2. Use **Rehearse stream…** for a full set. Check disk space, fan load, dropped frames, the WAV join across 30 minutes, channel separation and visible claps at both ends. Compare the MP4, received copy and WAV. An input-clock warning calls for checking sync even if the WAV played continuously.
3. On a private, authorised staging receiver, use **Stream to server… → RTMPS → Check connection**. Verify the destination before confirming **Send and record**. Monitor playback independently. Test varying uplink capacity, **Stop sending only**, unplugging the mixer and recovery. Verify the local take separately.
4. Physical inputs, the venue link, real-world compatibility with a chosen RTMPS service and sustained gig performance are unverified. Linux and Windows still need native camera and streaming adapters. The cross-platform desk, standalone audio recorder and OBS controls remain separate.

## 0.6.0 · Linux and Windows local camera recorder

16 December 2026. The new **Record video…** desk runs without OBS. It keeps the camera's 720p Motion JPEG frames and writes uncompressed 24-bit PCM to Matroska and a separate WAV. It uses the input sample count for the take clock when sound is selected. It opens no streaming connection. Mac streaming and MP4 recording remain separate.

### Evidence

- Rust 1.94.1 passed formatting, 40 ordinary Mac tests, both additional hardware tests and Clippy with warnings denied. Compiler checks and Clippy also passed for x86-64 Linux and Windows. The Mac synthetic video check recorded 166 frames with sound, 166 without, a 265,600-frame WAV and a recovered 120-frame movie after forced exit. The M4 listed a built-in microphone and two virtual inputs. No physical mixer was confirmed or opened.
- An isolated arm64 Linux container passed 38 ordinary tests. A separate ALSA stereo fixture read back 14,400 frames. The desktop test recorded the test pattern, marked a cue with **M**, blocked a window close during recording and saved the take. The Linux driver fixture used a temporary mapped file and simulated ioctl responses to check size negotiation, metadata-only rejection, missed sequence numbers, corrupt buffers, bounds and shutdown.
- The first decode exposed an undersized reservation for the Matroska seek table. The writer now reserves the space from the encoded field lengths. Stock FFmpeg 8.0.1 and ffprobe independently decoded fresh output. They are test tools only. No Sapflow server, live encoder or remote receiver was needed for the MKV checks.
- A silent take had no declared average frame rate and a decoder guessed 1,000,000 fps from the microsecond time base. On clean close the writer now saves the observed mean picture interval while retaining each original timestamp. The check requires a plausible average for the synthetic source and increasing timestamps. It uses a microsecond output time base when decoding the pictures so that short frame intervals remain distinct.
- On Linux arm64 the final 3.424-second take contained 102 pictures with one dropped and 164,352 stereo frames. All 329 PCM packets were contiguous and the decoded samples matched the WAV byte for byte. The 440 and 880 Hz pilots remained separate. All four flash timestamps were within 27 ms of the test pulses. The silent take had 38 pictures and no audio or WAV.
- The blocked movie worker test submitted 24 pictures with 1,600 stereo frames each. It dropped 18 pictures, retained all 38,400 stereo frames and preserved their order and values in both files. A separate simulated camera disconnect verified a further 350 ms or more of WAV recording and a cue after picture loss. These checks exercise queue pressure and device loss. A completely full or stalled drive can still interrupt the WAV.
- Both x86-64 desktop builds opened the 1024 × 640 camera desk in offline, emulated Debian containers using Xvfb and software OpenGL. The Windows build ran under Wine 10.0. The first Windows screenshot exposed unreadable text when the system supplied a light theme. A regression test reproduced the override. The desk now selects its own dark theme. The final preview screenshots were identical.
- The final x86-64 Linux movie check produced 97 pictures with six dropped and 164,013 identical stereo frames across both files. The Windows executable under Wine produced 102 pictures with one dropped and 163,375 matching stereo frames. Both silent takes had 38 pictures. All flashes on these runs were within 9 ms of the pulses. These are short synthetic tests sharing a busy machine. The results do not predict performance or sync with physical devices. Wine also logged service and driver setup errors during prefix creation. No native Windows session or Windows camera driver was tested.
- The ad-hoc signed Apple silicon app passed signature and executable hash checks before and after updating the idle M4 preview from 0.5.0. Launch Services ran the generated camera demo and exited. The installed executable SHA-256 is `64304f1814f6939556bfc578f342dee09d52b83d9e6879a10ba65d495193adb3`. The private preview folder holds the previous Mac bundle contents as a rollback archive and the M4 screenshot. No physical input or public broadcast was used.

The private, unsigned preview executables, SHA256SUMS, usage notes and screenshots are in the ignored folder `evidence/0.6.0.local.preview/`. Linux targets x86-64 GNU/Linux with a glibc 2.36 toolchain. Windows targets x86-64 GNU. These are local test builds.

| File | SHA-256 |
| --- | --- |
| `linux-x86_64/sapflow-studio` | `927ee1703f2348554277413587081483be4ce0a36cded971064bae7c257c0421` |
| `windows-x86_64/Sapflow Studio.exe` | `3ed8a3911ddf2070317a545e41d48a6fb9a429df2031008ae2f23da81c9a0418` |

### Operator acceptance still needed

1. Use a physical Windows laptop and a Linux laptop with a 720p MJPEG camera and stereo interface. Check refresh after unplugging, device names, permissions, the file picker and audio off by default. Include a Linux Wayland session. Ensure the selected devices close on **Change inputs** and after a take.
2. Send separate left and right signals. Check mono detection, clips and the device rate. Compare the MKV and WAV at a visible clap at each end of a full set and across the WAV part boundary. Verify disk use on real stage lighting, dropped pictures and the sound under load.
3. Disconnect only the camera during a disposable take. Look for the warning, a continuing WAV clock and a saved cue after the interruption. Check the end of the WAV and try a new take after reconnecting. Separately test loss of the mixer and a nearly full drive using scratch media.
4. Linux and Windows streaming, physical mixer performance and venue sync remain open. Only the Mac camera desk supports the Sapflow stream controls.

## 0.7.0 · Private rehearsal and server streaming on all three desktops

16 December 2026. From **Video & stream…**, Linux and Windows now offer the same **Rehearse stream…** and **Stream to server…** choices as Mac. The camera and mixer can be used with OBS closed. Streaming on the two new platforms requires 44.1 or 48 kHz when sound is selected. Higher rates still work for local recording. The portable stream encoder accepts 16-bit samples and targets stereo AAC-LC at 320 kb/s. Local sound goes separately to 24-bit WAV and MKV.

### What changed after testing

- Sapflow needs the second video timestamp to open the first part. Sending audio too early lost the opening packet. Studio now holds the opening audio until those two pictures are available. The portable AAC encoder keeps one overlap packet for the decoder. On Mac the entire AAC clock moves together when priming would place the opening packet before zero. This fixed a 1.3 ms error in the first interval.
- Heavy load exposed a full encoder queue and then a separate failure when the sound ran more than a second ahead of the picture. The portable encoder skips work on excess pictures, uses a cheaper filter under congestion and reuses the most recent image during short gaps. It continues to send audio even when H.264 skips a picture. The controller measures media already queued so a low frame rate alone cannot prevent recovery.
- A separate check fed only two images with two batches of 72,000 stereo frames each. The receiver saved 16 pictures and 142 contiguous AAC packets. Both tones survived all three seconds. Another test passed native 44.1 kHz mono through to identical stereo channels with a 440 Hz tone at the expected level in all 20 windows.
- The independent checker compares decoded 24-bit samples, AAC timestamps, channel separation, and pilot amplitudes in every complete 50 ms window. It includes the opening note and checks the decoded length against the WAV before excluding the final partial packet's zero padding from the amplitude measurement.

### Results

Rust 1.94.1 passed formatting, 41 ordinary Mac tests, both additional hardware tests and Clippy with warnings denied. Compiler checks and Clippy also passed for x86-64 Linux and Windows. Emulated x86-64 Linux passed 50 tests. The four media and core crates on arm64 Linux passed 37 tests plus a separate virtual ALSA input check with 14,880 frames.

The native Sapflow receiver, H.264/AAC packaging and MP4 recording used revision `78d0aed48222683b307f68cde2b0b0da9e5f77bf`. The Linux arm64 receiver SHA-256 was `2c19f799e49d4fbf4f42e8e8376dc3883ae2eadb1f5f9d8a4b90d1088735c830`. The Apple silicon receiver SHA-256 was `00f72874fcb3caf9df844fdbc5599e1a29a386f531ef3c39ec131d15f62cf8be`. Stock FFmpeg and ffprobe 7.1.6 on Debian and 8.0.1 and 8.1.2 on Mac served as independent test decoders. Studio used no FFmpeg runtime or in-house FFmpeg build.

- On arm64 Linux, a 12.023-second server take delivered 565 contiguous AAC packets. All 577,129 stereo frames matched between WAV and MKV. The checks also decoded HLS during transmission, private rehearsal with and without sound and the final server recording. Refusal, disconnection and **Stop sending only** left the local take running. A connection check sent no application data. An unknown certificate issuer and a mismatched name were both refused.
- Two synthetic high-motion runs paused RTMPS reads for 1.25 seconds. Each used an isolated local TLS relay. The two-second video averages before and after the pause fell from 9.57 to 0.72 Mb/s and from 11.30 to 0.87 Mb/s. These bursts can exceed the configured target. The targets recovered from 0.8 to 1.25 Mb/s and from 1.25 to 2 Mb/s. The server recorded 314 and 330 pictures in about 15 seconds each. Audio held at 320 kb/s with 705 and 706 contiguous packets. Local WAV and MKV matched for all 720,232 and 720,907 stereo frames. The local recordings missed seven and five pictures respectively.
- A loaded local Mac run timed out waiting for HLS. The same test and receiver binaries passed on the M4, including private, silent, delivery, refusal, stop, disconnect and a 1.25-second pause. In the pause test the server recorded all 451 pictures, 705 AAC packets at 321 kb/s and a 1 ms offset between the test flashes and sound pulses. The local WAV contained 721,600 frames. OBS and the installed Studio preview were left alone.
- The final x86-64 builds opened at 1024 × 640 under Xvfb and software OpenGL in offline Debian containers. Windows ran under Wine 10. The matching media examples each saved five private segments, 260 contiguous AAC packets at 320 kb/s and both pilot tones. On Linux the local files matched for 264,465 stereo frames, with 160 pictures recorded and six missed. On Windows they matched for 264,235 stereo frames, with 152 pictures recorded and 14 missed. These are emulated runs with synthetic inputs.

### Private preview

The ignored `evidence/0.7.0.local.preview/` folder contains the three previews, screenshots, instructions, codec sources and notices, and a checksum manifest. The Mac app is ad-hoc signed. The Windows executable is unsigned. These builds have no installer. The Mac app passed signature verification on the builder and after transfer, and opened locally with a generated preview.

| Executable | SHA-256 |
|---|---|
| Apple silicon | `cf9dd081bbe7c8d50fd4c71d00cc3e1025567477265508cc23316aa5cb37a33c` |
| Linux x86-64 | `c7df4fc296042f66e4db4b9ab510bc4fd8a9970c768adfb6a0733ab37188174d` |
| Windows x86-64 | `e0ed9d4f3518ea96ca594e64041a7178546ad34d1d77f5ac444c77fd5e38a98b` |

### Operator acceptance still needed

1. Open **Video & stream…** on physical Linux and Windows laptops and a Mac. Use the intended camera and stereo mixer. Confirm the channel labels, meters, clip warning and selected input rate. Include Wayland and high display scaling. Check folder selection and cancellation.
2. Use **Rehearse stream…** for a full set. Compare the received MP4, local movie and WAV with headphones, a visible clap at each end and a cue across the 30-minute WAV split. Check the opening note, stereo image, disk use, heat and dropped pictures.
3. Use **Stream to server…** with a private test destination. Check that only confirmation starts sending. Monitor actual playback on another device during uplink congestion and recovery. Verify **Stop sending only** keeps recording. Check a camera interruption, mixer loss and reconnection separately. Extended overload, device loss or exhausted storage can still interrupt a take.
4. Compare setup time, CPU use, sound and picture with OBS using the same inputs. No full set, public event, production server or physical mixer was used for the automated checks.

## 0.8.0 · Soundcheck for gigs

16 December 2026. The **Video & stream…** preview now holds the peak for each channel, names the quiet or clipped side and checks for matching channels and possible cancellation in mono. **Check again** clears the readings in preview. A new take starts fresh. If a channel falls silent after a clip, the main warning changes and **CLIP** stays by the peak. Test tones are labelled separately.

Studio measures the incoming samples without applying gain or processing. Each channel needs three active 100 ms windows in the last two seconds at about −48 dBFS RMS. Matching and cancellation checks require a full second with the difference or sum at least 30 dB below the combined channel power. Centred music can trigger a match. These are prompts to listen.

The operator sees input, WAV and stream progress separately. A one-second gap in input frames, WAV writes or media writes during sending raises a warning. The private receiver gets three seconds between completed segments. A clean private rehearsal carries a receipt into the next preview with the same inputs and audio format. It requires a saved WAV, a received stream, sustained signal on each selected channel during the take and no captured clips. An intentional quiet ending is fine. The confirmation keeps local results separate from server and playback checks.

### Verification

- Rust 1.94.1 passed formatting and Clippy with warnings denied on Mac and for x86-64 Linux and Windows. All 51 Mac tests passed on the M4, including three hardware encoder checks. Emulated Linux passed 58 tests plus the separate virtual ALSA test with 15,360 frames at 48 kHz stereo. A test on both systems closed a local connection during setup, then required at least 24,000 more WAV frames, checked the saved file length and rejected a rehearsal receipt.
- At 930 × 580 the UI test found and clicked **Check again** without starting a take. The 1024 × 640 screenshots show the Mac and Linux previews and the Windows stream setup. The x86-64 apps ran in offline Debian containers with Xvfb and software rendering. Windows ran under Wine 10.
- The Linux example saved six private segments and 262 consecutive AAC packets. All 266,479 stereo frames matched between the MKV and the 24-bit WAV. The local movie missed five pictures. The Windows example saved five segments and 260 consecutive AAC packets. All 264,896 stereo frames matched and the local movie missed three pictures. Both received streams measured 320 kb/s stereo AAC and passed the independent checks for both pilot tones.
- On the M4, native Sapflow ingest, H.264/AAC packaging and recording used revision `78d0aed48222683b307f68cde2b0b0da9e5f77bf` and receiver SHA-256 `0ef93548af2799da48c0aa574f8c495f03564a852330ddd6d97c56a8358f50ac`. Checks passed for private rehearsal, silent video, live HLS, delivery, refusal, stop sending, disconnect and certificate rejection. Stock FFmpeg and ffprobe 8.0.1 and 8.1.2 decoded the test files independently. Studio used no FFmpeg runtime or in-house FFmpeg build.
- With RTMPS reads paused for 1.25 seconds, the high-motion test averaged 7.84 Mb/s H.264 locally and 2.38 Mb/s at the receiver. Both averaged 321 kb/s stereo AAC. The receiver recorded 451 pictures, 705 continuous AAC packets, both tones and 1 ms between the flashes and sound pulses. The separate WAV held 721,600 frames. The same measurements held across two runs. Simpler material used fewer audio bits.

### Private review

The ignored folder `evidence/0.8.0.local.preview/` holds the preview apps, screenshots, instructions, codec sources and notices and `SHA256SUMS`. The Mac bundle passed ad-hoc signature verification on the M4 and after transfer. The Windows binary is unsigned. No installer or public release was made.

| Executable | SHA-256 |
|---|---|
| Apple silicon | `e44b11725dcdc02451a8f3496720ccfeaffcc9ac51270af9fdf77795d5969237` |
| Linux x86-64 | `2232d469e6e2e294ec64ef18a051ee84d7e3bb9f6f7aa127e05b5c6e5f793803` |
| Windows x86-64 | `1f544a65686a29051ce79d7cdac556344dc81bd11747b85c4240d1eea8983584` |

### Physical checks still needed

1. Open **Video & stream…** on Mac, Linux and Windows with the actual camera and stereo mixer. Use **Start preview**. Solo each side, then play the loudest passage. Confirm the missing side, held peaks and **Check again**. With a controlled test signal check duplicated and opposite channels. Confirm the result on headphones.
2. Use **Rehearse stream…** to record a full set. Listen to both copies, check a clap at each end and the 30-minute WAV split. Choose **New take → Start preview**. Check the receipt. Change the inputs and verify that it disappears.
3. In **Stream to server…**, check the silent-take warning and cancel. For a private test destination confirm the selected mixer, then monitor playback on another device while interrupting the uplink. Check the WAV continues and listen across the interruption. Try mixer and camera loss separately. Compare setup time and sound with OBS on the same hardware.

Automated checks used generated material and local receivers. A venue mixer, sustained stage load and audience playback still need operator review.

## 0.8.1 · Preserve the opening note on Mac

16 December 2026. Generated material only. The Mac stream used to discard every complete AAC priming packet. The first decoded music packet lacked the preceding window for overlap. A loud attack in the 0.8.0 WAV and local movie was absent for roughly the first 8 ms of the received music. The original receiver file had continuous timestamps. On the old build, the first 2 ms window had zero level compared with the WAV even after accounting for the 64 samples of fractional priming.

The Mac sender now keeps one additional AAC packet. It holds the opening picture for 21 ms extra when sound is selected. At 48 kHz the generated recording has 1,088 samples of decoder lead, including the 64 fractional samples. The test compares level and waveform against the WAV in five consecutive 2 ms windows on each side. It also checks the opening picture duration, subsequent timestamps, channel separation, sync flashes and sound across the take. Local movie and WAV encoding are unchanged. Linux and Windows already kept an overlap packet.

### Generated comparison on the M4

OBS 32.0.4 ran with an isolated home, a generated media file, no device sources and no publishing. Studio 0.8.0 ran through the movie example with the same generator. The source cycle matched byte for byte after encoding and decoding the lossless copy. The full OBS input had continuous audio timestamps and no quiet intervals. Both local encoders used hardware H.264 at 1280 × 720, 30 fps and a 4 Mb/s video target with 48 kHz stereo AAC targeting 320 kb/s.

| Two-minute local run | Studio engine | OBS with media source |
|---|---|---|
| Decoded pictures | 3,601 | 3,611 |
| AAC packets | 5,629 | 5,640 |
| Mean AAC payload | 250.9 kb/s | 320.0 kb/s |
| Audio relative to 119 sync flashes | −0.3 ms | −40 to −7 ms |
| Interior quiet periods | None detected | Both channels for 20 ms at 3.437 s |
| Main process CPU, one core = 100% | 21.1% | 34.4% |
| Largest sampled resident memory | 52 MiB | 255 MiB |

The different stop paths give slightly different durations. OBS runs the GUI and decodes a file, Studio generates samples inside the engine. The CPU readings exclude helper processes. These figures cannot predict a speed advantage or the sound of music on a physical input. The local Studio WAV matched all 5,761,600 stereo frames after 24-bit conversion. Its AAC encoder used fewer bits on the simple tones.

Both 30-second OBS repeats had a quiet interval on both sides, 21 ms at 9.020 s and 20 ms at 9.453 s respectively. A separate 20-second comparison also found a 20 ms interval at 2.863 s in OBS and none in Studio. Each interruption coincided with a 1,021 ms interval between audio pulses despite continuous AAC packet timestamps. The results describe the generated file source and this OBS profile only. The cause inside that path was not isolated. The normal OBS scene collections and profiles had identical contents before and after.

The comparison initially mistook leakage from a partially overlapping 1 kHz pulse for a stereo fault. It now removes the measured pulse component only for the 50 ms frequency checks. A separate pass checks each channel of the unfiltered decode for whole milliseconds of unexpected near-silence, excluding 100 ms at either end. This applies to generated continuous tones only. It caught the quiet periods above. The comparison returns exit 2 for an audio issue in either take.

### Verification of the Mac fix

- In the two-minute high-motion rehearsal the live engine reported zero dropped pictures or clips. The private receiver saved 121 segments, 3,601 pictures and 5,628 consecutive stereo AAC packets at about 324 kb/s. All 119 interior sync pulses were within 1 ms of the flash. Every one of the 2,400 full 50 ms windows of source audio passed after accounting for the decoder lead. The first unaligned window includes that lead. The first picture lasted 54 ms as intended.
- In the five 2 ms windows at the start of the generated note, received stereo RMS divided by WAV RMS measured 0, 0, 0, 0 and 0.518 before the fix. After the fix the ratios were 0.998, 0.990, 0.996, 0.996 and 1.011. The first signal now occurs at 22.67 ms on the stream clock. Keeping this short lead preserves the note.
- The opening waveform check passed on the private recording, live HLS and the separate server recording, including under RTMPS pressure. During the 1.25 s read pause the stream averaged 2.38 Mb/s H.264 against 7.84 Mb/s in the original. Both measured about 321 kb/s stereo AAC. Silent capture, stop sending, disconnect, refusal and certificate rejection passed. Native Sapflow handled ingest, H.264/AAC packaging and recording at `78d0aed48222683b307f68cde2b0b0da9e5f77bf`. The receiver SHA-256 was `b9b0c5fbdaf7e1e657bc1f62876538da8930d6039df791ffe3e095bf3ead6f41`. Stock FFmpeg 8.1.2 prepared and decoded the Mac fixtures. Stock 8.0.1 also checked local media. Studio used neither an FFmpeg runtime nor the in-house FFmpeg build.
- Rust 1.94.1 passed 51 Mac tests including the hardware cases. Formatting and Clippy passed for the media crates. The separate accelerated rollover test wrote and compared 86,448,000 numbered 24-bit stereo frames across the real 30-minute part boundary. This checks the writer independently of sustained capture. The isolated OBS companion check also passed with three cues, including one after disconnect.
- The ad-hoc signed Apple silicon preview is in the ignored `evidence/0.8.1.local.preview/` folder. Executable SHA-256 `cf347e6bf8b3714468a073bc9efd5eefed16f1e168e544e5d9666b463abe25bd` matched the builder and the local copy. The signature verified on both machines and the app opened with a generated preview. This Mac patch leaves the Linux and Windows 0.8.0 previews in place.

The checks used local receivers, generated signals and a synthetic clock. No live microphone, physical mixer, camera, external audience or production stream was used. Physical setup time, real music quality, full-set thermal behaviour and lip-sync on independent device clocks remain open.

## 0.9.0 · Live mix warnings and a review list

16 December 2026. The camera and standalone WAV desks share a visual warning in the fixed status strip. A sustained quiet side is named. The strip shows recovery until dismissed. A new warning appears even after dismissal. A five-second silent start shows **No sound yet** and creates no dropout entry. A rehearsal with a detected quiet passage no longer gets a clean receipt. Deliberate rests or a hard pan can trigger the same warning as a disconnected cable.

The WAV writer measures its own input in 100 ms windows and holds times in memory. It saves the optional `Audio checks.txt` after the WAV checkpoint. That keeps the device callback, video preview, stream, manual cues and mix independent of report writing. Times are relative to the WAV. A stalled input, stalled disk and stalled network remain separate conditions. This check cannot identify a fault confined to an encoder or audience player.

### Generated recordings

The [generated loss check](README.md#build-and-test) ran through private Sapflow rehearsal on each platform. In a 12-second take the right side went quiet at 1–3 seconds, both at 4–6 and the left at 7–9. The decoded audio included the deliberate pause at 10–10.5 seconds. It caused no warning. All three runs reported the same four channel rows, three warnings and three returns. The automatic checks left the single manual cue intact.

| Final run | 24-bit stereo frames | Local pictures | Dropped pictures | Consecutive received AAC packets | Private segments |
|---|---:|---:|---:|---:|---:|
| M4, hardware H.264 | 577,600 | 361 | 0 | 566 | 13 |
| Linux x86-64, emulated | 578,669 | 354 | 7 | 567 | 12 |
| Windows x86-64, Wine 10 | 576,929 | 328 | 33 | 565 | 11 |

- The test observed each warning 1.000–1.025 seconds after the corresponding generated loss on the final runs. It observed returns after 300–323 ms. Those are WAV positions read by the example. Display scheduling, a slow write or a blocked laptop can add delay. One earlier emulated run observed the first alert at 2.644 seconds for a loss starting at 1 second.
- The independent decoder checked 240 channel windows per run. It compared each 100 ms interval of WAV and the middle 50 ms of received AAC against the schedule, allowing for decoder lead. Both portable MKV soundtracks also matched every 24-bit WAV sample. Native Sapflow at `78d0aed48222683b307f68cde2b0b0da9e5f77bf` handled the private RTMP ingest, H.264/AAC packaging and recording. Stock FFmpeg and ffprobe 8.1.2 on the M4 and 8.0.1 locally served as test decoders. No in-house FFmpeg build, remote publisher or production service was involved.
- A separate clean 15-second M4 run saved 721,600 WAV frames, 451 pictures and 706 received AAC packets at about 323 kb/s. Both pilots, the first 10 ms and the 14 interior sync flashes passed. Sound followed the received flashes by 1 ms. The clean portable runs measured 320 kb/s stereo AAC with 260 packets on Linux and 259 on Windows. The normal tests generated no loss warnings.
- Rust 1.94.1 passed formatting and Clippy with warnings denied on the three targets. The M4 passed 59 tests including hardware encoding, plus the accelerated check of all 86,448,000 stereo frames across a real 30-minute WAV split. Emulated Debian passed 66 ordinary tests and a separate virtual ALSA stereo test which muted and restored only the right channel and read back 91,680 frames. An earlier ALSA attempt stopped before recording any frames. The same build passed seven repeats. The final version preserves the original input error if no frames reach disk. One early Windows run hit a Rosetta translation trap. The console example passed separately from the Xvfb display, including on the final build.

### Private review

The ignored `evidence/0.9.0.local.preview/` folder holds the previews, documentation, codec notices and source archives, generated example report, screenshots, logs and checksums. The Mac bundle passed ad-hoc signature checks on both Macs. The Windows executable is unsigned. No installation, external upload or publication took place.

| Executable | SHA-256 |
|---|---|
| Apple silicon | `199ff34595c7588455198e5437afc3ede217cf15fb9693ff3a3cc7895b01303e` |
| Linux x86-64 | `56a28d614b6e909653c226c3dd7f5965227b95803ae5d7153a7132100f2e5f0e` |
| Windows x86-64 | `0ccadc93797c7b16a1e43acf34bd996e0f037215990c68408964c990f8851476` |

All three packaged previews opened with the test pattern at 1024 × 640. A disposable driver exercised the Mac camera desk at 930 × 580. The screenshots in `alerts/` show a live loss, recovery and saved review. The driver used generated media and a private receiver. No microphone, mixer, camera or audience was used.

1. For a generated-only operator check, launch the app with `STUDIO_TEST_LOSS=1`. Choose **Video & stream… → Test pattern → Start preview → Rehearse stream…**. Give it 12 seconds. Confirm the side named in each amber warning matches the quiet meter. The stop and cue controls should stay in place.
2. Dismiss the first recovery notice. The second warning should appear across the bottom. Mark a cue and stop. Compare the report with the four rows in `alerts/Audio checks.txt`. Start another preview and check that the previous rehearsal has no clean receipt. Close the test app and clear the environment setting.
3. For the independent recorder, the virtual ALSA test checks the simulated mixer and a minimum-size layout test checks dismissal, a new incident, stale input and the review message. Physical Windows and Linux laptops, a real stereo mixer's noise floor and a full live set remain untested.

## 0.10.0 · Drive protection for the gig recording

16 December 2026. The camera and independent recorder now hand whole audio blocks to a dedicated WAV worker. The callback, cue controls and stream can continue while the WAV writer catches up. The visible backlog counts accepted audio waiting to be written. A write can complete before its next on-disk checkpoint. The 30-second limit and 8,192-item limit apply together. Overflow closes the recording at the accepted prefix and shows a warning.

The [drive guide](README.md#if-the-drive-falls-behind) describes the defaults. A five-second backlog retires the local movie for the rest of the take. At the low-space threshold Studio also finishes the private rehearsal copy, which uses the same drive. The threshold includes 15 minutes at the selected WAV format plus 64 MiB. Free-space estimates use the caller's available space on the selected drive. These choices leave a margin for finishing files. They cannot guarantee remaining time or preserve unwritten audio through a crash.

### Generated drive faults

The [repeatable cases](README.md#build-and-test) use generated material only. A simulated pause blocked the WAV worker for 6.3 seconds. Separate tests reported a low-space reading, failed the movie path or stopped the WAV writer just after two seconds. No physical drive was filled or detached. After each incident the example marked a second cue at or after eight seconds. The independent decoder compared repeating 24-bit samples, checked the saved movie and stream for missing stereo pilots and walked the received AAC timestamps. Each portable movie's PCM matched the overlapping WAV samples.

- On the M4 the slow case preserved 483,200 stereo WAV frames. The movie soundtrack ended at 5.972 seconds. The private stream reached 10.068 seconds with 473 consecutive AAC packets. A movie fault at two seconds also preserved 483,200 frames and 473 packets.
- With simulated low space on the M4, the private rehearsal and movie soundtracks ended at 2.047 seconds. The WAV reached 481,600 frames. With a failed WAV, Studio reported an incomplete master. The saved WAV header covered 96,000 frames and the movie and received audio both reached 10.068 seconds.
- A separate M4 loopback broadcast reached native Sapflow while the publisher saw low space. Local video stopped at 61 pictures. The WAV reached 577,600 frames. The live HLS check decoded 150 pictures during the send. The receiver saved all 361 pictures and 566 AAC packets with both pilots, the opening 10 ms and a measured 1 ms offset on the sync flashes.
- In a separate RTMPS pressure test the local and received video rates measured 7.84 and 2.38 Mb/s respectively. The AAC rates measured 320,872 and 321,323 b/s. Private rehearsal, silent rehearsal, delivery, stopping the sender, disconnect and refusal also passed. A clean 15-second high-motion run saved 721,600 stereo WAV frames and 451 pictures.
- The receiver and in-process ingest, H.264/AAC packaging and recording used Sapflow at `78d0aed48222683b307f68cde2b0b0da9e5f77bf`. The separate server executable had SHA-256 `b9b0c5fbdaf7e1e657bc1f62876538da8930d6039df791ffe3e095bf3ead6f41`. Stock FFmpeg and ffprobe 8.1.2 on the M4 and 8.0.1 locally served as independent decoders. No in-house FFmpeg build or production services were used.

| Generated private rehearsal | Slow WAV, stereo frames | Receiver audio through stall | Movie fault, WAV frames | Low space, WAV frames | Failed WAV, movie audio |
|---|---:|---:|---:|---:|---:|
| Apple silicon M4 | 483,200 | 10.068 s | 483,200 | 481,600 | 10.068 s |
| Linux x86-64, emulated | 481,216 | 10.027 s | 480,378 | 480,877 | 10.008 s |
| Windows x86-64, Wine 10 | 481,134 | 10.027 s | 480,395 | 480,812 | 10.007 s |

The interrupted Windows WAV advertised 48,142 frames. Studio's recovery routine on the M4 found 96,046 complete stereo frames. All recovered 24-bit samples matched the corresponding movie soundtrack. Recovery also refused to overwrite the new file. The second half of that WAV prefix was beyond its last checkpoint. The remaining performance was only in the movie and received copy.

Rust 1.94.1 passed formatting and Clippy with warnings denied for the three targets. The M4 passed 63 tests and a separate accelerated 30-minute WAV rollover check. Emulated Debian passed 70 ordinary tests. The additional virtual ALSA input test read back 92,160 frames. The buffer test deliberately filled 30 seconds before allowing any writes and verified the entire ordered prefix, late cue and interruption marker. A read-only file test distinguished a cue failure from a WAV checkpoint failure. The previous generated channel loss and clean stream checks passed on all three platforms.

Wine under Rosetta intermittently trapped with `invalid gdt selector index 5` on the Windows console example. The low-space run completed first. The remaining cases completed in separate attempts on the same binary, with a fresh Wine prefix under Xvfb for the last one. Logs include the failed attempts. The cause has not been isolated on native Windows. These are emulated checks. Physical Windows and Linux laptops, a real mixer, a failing physical drive and a full live set remain untested.

### Private review

The ignored `evidence/0.10.0.local.preview/` directory contains the ad-hoc signed Apple silicon app, Linux executable, unsigned Windows executable, notices, exact codec source archives, logs, screenshots, documentation and checksums. No installation or publication took place. Previews opened with generated media at 1024 × 640. A disposable Mac UI driver exercised the camera desk at 930 × 580.

| Executable | SHA-256 |
|---|---|
| Apple silicon | `0b631f3f7604b8f5f9051b0714b7ec19e0e063ee298737e1c060aba98366a8f4` |
| Linux x86-64 | `6ea3612eebd89351ef337bcfd08b5ccf506271fda1fa43403bd85a4eb8934328` |
| Windows x86-64 | `86ecb33e1e0a6a9cc2c5853baf5ed3ac8faae9c8f07d9984ab0810ee4b7129ae` |

1. Launch with `STUDIO_TEST_DRIVE=slow` and choose **Video & stream… → Test pattern → Start preview → Rehearse stream…**. Compare the bottom strip and the separate WAV and stream indicators with `drive/slow-active.png`. Check that the WAV catches up and the local video remains off. Mark a cue after eight seconds, stop after ten and check the WAV end and cue time.
2. Repeat with `STUDIO_TEST_DRIVE=low`. Look for **Local video off**, a short rehearsal copy, an estimate of WAV minutes and advancing WAV progress. The receiver and local video are both short. The WAV continues.
3. Repeat with `STUDIO_TEST_DRIVE=failed`. The movie and receiver should run on, and **Check files** should appear after stop. Inspect the movie soundtrack. Choose a fresh name for **Recover WAV…**. Close Studio and clear the test setting.

## Second WAV on another volume · private preview 0.11.0

16 December 2026. Generated tone and test pattern only. The audio desk and camera desk can write the same 24-bit samples and cues to two volumes. Each writer has its own limited queue, checkpoints and final result. The main drive controls local video protection. A backup failure leaves the main recording running. A main WAV failure leaves the backup recording and the WAV clock follows it. Studio waits for both WAV writers and outstanding camera cues before reporting completion.

### Copy and continuity checks

The M4 used a temporary mounted HFS+ image for the backup. Emulated Debian used a memory filesystem. The Windows executable ran under Wine 10 with that filesystem on a separate drive letter. Each check first refused two folders on one volume. The camera harness checked the two cue logs, the surviving WAV length against captured frames and every PCM byte common to both files. The independent decoder checked stereo pilots, the repeating 24-bit sequence, movie audio, AAC packet spacing and cues after eight seconds. All 15 ten-second cases passed.

| Generated private rehearsal | Backup frames after main WAV failure | Main frames after backup failure | Peak backlog on stalled backup | Consecutive AAC packets during stall |
|---|---:|---:|---:|---:|
| M4 | 483,200 | 481,600 | 6,300 ms | 472 |
| Linux x86-64, emulated | 480,329 | 480,546 | 6,329 ms | 471 |
| Windows x86-64, Wine | 480,569 | 480,841 | 6,293 ms | 471 |

The other two cases on each platform used normal writes and simulated low backup space. Both WAVs matched through the end in those cases and after the stall. Separate generated quiet passages produced matching audio check reports. On the M4 the audio-only recorder also kept the late cue and the full surviving WAV after either writer failed. No input devices, live destinations or physical drive failures were used.

The M4 sent two additional generated 12-second tests to a separate loopback Sapflow process built from `78d0aed48222683b307f68cde2b0b0da9e5f77bf`. Both runs simulated low space on the main drive. Local video stopped after 61 pictures. Both WAVs matched at 577,600 stereo frames. Live HLS played during send. Sapflow recorded 361 pictures and 566 AAC packets. The simple pilots measured 190 kb/s in the recording. The broadband fixture measured 334 kb/s in the HLS sample and 323 kb/s in the recording, with sound 2 ms after each measured flash. These are content-dependent measurements. Stock FFmpeg 8.1.2 on the M4 and 8.0.1 on the development Mac served as external test decoders. The application and receiver used native media paths.

Rust 1.94.1 passed formatting and Clippy with warnings denied on all three targets. The M4 passed 66 tests and the separate accelerated 86,448,000-frame WAV split. Emulated Debian passed 73 tests and a virtual ALSA check that read back 92,160 frames. The tests include a full queue on either writer and identical stereo WAVs with timed cues. The four previous Mac drive checks and clean and dropout rehearsals on all three platforms passed.

One concurrent Linux run also incurred a main WAV backlog. The main WAV completed and the local video stopped early. All seven checks passed in isolation. Wine setup and a later run encountered Rosetta errors. One Windows dropout rehearsal reported an encoder backlog. The low-space and dropout cases passed on separate retries. The successful dropout run saved 577,128 matching stereo frames. Keep the failed attempts with the evidence. A real mixer, laptop I/O, device sharing, physical unplugging, native Windows and Linux and a full gig remain untested. Volume IDs cannot establish physical independence. Loss of input or power can affect both copies.

### Private review

The ignored `evidence/0.11.0.local.preview/` folder holds the ad-hoc signed Apple silicon app, Linux and unsigned Windows executables, exact codec archives and notices, screenshots, logs, source tree ID, documentation and checksums. The previews opened at 1024 × 640. A disposable driver exercised the camera desk at 930 × 580. Nothing was installed on the operator's system or published.

| Executable | SHA-256 |
|---|---|
| Apple silicon | `ebf20dcec524b24eb514dcd8a59efe16f3279cb20c5de23806f1c62e98683e54` |
| Linux x86-64 | `e18966fbfad23f5aafd1551178f69e952b9d9e8aab25bc6544c5f129fc601571` |
| Windows x86-64 | `1517e92d2e7300a1b5fa8aae172eff34c81e734c2681a4655710e0de3d46ced4` |

1. Use two writable volumes. In **Record audio…**, choose **Test tone → Check levels → Back up WAV…**. Choose the second volume. Choose **Record WAV…** on that same volume. Expect a message and no recording. Retry on the main volume. Mark a cue, stop and compare both WAVs and logs. Confirm the backup selection clears for the next take.
2. Choose **Video & stream… → Test pattern → Start preview → Back up WAV…** and select the second volume. Choose **Rehearse stream…** on the main volume. Mark a cue after eight seconds. Stop after ten. Check both WAV results, the received copy and **Copy backup folder path**.
3. Repeat with only `STUDIO_TEST_BACKUP=slow` set before launch. Expect **Behind**, then **Recording**, with the main WAV and stream continuing. Repeat with `STUDIO_TEST_BACKUP=failed`. Expect **Backup failed** and a saved main WAV.
4. Clear the backup fixture and launch with `STUDIO_TEST_DRIVE=failed`. Expect **Main WAV failed**, an advancing backup and **Check files** after stop. Listen through the last note of the saved backup. Clear the test setting.

## Gig check · private preview 0.12.0

16 December 2026. Generated audio and test pictures only. The camera preview now brings the live mix, recording drives, last successful private rehearsal and server connection into one check. The same panel shows the destination before sending. Only **Send and record** starts publication. The optional connection test uses TLS without the stream key or media.

### What passed

- At 930 × 580, desk tests clicked through the checks, rejected a backup on the main volume, removed the checked folder before starting and cancelled without recording or sending. After explicit confirmation a loopback server dropped the connection. The WAV advanced by at least another 24,000 frames and saved. A separate rehearsal started from the panel and showed evidence on the next preview only after a successful save.
- A disposable Mac driver exercised both drive choices with a mounted HFS+ image and checked for leftover files. The write test preserved an existing file with the same name. A volume ID alone cannot establish that two drives are physically independent.
- The M4 ran the native Sapflow receiver from `78d0aed48222683b307f68cde2b0b0da9e5f77bf` on loopback. The TLS probe closed before RTMP and both the wrong-name and untrusted-certificate cases failed as expected. With reads paused for 1.25 seconds during a 15-second motion test, local and received H.264 averaged 7.84 and 2.38 Mb/s. Stereo AAC averaged 321 kb/s in each recording. Live HLS and the receiver recording had distinct left and right pilots with sound 2 ms after the measured flashes. The WAV held 721,600 frames. Stock FFmpeg 8.1.2 on the M4 and 8.0.1 on the development Mac served as independent test decoders.
- The final Linux and Windows clean rehearsals each yielded 260 consecutive AAC packets at 320 kb/s. In each 12-second loss test the warnings identified the right side, both sides and the left side, and ignored the half-second pause. Both received copies had 565 consecutive AAC packets. The respective WAVs held 576,811 and 576,751 stereo frames.
- Rust 1.94.1 passed formatting and Clippy with warnings denied for the three targets. The M4 passed 72 tests plus the accelerated 86,448,000-frame WAV split. Emulated Debian passed 79 tests plus the virtual ALSA test with 92,160 frames. Windows under Wine 10 passed two drive and five Gig check tests in the final run.

### Unresolved Windows result

One earlier Windows desk test under Wine saved only 1.45 seconds of AAC in the private stream copy. The WAV and MKV audio matched for all 251,457 frames (5.24 seconds). The test failed on stream completion. Its first assertion did not record the underlying stream status. The test now includes it on failure. The next run, two single-CPU runs, two runs with CPU contention and the final run passed. A separate 15-second motion rehearsal gave 705 consecutive AAC packets at 320 kb/s with both pilots and 720,510 matching WAV and MKV frames. The cause remains unresolved. See `checks/wingig12.log`, `checks/win-incident.log` and the repeat logs. Some emulated tests dropped pictures. Native Windows and Linux laptops, a physical mixer, a full set and an audience connection remain untested.

### Private review

The ignored `evidence/0.12.0.local.preview/` folder contains the ad-hoc signed Apple silicon app (build 13), Linux and unsigned Windows executables, codec sources and notices, screenshots, logs, source tree ID, documentation and checksums. No public release or installation on the operator’s system took place.

| Executable | SHA-256 |
|---|---|
| Apple silicon | `f36e81828bde9fea97193b665c18a0341f45bd3f9acc4d9f521d8d26b6a0ce03` |
| Linux x86-64 | `3caa6c3c7c6cda43fb6ae251e942f404aa94fbe38e48e4bff6f210e52ceb7885` |
| Windows x86-64 | `840d1094aab7588d03c3dc065ed3e53e73004005d1e780c395fe7889697fd55f` |

1. From **Video & stream… → Test pattern → Start preview**, select **Gig check…**. Compare the camera desk and checklist with `camera.png` and the platform PNGs at 1024 × 640. Expect two live meters and a test pattern label. Check that **Reset peaks** clears held peaks and that the next signal updates them.
2. Select **Choose main folder…** and **Back up WAV…** on one volume. Expect the warning in `checks/same-volume.png` and a disabled rehearsal button. Remove the backup and choose another volume. Look for the two write results in `checks/two-drives.png`. Wait one minute and select **Recheck drives** to refresh free space.
3. Select **Stream setup… → Local RTMP**. Use a dummy key and choose **Review gig check**. Compare with `checks/confirm.png`. Check the destination, hidden key and live warning. Use **Back**, then **Cancel**. No take should start.
4. Reopen **Gig check…**, select a private folder and choose **Rehearse privately**. Stop and save after at least five seconds. Check the WAV and received copy. Choose **New take → Start preview → Gig check…** with the same inputs and look for the last rehearsal result.

## Audio under video load · private preview 0.12.1

16 December 2026. Generated sound and pictures only. Studio now reserves room for queued sound and the final stop signal on Linux and Windows. It skips older JPEGs before decoding them, spreads retained pictures across the queue and slows preview updates when sound backs up. The limits are three seconds of PCM, 512 blocks and ten JPEGs. A full Mac hardware queue can now skip an incoming raw picture without ending the take. The desk reports skipped pictures separately from the WAV result.

### What the tests established

- **Portable encoder.** With the consumer paused, 0.12.0 failed at 1.024 seconds on both x86-64 builds. We supplied 375 blocks of 8 ms each before allowing the worker to run. The updated encoder accepted all 144,000 stereo frames and Stop. Each Sapflow receiver saved 142 consecutive AAC packets at 319 kb/s, with both pilots, the opening overlap packet and the partial tail. The two MP4s matched byte for byte. The test kept ten of 90 camera pictures and encoded 19 pictures including holds. This reproduces an encoder limit. The original 0.12.0 Wine incident lacked a reason, so its cause remains open.
- **Single CPU under Wine.** A first 15-second motion test kept continuous sound but a decoded patch stayed unchanged for 5.387 seconds. After spacing out retained pictures and limiting preview work, that maximum was 0.832 seconds in a repeat. The received copy had 74 pictures including holds and 706 contiguous AAC packets at 320 kb/s. The local MKV and WAV had 721,158 identical stereo frames. This is a stressed, emulated run. It still had visibly reduced motion. The patch comparison is specific to the generated noise pattern.
- **M4 hardware.** We simulated a full local hardware queue at 2.4 seconds and a full stream queue at 3.4 seconds for 200 ms each. Each output omitted exactly its six expected pictures and resumed on the original clock. The local and received recordings both measured 322 kb/s stereo AAC. The received copy covered all 587,200 WAV frames with 512 samples of final padding after decoder overlap. Live HLS and the server recording had distinct pilots and a 1 ms sound offset from the test flashes. The separate private Mac rehearsal shared the encoder and covered all 296,000 WAV frames.
- **Network.** The M4 ran native Sapflow `78d0aed48222683b307f68cde2b0b0da9e5f77bf` over loopback. Pausing TLS reads for 1.25 seconds gave 7.84 Mb/s local and 2.38 Mb/s received H.264. Both recordings measured 321 kb/s stereo AAC. The receiver recorded 706 consecutive AAC packets with a 2 ms flash offset. The WAV held 721,600 frames. Private, silent, refusal, disconnect, stop sending, untrusted certificate and wrong-name checks passed. Stock FFmpeg 8.1.2 and 8.0.1 served as independent test decoders. Neither the stock nor in-house FFmpeg build powers Studio.
- **Checks.** Formatting and Clippy with warnings denied passed for all targets. Rust 1.94.1 passed 72 tests on the M4 plus the accelerated WAV split. Emulated Debian passed 82 tests plus the virtual ALSA check with 91,680 frames. The Windows app, video and audio test binaries passed 64 tests under Wine 10. Both clean portable recordings had continuous 320 kb/s AAC. In both loss rehearsals the warnings identified right, both and left channel losses and ignored a half-second pause.
- **Retries.** Rosetta stopped with an invalid GDT selector during a Windows desk test. The same binaries passed on an isolated rerun. See `wingig13b.log` and `wingig13c.log`. Two early Mac checks made incorrect assumptions about equal audio and video buffer counts and an automatically added cue. The corrected checks account for the six omitted pictures and add a cue explicitly. The logs include those first attempts. Physical mixers, actual camera inputs, native Windows and Linux, a full gig and audience playback remain untested.

### Private review

The ignored folder `evidence/0.12.1.local.preview/` contains Mac build 14 (ad-hoc signed), the Linux and unsigned Windows builds, codec archives and notices, screenshots, logs, three generated stream copies, source tree ID and checksums. Two Mac packaging runs produced identical signed executable hashes. No installation on the operator’s system or publication took place.

| Executable | SHA-256 |
|---|---|
| Apple silicon | `ea87cb15669d9402957d5c50b29176d53e892e11949d766724b0d0241d33c53a` |
| Linux x86-64 | `2109ed6c4513cc4fbd1133ca8038d9138680edda2fce6121ce689c25ed41d7da` |
| Windows x86-64 | `af557bd405ca4ee19baee4c98c3ff724c1670e01f43964fa570d1803e69cfe6d` |

1. On Mac launch the preview with `STUDIO_TEST_ENCODER=1`. Choose **Video & stream… → Test pattern → Start preview → Gig check…** and rehearse privately for six seconds. Mark a cue, stop and save. Compare the saved take with `checks/skipped.png` at 930 × 580. Expect six pictures skipped in each count, **WAV Saved** and **Stream Received**. Clear the setting. A normal take should omit the skip counts unless the hardware queues actually fill.
2. Run `scripts/check-stream.py` with Python, the Mac movie-check executable, the native Sapflow executable and `encoder` as the last argument. Check the two different six-picture gaps and full audio coverage. The receiver uses disposable loopback addresses only.
3. On Windows or Linux run the studio-video test matching `a_paused_encoder` with `STUDIO_ENCODER_CHECK` naming an unused MP4 path. Check the result with `python3 scripts/check-portable.py --backlog <file>`. For a separate generated run set `STUDIO_STRESS_PATTERN=1`, run movie-check with an empty directory and `--rehearse --seconds=15`, then run `python3 scripts/check-portable.py <directory> --motion`. Check the WAV and MKV, pilot levels, packet clock and visible movement.

## Reconnect and audience sound · private preview 0.13.0

16 December 2026. Generated sound and pictures only. No physical input, public stream, installation or release. The Mac tests used hardware H.264, 48 kHz stereo AAC and a separate 24-bit WAV. The receiving process was native Sapflow `78d0aed48222683b307f68cde2b0b0da9e5f77bf` on loopback. Stock FFmpeg 8.1.2 on the M4 and 8.0.1 for the portable checks were independent decoders. Studio uses Symphonia for its muted playlist samples.

### Full-length M4 rehearsal

The 90-minute run used a frozen development build made before the retry timing, cancellation and viewer startup fixes. The revised build below ran the ten-minute and shorter checks. The private logs record separate executable and source hashes.

- Studio sent generated 720p30 pictures and stereo sound to native Sapflow through a local TLS proxy. Three connection cuts, two 2.45-second uplink pauses and three bursts of four busy CPU workers exercised recovery. The harness requested video restoration after each audio-only switch. All seven reconnections completed. Both encoders skipped the six deliberately omitted pictures on their respective paths. The peak observed interval between fresh HLS segments was 3.24 seconds.
- All 259,201,600 local stereo frames matched the source sample for sample. The three full 30-minute WAV files each held 86,400,000 frames. The final buffer added a fourth file of 1,600 frames. Studio reported no clipping. The local movie measured 323.7 kb/s stereo AAC.
- The receiver saved five files, including two audio-only files at 320.0 and 325.6 kb/s. All five decoded. The recordings contained 259,086,336 AAC samples per channel, about 2.401 seconds less than the WAV including codec padding. A second pass found both expected tones in all 107,930 measured 50 ms windows, excluding the first and last two full windows per file. This checks retained audio. It cannot count live playback stalls or recover time lost between files.

### Revised build

- **Ten minutes on the M4.** Three connection cuts, four rejected TLS connections during the first outage, two 2.45-second uplink pauses, three bursts of four CPU workers and deliberate encoder picture skips. Studio resumed sending after each cut and switched to audio only twice. The harness requested both video restores. All 28,801,600 local stereo frames matched the source sample for sample. Receiver recordings contained 28,359,680 AAC samples per channel, about 9.207 seconds less than the WAV including codec padding. Both audio-only files measured above 320 kb/s. The longest observed interval between new completed HLS segments was 7.74 seconds.
- **Recovery timing.** A previous 46-second run carried the retry delay from a network outage into an audio-only switch. The receiver came up 18.727 seconds short. The corrected switch starts immediately. The final 46-second run came up 8.188 seconds short, including the forced outage. The local WAV matched all 2,209,600 stereo frames. Both generated pilots were present in all 739 measured 50 ms windows of the received recordings. The verifier also rejected a muted right channel and deliberately swapped channels. The separate 42-second run without repeated TLS interruption came up 1.137 seconds short.
- **Viewer check.** A first run missed the opening right-channel loss while waiting for the playlist to advance. Studio now repeats that first successful check after 350 ms. Three repeats and the final regression run identified the right, both and left channels going quiet in order, followed by stereo recovery. The longer outage also changed the indicator to stale. The viewer check is a sample of the selected playlist from one laptop. It can miss short losses and cannot establish what a particular listener heard.
- **Other network checks.** With reads paused for 1.25 seconds the received H.264 measured 2.38 Mb/s against 7.84 Mb/s locally. The receiver kept 706 consecutive stereo AAC packets at 321 kb/s with a 2 ms offset from the flashes. Normal delivery, private rehearsal, video without sound, key refusal, cancelling a retry, stopping just the stream, encoder pressure, wrong certificate name and untrusted issuer passed.

### Portable checks

Linux x86-64 ran on emulated Debian with glibc 2.41. The first 2.31 link failed because the test system's ALSA library requires newer glibc symbols. Windows x86-64 ran on Wine 10. The isolated container had no network connection or physical sound or camera devices during tests.

- **Under load.** The first Windows rehearsal failed with a stream encoder overload. An isolated rerun and a longer rehearsal passed. The overload remains relevant on slow laptops. The two 12-second runs skipped 127 stream pictures on Linux and 69 on Windows. The received copies still contained 565 and 564 consecutive AAC packets respectively at 320 kb/s. Both pilots passed. Local MKV and WAV audio matched across 576,604 and 576,492 stereo frames respectively.
- **Server unavailable.** Both builds reported the failure and completed their local takes. WAV and MKV samples matched across all 264,543 frames on Linux and 265,547 on Windows.
- **Automated checks.** Rust 1.94.1 formatting and Clippy with warnings denied passed, including both cross targets. The M4 passed 77 tests, four generated hardware encoder tests and the accelerated WAV rollover. Linux and Windows passed 91 tests each. The separate virtual ALSA check returned 92,160 frames.

### Operator review

The ignored folder `evidence/0.13.0.local.preview/` contains the ad-hoc signed Apple silicon app (build 15), Linux and unsigned Windows executables, source archives for the codecs, notices, test logs, setup screenshots and checksums. Keep the binaries private pending distribution review.

| Executable | SHA-256 |
|---|---|
| Apple silicon | `15648dc0674a32ee35011e508545bebc6d28f516887eb791c480ca821b152bd3` |
| Linux x86-64 | `3e60734cfd7e54d7fab497321fce2a787e0c27d25c9b22dbf45a7bcd064cd76f` |
| Windows x86-64 | `2f3d4887bbae00dc65c6165a53c95b5f6edb93f1c07c0b7efbcf18ab960f3763` |

1. At laptop size, choose **Video & stream… → Test pattern → Start preview → Stream to server…**. Compare with the three setup screenshots. Audio-only fallback should start unticked and the optional audience field empty. Changing destination or cancelling clears the key and these options. No take starts during review.
2. For an isolated test with an AAC-only capable receiver, use **Local RTMP**, its test key and a viewer playlist. Enable fallback. Confirm the destination and viewer link, then **Send and record**. Expect an advancing WAV and a separate report of sound on both viewer channels. Never use a production key for a test.
3. Interrupt that test receiver. Check the retry count, viewer warning and advancing local WAV. Restore it and check that sound returns. Simulate sustained congestion and check **Audio only**. Use **Restore video** once the link is stable. **Stop sending only** should leave the take running. Stop and save, then check the local movie and WAV independently.
4. Before venue use, check the physical mixer, native Windows and Linux laptops, a real uplink and independent players through a track switch. Check the replay across every receiver recording. Reconnection can lose live sound even when the local master is intact.

### Audience playback · 0.13.0 private preview

On 16 December 2026, the M4 ran six 60-second generated gigs through the same local player bundle in headless Chrome 159.0.8154.59. Studio published over local TLS to native Sapflow at `78d0aed48222683b307f68cde2b0b0da9e5f77bf`. FFmpeg 8.1.2 decoded separate samples and receiver recordings for comparison. A silent Web Audio worklet measured the browser's decoded left and right pilot tones. Frame callbacks counted presented pictures.

| Observation | Three short cuts with a blocked uplink | Three cuts with four refused retries and a blocked uplink |
|---|---|---|
| Longest interval between stereo readings per run | 0.75, 1.15, 1.85 s | 8.75, 8.30, 9.45 s |
| Stereo windows between 32 and 38 seconds | 360 of 360 | 360 of 360 |
| Presented frames during that interval | 0 | 0 |
| Intervals over 200 ms on video return | 0 | 0 |
| Presented frames between 48 and 59 seconds | 328 to 330 | 328 to 329 |
| Receiver audio shortfall against WAV, including codec padding | 1.09 to 1.28 s | 8.11 to 8.30 s |

Every local WAV matched all 2,881,600 expected stereo frames. Three of the six runs had a single 50 ms window where only one pilot cleared the detection threshold. The final pair also passed stricter checks rejecting three consecutive single-channel windows and any interval of 500 ms or more between stereo readings after 32 seconds.

A plain hls.js 1.7.4 control stopped producing stereo at the switch to sound only. An earlier player repeated the wrong initialisation and left 5.20 seconds between stereo readings on video return. Keep automatic fallback opt-in until the intended listener and replay paths have been checked. The local master, the server recording and audience playback have different failure modes.

The private logs and checksums are in `evidence/0.13.0-audience.local.preview/`. The generated test excludes real inputs, the public network, native Safari playback and other operating systems. Periodic pilot tones cannot distinguish skipped or repeated passages that contain identical tones.

### Keeping the music through a longer outage

The later 0.13.0 development source was tested on 16 December 2026. The earlier packaged previews above predate this change. The M4 Max generated 720p30 pictures and 48 kHz stereo with a different identifying pitch each second. The audience check used a silent Chrome 159 audio graph. Studio published to native Sapflow at `78d0aed48222683b307f68cde2b0b0da9e5f77bf` over loopback TLS. Stock FFmpeg 8.1.2 decoded the receiver recordings independently.

A seven-second cut with the previous publisher left the received audio 8.439 seconds shorter than the WAV. Chrome missed every marker from second 15 through 22. With the new publisher alone the shortfall fell to 55 ms, but Chrome still skipped those eight seconds. The final checks use both the revised publisher and a player that preserves the recovered music through subsequent track changes.

| Final generated check | Longest interval between stereo readings | Receiver shortfall against WAV | Source seconds 10 to 58 heard in order |
|---|---:|---:|---:|
| Four rejected reconnects | 6.60 s | 12 ms | 49 of 49 |
| Seven seconds offline, new playlist | 6.65 s | 12 ms | 49 of 49 |
| Seven seconds offline, retained playlist | 5.60 s | 12 ms | 49 of 49 |
| Seven seconds offline, then 512 kb/s for eight seconds | 6.55 s | 33 ms | 49 of 49 |

Each 72-second run included another 2.45-second uplink stall, a CPU load burst, two periods of audio alone and two video restores. There was no second interval over 200 ms between successful stereo readings. Each marked second in the measured passage produced 19 to 21 stereo readings of 50 ms. Three windows across the four runs cleared only the left pilot threshold. The received AAC tracks measured 319 to 329 kb/s rounded. All 5,668 measured stereo windows in those files passed. Receiver duration comparisons include codec padding. The WAV matched all 3,457,600 generated stereo frames on each run.

The pause is audible. At normal tempo the 53-second marker arrived around 62 to 63 seconds into the test. A separate 60-second quick reconnect kept video and missed the 15-second marker. Its receiver recording came up 1.153 seconds short, and the largest interval between stereo readings was 0.80 seconds during the subsequent uplink stall. All 2,881,600 local stereo frames matched. The source markers can miss subsecond skips. These tests do not establish continuous delivery to every player or at a real venue.

Studio's ignored `evidence/0.13.0-outage.local.preview/` folder holds the checksums, generated verification scripts and logs. No input devices, remote streaming services or distributed builds were used.

### Keeping the music on a quick video reconnect

16 December 2026. Generated 720p30 video and 48 kHz stereo music, audio-only fallback enabled, loopback TLS, native Sapflow at `78d0aed48222683b307f68cde2b0b0da9e5f77bf` and a real stage player in muted Chrome on the M4. FFmpeg 8.1.2 and ffprobe independently checked the media. A repeat before the change missed every reading of source second 15 and the receiver came up 1.324 seconds short of the WAV.

Studio now asks the streaming encoder for a fresh keyframe after a quick reconnect. The first picture can cover up to 750 ms of queued music. The next picture returns to capture time. If the first pair cannot cover the queue within that budget, Studio retries with audio only. Sound keeps its original timing. At the later switch to audio only, the test player also allows the last available segment on the old tracks to play out.

| Generated interruption | Receiver shortfall including padding | Source seconds heard in order | Intervals over 200 ms between stereo readings |
| --- | ---: | ---: | --- |
| Cut at 15.00 s | 1 ms | 43 of 43 | 0.75 s during the later stall |
| Cut at 15.35 s | 1 ms | 43 of 43 | 0.60 s during the later stall |
| Cut at 15.70 s | 44 ms | 43 of 43 | None |
| Late first handshake | 12 ms | 49 of 49 | None |
| Four rejected reconnects | 33 ms | 49 of 49 | 6.65 s |
| Seven seconds offline, new playlist | 12 ms | 49 of 49 | 6.60 s |
| Seven seconds offline, retained playlist | 12 ms | 49 of 49 | 5.55 s |
| Seven seconds offline, then 512 kb/s | 33 ms | 49 of 49 | 6.65 s |

Each quick cut retained 19 of the expected 20 stereo readings at second 15. Video continued without operator intervention. The later 2.45-second uplink stall forced audio-only delivery. The fixture requested video restoration after nine seconds in audio only. In the late handshake test, the first retry connected after the opening picture budget had elapsed. The next retry delivered the music on its own.

Across the eight final runs the local WAV matched every generated sample in 25,932,800 stereo frames. All 34 receiver files had 48 kHz stereo AAC at 318.9 to 328.8 kb/s. Both pilots passed in 10,646 measured receiver windows. Chrome recorded five isolated single-pilot readings of 50 ms across the eight runs. Every measured source second had at least 19 stereo readings. These checks can miss brief skips, repetitions and channel losses. They cannot establish sample continuity in the browser. Playing the recovered music at normal speed can leave a listener behind the stage.

The Mac workspace passed 83 ordinary tests, four separate generated hardware encoder tests, the accelerated WAV rollover, formatting and Clippy with warnings denied. The independent stream and TLS checks passed, including stop, disconnect and rejection. The stream and video crates passed 43 tests each on emulated Linux and on Windows under Wine 10. The portable checks included requesting a keyframe between scheduled ones. Only the Mac ran the end-to-end audience checks.

The ignored `evidence/0.13.0-quick.local.preview/` folder holds hashes, verifier sources and logs. Use `verified-*.log` for the final measurements. No real cameras, microphones, mixers, public streams or deployed builds were used.

### Sapflow with fmp4-kit and earlier audio retries

17 December 2026. Private 0.13.0 development source on Apple silicon. Generated
720p30 picture and 48 kHz stereo only. The receiver and Studio's private
receiver used Sapflow `f76e970e5f3c81bc9187a9858094ecafb834d50d`, including
fmp4-kit `c49a8edb57e71c4b51c01cda921adfba00fb9ac3`. The separate receiver
had SHA-256 `c6cd9bf3df5b97f5b6b53a0b44437e08bbff43fb53089cfcaeaf95404e09eaf7`.
Stock FFmpeg and ffprobe 8.1.2 independently decoded Studio's output. The
standalone Sapflow mixed RTMP check also used them to generate its input.
That check retained 174 of 174 AAC packets at 44.1 kHz, 189 of 189 at
48 kHz and all 120 H.264 packets in each case. Packet hashes, decoded
audio hashes, contiguous timestamps and the served segment in the server
recording all passed.

The generated Studio publisher used SHA-256
`4beb5a3dbc651d53a49b52d95150b7d36074aef7ecd87a4ff0ac60a344c96795`.
In the same receiver and player setup the previous retry schedule
(`3894c6300399dcf1f3d05b1c7ba95943342157785963072202fd7c620748a650`)
gave a 6.60 s interval between successful stereo readings after four
rejected retries. With audio-only fallback on, three new runs measured
1.55, 1.60 and 1.65 s. The new test limit for this case is 3.5 s.
Rejecting a fixed number of attempts simulates a different failure from
an uplink that is unavailable for seven seconds.

| Loopback failure in the eight-run check | Longest interval over 200 ms at the initial cut |
| --- | --- |
| Quick cut at 15.00, 15.35 or 15.70 s | None |
| First handshake delayed 1.05 s | None |
| Four rejected attempts | 1.60 s |
| Seven seconds offline, receiver holds the playlist | 4.65 s |
| Seven seconds offline, new playlist | 6.60 s |
| Seven seconds offline, new playlist, 512 kb/s return | 7.10 s |

The separate 2.45 s read stall in the three short runs gave intervals of
0.65 s, 0.60 s and none over 200 ms. The muted Chrome worklet heard all
374 marked seconds in order with 18–21 stereo readings each. Eight isolated
50 ms readings detected one pilot. Playback can remain behind the stage.
This test used the direct receiver playlist. A downstream programme encoder
that requires a video track needs separate audio-only recovery testing.

Every one of the 25,932,800 WAV frames matched the generated stereo input.
The 34 receiver recordings contained 48 kHz stereo AAC at 318.9–328.8 kb/s.
All 10,645 receiver pilot windows passed. Total received duration per run
was 1–55 ms shorter than the WAV including codec padding. Under the separate
1.25 s RTMPS read pause the local and received video averaged 7.84 and
2.38 Mb/s and the audio averaged 320.9 and 321.3 kb/s.

Rust 1.94.1 passed formatting, 84 workspace tests, five opt-in tests and
Clippy with warnings denied. Private rehearsal, silent video, delivery,
refusal, stop, disconnection, TLS pressure and both certificate rejection
cases passed. A disposable ad-hoc signed Mac build passed signature
verification and included the embedded writer's MIT notice. No installation,
distribution, physical inputs or public stream were involved.

#### 0.13.0 source release check

On 17 December 2026 the M4 repeated the generated four-rejection test.
The longest gap between stereo readings was 1.55 seconds. All 49 marked
seconds arrived in order and the WAV matched all 3,457,600 frames.

The separate channel-loss test initially failed because an audience poll
also detected the test pattern's half-second pause at 10 seconds. Both
generators include it. The check now allows that extra reading only in
the pause and its short delivery window. It still requires all three
sustained losses in order and a final return to stereo. Three runs passed.
The independent WAV alarm reported exactly the three sustained losses.
The local check verified 240 channel windows and 566 consecutive AAC packets.

## 0.14.0 · Concert continuity preview

Generated sources on the M4, 20 December 2026. Studio changes based on
`0b4a944`, with the Studio client libraries pinned to `f76e970` and the
native Sapflow receiver built from the concert changes on `bcc1085`.
Run from this checkout. Use a local Sapflow release binary for `$SERVER`.

```sh
cargo test --release --locked --workspace -j4
cargo clippy --release --locked --workspace --all-targets -j4 -- -D warnings
cargo build --release --locked -p studio-video --example movie-check -j4
MOVIE=target/release/examples/movie-check
python3 -B scripts/check-camera-loss.py "$MOVIE"
python3 -B scripts/check-secondary.py "$MOVIE" "$SERVER"
python3 -B scripts/check-gig.py "$MOVIE" "$SERVER" 600 --retained
```

- The Mac release suite passed 160 tests with six ignored. The Linux
  arm64 container passed 161 with three ignored. Both passed strict Clippy.
- The generated camera stopped at the opening and during the performance
  in separate 12-second takes. Both yielded 576,000 stereo WAV frames.
  The MP4 and received stream contained the holding picture and restored
  video. The lower third appeared and cleared in both files. All three
  audio decodes had no interior quiet runs. This checks synthetic loss and
  encoding, with no camera driver, phone, USB controller or microphone.
- A refused primary and a disconnected primary each left 566 consecutive
  stereo AAC packets on a separate encrypted SRT path. The first 10 ms
  matched the WAV on both channels. The secondary contained 896 samples
  of codec padding. This used a loopback receiver.
- The ten-minute stress take used hardware encoding, CPU pressure, repeated
  uplink stalls, a seven-second blackout and a twelve-second reconnect
  allowance. It recorded 28,801,600 stereo WAV frames, eight recoveries,
  and seven receiver files. Both pilots passed the checked windows in
  each file. The aggregate receiver count was 28,794,880 AAC samples per
  channel, 140 ms shorter than the master including padding. Peak interval
  between new HLS segments was 7.29 s. The master remains the reference.
  This run preceded the opening-camera-loss fix and exercised an intact
  generated camera with busy encoders.
- A separate headless Chrome run using `check-audience.py` against direct
  Sapflow with `--retained` paused for 4.50 s during the blackout. Both
  tones returned, source seconds 10 through 58 played in order and video
  resumed. This does not measure the separate public programme delay modes.

### Before a venue trial

Check an actual mixer, two volumes, headphones, long thermal load and clock
drift. Pull a camera, switch to a second one and back, and unplug the USB
remote while armed. Verify title changes at the audience output, silence
during a private hold, restored picture and the final song on each drive.
Keep a separate recorder and test the real uplinks before relying on them.

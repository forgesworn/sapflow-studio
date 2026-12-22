# Record a gig in Studio

| Desk | What you can use |
| --- | --- |
| **Record audio…** | Independent 24-bit WAV and cues, including while connected to OBS. Use one input for channel selection, optional dry tracks, an audience mic and headphones. |
| **Video & stream…** | Use **Programme mix…** to choose what goes to the movie, stream and WAV. Add dry channels, a room mic, monitoring and a separate private pre-roll WAV. |
| **Test tone** | Generated stereo for checking levels, routing, pre-roll and saving. It leaves the microphone and speakers closed. |

On the video desk, **Keep preview** keeps the camera and buffered music active. Changing inputs clears private pre-roll. Prepared cards remain on that camera desk until you leave it. Applying a new programme mix also clears pre-roll, so check that you have saved the passages you need first.

Both desks offer **Back up WAV…** on another volume. Studio starts a new WAV part every 30 minutes. Check the actual mixer, drives and headphones before the show.

## Set up the independent recorder

1. Choose the input and **Check levels**. Under **Channel routing**, select the left and right channels by number, or choose **Off (Mono)** on the right. Play each side separately. Hover over the phase bar to see how much energy survives a mono mix. **Cancels** means check the wiring and listen in mono.
2. Choose either pre-roll or extra channels. Both start off.
   - **Pre-roll** keeps up to 15, 30 or 60 seconds of the selected mix in memory. Recording includes the displayed lead-in on both WAVs, potentially including talk while choosing the folder. Turn it **Off** to clear it. Changing the main channels clears the buffer and starts it again if enabled.
   - **Dry tracks & audience…** lets you choose up to four separate mono WAVs from the same device. For crowd sound, choose an **Audience mic** outside the main channels and set its level from −30 to −6 dB relative to the main input. Studio adds it to the main mix and its backup, scaling both contributions for headroom. To save the mic separately, select it in a dry slot too.
3. To cancel a change and keep the input running, choose **Keep pre-roll** or **Keep channels**. For extra channels, confirm and choose **Apply channels**. This clears pre-roll and stops monitoring. Check the channel levels. **Main only** removes the extras. Changing the main routing also resets them.
4. For headphones, turn down the hardware volume. Choose **Find headphones…**, select the output and confirm it feeds only headphones. Choose **Start monitoring at 3%** and adjust up to 25%. Device names cannot prove the physical wiring. Speakers can cause feedback.
5. Choose **Back up WAV…** if wanted, then **Record WAV…** and the main folder. Press **M** for cues. Use **Stop monitor** to silence headphones independently. Choose **Stop WAV… → Stop and save** and wait for all files.

During **STARTING**, the independent recorder keeps the meters and headphones running while it opens the WAVs. It can hold up to two seconds of new sound and the cues between those passages. Stop waits for the files to open and drain. If the drives take too long or the input disconnects, Studio reports an interruption. It saves the complete frames it can, up to the first gap. Check the ending of each WAV, including dry tracks.

## Set up video and stream audio

1. Choose a camera and one audio interface. Open **Programme mix…** in preview. Choose left and right by input number, or use **Dual mono** to feed one input to both sides. The stereo programme feeds the movie, stream, 24-bit master WAV and optional WAV backup. macOS uses 48 kHz and accepts up to 64 channels in the active device format. Linux and Windows keep the device rate. If the rate cannot stream, choose a supported rate before the show.
2. Optionally add an **Audience microphone** from a spare input on that interface. Set it between −30 and −6 dB relative to each main channel. Studio scales both contributions to leave headroom. Check the mix again using headphones. Select up to four **Dry channels** and give each slot an optional label (such as `Vocals` or `Room`), saved in mix profiles, touring bundles and `Channels.json`, to keep individual unblended inputs. Select the audience input here too if you need the mic on its own. If Studio flags clipping on an input, reduce its gain on the mixer. The programme can appear below full scale even when that input clips.
3. **Private pre-roll** starts off. Choose 15, 30 or 60 seconds to keep the recent stereo mix in memory, including any enabled audience mic. Check the consent boxes and choose **Apply mix**. Recording saves the available preview separately in `Pre-roll/Audio-001.wav` on the main drive only. This may include conversations while choosing a folder. Earlier audio never enters the movie, stream, master, backup, cues or dry files. Changing the mix or leaving preview clears the buffer.
4. Reopen **Programme mix…** to monitor the applied mix. Check the physical connection and use the headphone steps above. **Stop monitor** silences only the headphones. Apply any changes before starting a take. A mix change stops monitoring and resets the soundcheck. The mix locks for the take. A new preview starts with the first pair or a single mono input, with extra inputs, pre-roll and monitoring off.
5. Run **Rehearse stream…** and listen to the result before going live. If a local video error appears, check the WAV and stream indicators separately. Sound can continue even after the local picture stops. Use **Stop recording…** when the performance ends.

## Recall a checked programme mix

In camera setup, **Save venue…** remembers the mode and the two device names. **Open venue…** selects those inputs for you to check. It leaves preview closed.

1. Start preview on the actual camera and mixer. Apply and check the mix. Reopen **Programme mix… → Save applied mix…** and choose a new filename such as `show.mix.json`. The separate file records device names, input count, sample rate, channel numbers, audience level and private pre-roll duration. It contains no sound, stream settings, folders or headphone choice.
2. At the next visit, start preview with the same devices. Choose **Programme mix… → Load mix…**. This replaces your draft only. Duplicate or missing devices, a different input count or a different sample rate prevent recall. The test pattern cannot load or save hardware mixes.
3. Read **Check draft** against the physical patch. Check each side, the audience channel and gain sent to viewers, the dry channels and the private pre-roll duration. Device names cannot verify the wiring. **Cancel** keeps the current mix and any buffered sound.
4. To change the mix, tick the review boxes and choose **Apply mix**. Applying stops monitoring and clears any previous private pre-roll. If you enabled pre-roll, the new preview starts buffering now. Check levels, reselect headphones if needed and rehearse again.

## Prepare a programme card

1. From camera preview, choose **Programme cards…**, select A, B or C and enter a headline and optional second line. Select a colour and choose **Prepare preview**. Check the spelling and layout. Editing any text or colour requires a new preview.
2. During a take, choose **Cut to card A** or another prepared slot. This changes the next programme pictures in the recording and stream. On Mac it clears any lower-third title. The centre picture still shows the camera so you can check the next shot. **Sound stays live**, including an enabled audience mic.
3. Choose another prepared card or **Cut to camera**. Wait for a fresh camera picture before returning. Check the receiving player separately, especially after a connection or camera problem.

Cards stay in memory for further takes on this desk. Returning to the rehearsal desk discards them. Every take starts on camera. These cards have no connection to OBS or saved rehearsal scenes.

## Check the result

- Open **LUFS** during audio recording or read the WAV figures on the camera desk. **M** covers 400 ms, **S** three seconds and **I** the gated take. **Max** estimates true peak in dBTP using fourfold interpolation. **Check mono** flags sustained cancellation. These readings can lag behind live sound and cannot confirm audience playback.
- If **Check for DC offset** appears on the camera desk, one channel has stayed high and almost constant for a second. Listen on headphones and check the interface. A stuck input can show high peaks while carrying no music. Held peaks still include the offset.
- The phase meter checks how much sound survives averaging left and right. The strongest cancellation warning means the mix loses about 6 dB or more in mono. A quiet inverted channel can have a correlation of −1 without making the whole mix disappear. Listen in mono for instruments that drop out even when the overall reading looks healthy.
- The WAV meter uses the same rounded 24-bit samples as the file. Studio adds no dither, gain correction or limiting at that conversion. Integrated loudness uses 0.01 LU bins. These are estimates for the desk. A peak between samples can exceed 0 dBTP even if the sample meters stayed below clipping.
- **Dry tracks stay on the main drive only.** Each `Dry channel NN` folder contains numbered WAV parts. Check `Channels.json` for the selected inputs and frame counts. With programme pre-roll and extra channels together, `private_pre_roll` records the separate preview length and whether the file completed. A failed dry track ends early and never resumes across a gap. Each dry writer can buffer up to two seconds of live input. The independent recorder also allows the first two seconds held while the files open. After an input fault it drains the available contiguous ending before closing. Callbacks shorter than 32 frames can reach its block limit sooner. Low space, a failed main WAV or a one-second main WAV backlog stops the dry tracks and can interrupt a private pre-roll save. An interrupted track can still contain usable audio.
- If a dry entry has `complete: false`, check `stop_reason` and both counts. `accepted_frames` reached the writer queue. `frames` counts the sound the writer reported saving. Verify the parts on disk before using either count for a repair. For `master_backlog` or `master_low_space`, check the main WAV and spare separately. For `input_interrupted`, compare the last clean sample with the main recording. Keep all originals.
- Choose **Export chapters…** after stopping a take containing `Cues.jsonl` to write Podcasting 2.0 JSON (`Chapters.json`), YouTube timestamps (`Chapters-YouTube.txt`), Reaper markers (`Markers-Reaper.csv`), Audacity labels (`Markers-Audacity.txt`), and brand-new WAV (`cue ` / `LIST adtl`), MP4/MOV (`chpl`) and MKV (`Chapters`) files into a fresh folder.
- Use **Test card speed** in Gig check before recording 4K or ProRes onto an SD card: a temporary 64 MB probe measures sustained MB/s and classifies `V30` / `V60` / `V90` headroom against the combined video + WAV + stem bitrate, while combined free-space checks shed local video/mirror first if space tightens.
- Monitoring requires a recognised stereo headphone output at the input rate. On Linux, PipeWire-safe headphone output or a direct ALSA `hw:` endpoint is supported without blocking the UI thread on device disconnect. Separate device clocks can run at slightly different speeds. Studio adjusts headphone playback by up to 0.05% to keep the buffer steady. The WAV, movie and stream keep their original sound and timing.
- The audio desk starts monitoring after roughly 31 to 80 ms of queued sound, rounded up to a whole input block. The video desk allows up to 105 ms before rounding for inputs delivering 31.25 to 50 ms at a time. At 1,600 frames per block and 48 kHz it waits for four blocks (133 ms of sound) so a slow picture need not interrupt monitoring. This extra reserve affects headphones only. Hardware and wireless delay add to that. Very large buffers or a stall can still cause a brief silence while it refills. A stale stream, route change, disconnect, a single input callback of 150 ms or more, or overflow of the 220 ms queue stops monitoring. Check the physical output and delay before relying on it.

## If a drive fails

1. Check the main WAV and backup separately. Studio keeps sending new sound to the working writer. Each drive can queue up to 30 seconds of WAV audio. A writer that runs out of buffer drains the accepted audio if the drive recovers, then stops. It never resumes across a gap.
2. Keep Studio open and leave both drives connected through **Stop and save**. Check each result. Keep both folders, including any parts marked incomplete.
3. For an interrupted part, use **Recover WAV…** on the audio desk. Choose the stopped file, then save to a new filename on a drive with free space. Recovery copies whole frames that reached the file, including those beyond an outdated duration. Listen to the ending. Recovery cannot restore sound that stayed in memory.
4. If the other recording ran longer, [compare the recovered part with its simultaneous backup](REPAIR.md). Check the selected audio for private material before sharing it.

## Check the master clock

After **Stop and save**, keep `Clock-check.jsonl` with the numbered WAVs
from each video take across Mac, Linux and Windows. On Mac the input clock
is measured at 48,000 stereo frames per second (or the active input rate on
Linux/Windows). Each frame holds one sample for each channel.
The programme clock advances by the number of frames delivered by the
mixer. A jump in the driver's clock cannot cause Studio to replay or
discard a block to make the timestamps fit.

1. Compare `total_frames` on the last line with the sum of the WAV part
   lengths in frames. Compare both drives. A missing finish line, missing
   part, write failure or count mismatch needs investigation. Keep the
   unmodified files and use [WAV recovery](REPAIR.md) on working copies.
2. Check `quality`, `clean_close`, `actual_frames` and `events_dropped`.
   For an uninterrupted take expect `clean`, true, the complete captured
   count and zero dropped events. The clock report describes blocks
   accepted by the writer. Independently decode the files before relying
   on them. The report cannot detect a mixer sending silence on time.
3. For each event, locate `wav_frame` across the numbered parts. A positive
   `delta_frames` means the device clock advanced farther than the block
   count. A negative value means overlap. Either can be a driver clock
   error. Compare the music around the event with an independent source.
   Never add silence or remove a passage solely from this number.
4. `invalid_pts` opens a run with unknown input timing. `pts_resumed`
   records the length of the run and the first new clock observation.
   Check the whole interval. An `opening_pad` records leading alignment
   silence separately from captured frames. A late start cannot recover
   an earlier note. Review it even when the rest is clean.
5. A timing warning also covers an unavailable, stalled or overflowing
   clock writer. If the report lacks detail, mark the extent unknown.
   Check the waveform, independent recording and visible sync cues.
   Keep replay approval on hold until the uncertainty is resolved.

The private preview and dry channels have separate files. Never include
the take directory in a public upload. A programme mix can still contain
a room mic or private conversation. Listen to every proposed public cut.

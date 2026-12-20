# Record a gig in Studio

| Desk | What you can use |
| --- | --- |
| **Record audio…** | Independent 24-bit WAV and cues, including while connected to OBS. Use one input for channel selection, optional dry tracks, an audience mic and headphones. |
| **Video & stream…** | A separate WAV when sound is enabled, with its own camera and stream controls. The extra channels, headphone output and pre-roll below belong to **Record audio…** only. |
| **Test tone** | Generated stereo for checking levels, routing, pre-roll and saving. It leaves the microphone and speakers closed. |

Both desks offer **Back up WAV…** on another volume. Studio starts a new WAV part every 30 minutes. Check the actual mixer, drives and headphones before the show.

## Set up the independent recorder

1. Choose the input and **Check levels**. Under **Channel routing**, select the left and right channels by number, or choose **Off (Mono)** on the right. Play each side separately. Hover over the phase bar to see how much energy survives a mono mix. **Cancels** means check the wiring and listen in mono.
2. Choose either pre-roll or extra channels. Both start off.
   - **Pre-roll** keeps up to 15, 30 or 60 seconds of the selected mix in memory. Recording includes the displayed lead-in on both WAVs, potentially including talk while choosing the folder. Turn it **Off** to clear it. Changing the main channels clears the buffer and starts it again if enabled.
   - **Dry tracks & audience…** lets you choose up to four separate mono WAVs from the same device. For crowd sound, choose an **Audience mic** outside the main channels and set its level from −30 to −6 dB relative to the main input. Studio adds it to the main mix and its backup, scaling both contributions for headroom. To save the mic separately, select it in a dry slot too.
3. For extra channels, confirm and choose **Apply channels**. This clears pre-roll and stops monitoring. Check the channel levels. **Main only** removes the extras. Changing the main routing also resets them.
4. For headphones, turn down the hardware volume. Choose **Find headphones…**, select the output and confirm it feeds only headphones. Choose **Start monitoring at 3%** and adjust up to 25%. Device names cannot prove the physical wiring. Speakers can cause feedback.
5. Choose **Back up WAV…** if wanted, then **Record WAV…** and the main folder. Press **M** for cues. Use **Stop monitor** to silence headphones independently. Choose **Stop WAV… → Stop and save** and wait for all files.

## Check the result

- Open **LUFS** during audio recording or read the WAV figures on the camera desk. **M** covers 400 ms, **S** three seconds and **I** the gated take. **Max** estimates true peak in dBTP using fourfold interpolation. **Check mono** flags sustained cancellation. These readings can lag behind live sound and cannot confirm audience playback.
- **Dry tracks stay on the main drive only.** Each `Dry channel NN` folder contains numbered WAV parts. Check `Channels.json` for the mix and individual frame counts. A failed dry track ends early and never resumes across a gap. Each queue holds up to two seconds or 256 blocks. Low space or a one-second main WAV backlog stops all dry tracks to protect the mix.
- Monitoring requires a recognised stereo headphone output at the input rate. Some devices will be absent. Linux requires a direct ALSA hardware endpoint. A stale stream, route change, disconnect or full monitor queue stops monitoring. Verify the physical output and delay before relying on it.
- Keep both take folders. For interrupted WAVs use **Recover WAV…** first, then [compare the stopped part with its simultaneous backup](REPAIR.md).

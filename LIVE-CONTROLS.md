# Live picture and sound checks

**A card hides the camera. Sound stays live.** A title, a camera change and
**Stop monitor** also leave the programme sound running. Before an interval,
close any private microphones at the mixer and check the feed on another
player. A room mic in the programme can carry conversations.

## Which feed am I checking?

| What you see or hear | What it tells you | What to check separately |
|---|---|---|
| Camera preview | The current camera shot, even with a title or card selected | Recorded and outgoing pictures |
| Headphones | The selected input mix on this laptop | Saved files, stream sound and delay |
| **24-bit WAV** clock | How far the WAV writer has progressed | Each drive's final result and the end of the performance |
| **Received** after a private rehearsal | The local receiver saved a stream copy | Public playback |
| **Sending** or **SRT audio · receiver acknowledged** | Progress on one transport | Which source the public player is using |
| **Source return** or **Public programme** | A sample of sound from the selected playlist | Event identity, short dropouts, sync and picture |
| OBS Programme still | A recent image of the current OBS scene | Live motion, transitions and audio in OBS |

## Before sending

**Send and record** can be available with **No audio**, a generated pattern
or an untested destination. Scroll through **Gig check**. Read back the event,
camera, mixer, programme channels, audience mic and both drives to a second
operator where possible. A private rehearsal uses a receiver on this laptop.

Use **Recheck drives** after a minute and **Test card speed** to qualify removable media against sustained archive bitrate (`V30` / `V60` / `V90`). At 48 kHz allow 1.04 GB per hour for the stereo WAV on each drive and 0.52 GB per hour for each dry channel on the main drive, plus space for 4K/HD/ProRes video parts (`<= 3.5 GiB` each), private pre-roll and any received stream. Only the main folder holds dry channels and pre-roll. Keep that folder private when preparing a replay.

## Shortcuts and USB MIDI control

When no text box is focused during an active camera take:
- **M** adds a numbered or named cue mark.
- **H** toggles headphone mute without disturbing live recording or unconsented outputs.
- **1**, **2**, **3** cut outgoing video to prepared interval cards A, B or C.
- **0** returns cleanly to camera.

With **USB MIDI remote…** armed on Mac, Linux or Windows (class-compliant USB MIDI, Channel 1 notes 60 to 68 or CCs 20 to 28 at values >= 64):
- `60` / CC `20`: Mark cue
- `61` / CC `21`: Numbered Set
- `62` / CC `22`: Numbered Song
- `63` / CC `23`: Restore video (when explicitly ticked)
- `64` / CC `24`: Toggle headphone mute
- `65`–`67` / CC `25`–`27`: Cut to interval cards A–C
- `68` / CC `28`: Return to camera

## Rehearse the changes

1. Choose **Video & stream… → Test pattern**, select your **Video format** (`720p` to `4K UHD` / `DCI 4K`), **Stream preset** (**Pub / 4G**, **Venue / Fibre**, **Stadium / Master**), and **Start preview** for a private picture run. Optionally check **Calibrate A/V sync** and adjust the pre-take **A/V sync offset** (`-500` to `+500 ms`). Open **Programme cards…** and prepare an interval card. Use **Prepare preview** again after every edit. Check the spelling and line lengths at the size your audience will see.
2. Use **Gig check… → Rehearse privately** and a new local folder. **Send and record** can make even a test pattern public.
3. During the take, open **Take cues → Programme title…** (on Mac, Linux or Windows). Enter the artist and optional second line. Tick **Fade title in over 200 ms** before **Show title** for a gentle entrance. Leave it clear for an immediate cut. Edits take effect with **Update title**. The fade applies to the new title only. **Hide title** always clears it at the next picture.
4. Choose **Programme cards… → Cut to card A** (or press **1**). The camera preview remains visible to you, and any active lower-third title clears cleanly. Use **Cut to camera** (or press **0**) once a fresh shot is available. Show the title again deliberately if needed. Press **M** outside text fields to mark an act separately.
5. Stop and save. Play both the local movie (`Video-001.mp4` / `.mov` / `.mkv`) and `Stream.mp4`. Check the title entrance and removal, card text, SMPTE timecode track and return to camera. Listen through the changes. Compare the WAV with the movie and a visible clap during a second rehearsal with the **actual** mixer, camera and drives.

The test pattern uses generated tones and disables local headphone monitoring.
It leaves venue wiring untested. A new preview resets channel choices,
monitoring, private pre-roll, backup selection and live titles. Check the
settings again before going live. A previous result can disappear when
you change routing, add extra inputs or encounter a warning. Even a
successful **Last rehearsal** cannot verify the current setup.
Prepared cards stay on the camera desk between takes. A venue file remembers
only mode and device names. To reuse checked routing, save a separate mix
from **Programme mix… → Save applied mix…** in preview (or **Export bundle…**
for venue names, mix routing/dry stem names and prepared card drafts together,
always omitting keys, passphrases and folders). At the next visit,
**Load mix…** or **Import bundle…** fills drafts only and never starts hardware
or cuts a card on air. Read back the audience feed, dry channels
and private pre-roll before **Apply mix**. Follow the
[mix recall checks](AUDIO-DESK.md#recall-a-checked-programme-mix) and
rehearse with the actual wiring.

## Read the live title indicator

| Indicator | Operator action |
|---|---|
| **Waiting for the next picture** | Wait for an eligible picture. |
| **Local picture · Fading in** | The fade uses picture timestamps. Skipped frames may make it look less smooth. |
| **Local picture · Title applied** | The title was blended locally. Check the recording and audience return. |
| **Local picture · Title skipped** | The camera picture passed through without the overlay. Check the return and hide the title if necessary. It can reappear when resources recover. |
| **No recent picture to confirm title** | No new result for a second. Check camera, encoder and stream status. |
| **Title no longer active** | Check the selected picture before showing it again. |

**Switch camera** requires an actual camera and sound input across Mac, Linux and Windows. A switch attempts an overlap and may briefly show a holding picture if a driver cannot run two devices concurrently. Wait for confirmation of the new shot or the return to the previous camera. If the picture stops, check whether the WAV clock still advances.
Studio's local rehearsal scenes and their **Fade** button do not control a
camera take. An OBS switch needs separate confirmation.

## If the headphones fall silent

- Check the input meters and the WAV clock first. If both advance, avoid
  restarting a healthy take just to restore listening.
- Turn the physical volume down. In preview use **Programme mix…** or the
  independent **Record audio…** desk. During a take use **Headphones…** or
  **Retry headphones…**. Select a recognised stereo output, confirm its actual
  connection, then **Start monitoring at 3%**. The percentage button changes
  only headphone volume. **Stop monitor** leaves the take running.
- An empty list can mean an ambiguous device name, an unsupported route or an output whose default format differs from the input rate. On Linux, PipeWire-safe headphone output or a direct ALSA `hw:` endpoint is supported cleanly, with device teardown kept off the UI thread. Use a checked mixer headphone feed if Studio cannot identify a safe output. Never route the return to venue speakers.
- Tap **H** (when no text field is focused) or **Stop monitor** / mute in the Headphones popover to toggle headphone mute cleanly while leaving live recording running.
- If a numbered input clips before mixing, turn down that input at the mixer.
  A lower programme meter can hide clipping at the source. If one side
  disappears in mono, check polarity and routing. Mark the incident for review.

See [mix and private files](AUDIO-DESK.md), [secondary audio](SECONDARY.md)
and [repairing a WAV copy](REPAIR.md). Keep the original take and backup
together until every output has been checked.

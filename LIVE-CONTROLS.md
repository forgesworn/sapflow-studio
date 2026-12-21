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

Use **Recheck drives** after a minute. A small successful write cannot predict
how a drive will behave for a whole set. At 48 kHz allow 1.04 GB per hour
for the stereo WAV on each drive and 0.52 GB per hour for each dry channel
on the main drive. Leave extra space for video, private pre-roll and any
received stream. Only the main folder holds dry channels and pre-roll.
Keep that folder private when preparing a replay.

## Rehearse the changes

1. Choose **Video & stream… → Test pattern → Start preview** for a private
   picture run. Open **Programme cards…** and prepare an interval card. Use
   **Prepare preview** again after every edit. Check the spelling and line
   lengths at the size your audience will see.
2. Use **Gig check… → Rehearse privately** and a new local folder. **Send and
   record** can make even a test pattern public.
3. On Mac, during the take, open **Take cues → Programme title…**. Enter the
   artist and optional second line. Tick **Fade title in over 200 ms** before
   **Show title** for a gentle entrance. Leave it clear for an immediate cut.
   Edits take effect with **Update title**. The fade applies to the new title
   only. **Hide title** always clears it at the next picture.
4. Choose **Programme cards… → Cut to card A**. The camera preview remains
   visible to you. On Mac the title clears. Use **Cut to camera** once a
   fresh shot is available. Show the title again deliberately if needed.
   Press **M** outside text fields to mark an act separately.
5. Stop and save. Play both the local movie and `Stream.mp4`. Check the
   title entrance and removal, card text and return to camera. Listen through
   the changes. Compare the WAV with the movie and a visible clap during a
   second rehearsal with the **actual** mixer, camera and drives.

The test pattern uses generated tones and disables local headphone monitoring.
It leaves venue wiring untested. A new preview resets channel choices,
monitoring, private pre-roll, backup selection and Mac titles. Check the
settings again before going live. A previous result can disappear when
you change routing, add extra inputs or encounter a warning. Even a
successful **Last rehearsal** cannot verify the current setup.
Prepared cards stay on the camera desk between takes. A venue file remembers
only mode and device names. To reuse checked routing, save a separate mix
from **Programme mix… → Save applied mix…** in preview. At the next visit,
**Load mix…** fills the draft only. Read back the audience feed, dry channels
and private pre-roll before **Apply mix**. Follow the
[mix recall checks](AUDIO-DESK.md#recall-a-checked-programme-mix) and
rehearse with the actual wiring. Neither file includes an interval card.

## Read the Mac title indicator

| Indicator | Operator action |
|---|---|
| **Waiting for the next picture** | Wait for an eligible picture. |
| **Local picture · Fading in** | The fade uses picture timestamps. Skipped frames may make it look less smooth. |
| **Local picture · Title applied** | The title was blended locally. Check the recording and audience return. |
| **Local picture · Title skipped** | The camera picture passed through without the overlay. Check the return and hide the title if necessary. It can reappear when resources recover. |
| **No recent picture to confirm title** | No new result for a second. Check camera, encoder and stream status. |
| **Title no longer active** | Check the selected picture before showing it again. |

On Mac, **Switch camera** requires an actual camera and sound input. A switch
may briefly show a holding picture. Wait for confirmation of the new shot or
the return to the previous camera. On Linux and Windows, use prepared cards
for cuts. If the picture stops, check whether the WAV clock still advances.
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
- An empty list can mean an ambiguous device name, an unsupported route or an
  output whose default format differs from the input rate. On Linux a direct
  ALSA headphone endpoint is required. Use a checked mixer headphone feed if
  Studio cannot identify a safe output. Never route the return to venue speakers.
- If a numbered input clips before mixing, turn down that input at the mixer.
  A lower programme meter can hide clipping at the source. If one side
  disappears in mono, check polarity and routing. Mark the incident for review.

See [mix and private files](AUDIO-DESK.md), [secondary audio](SECONDARY.md)
and [repairing a WAV copy](REPAIR.md). Keep the original take and backup
together until every output has been checked.

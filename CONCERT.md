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

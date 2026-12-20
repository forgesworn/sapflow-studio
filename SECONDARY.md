# Send a second feed of the mix

Studio can send the same stereo AAC audio to a separate SRT receiver while
the main RTMP or RTMPS stream runs. Each connection has its own queue. If
the main connection fails, the second feed can continue while Studio is
still encoding sound. A standalone receiver needs an operator to select the second
feed. V4V can switch automatically when the organiser has armed a matching
backup for the live act and its readiness checks pass. Check that the
**public player** stays audible in a private rehearsal with the primary
disconnected. A transport acknowledgement cannot verify this. Rehearse a
manual switch, a private hold and the return to air too.

## Try it on this computer

1. Start a local Sapflow server in a terminal. With the release binary built,
   run this from the Sapflow checkout on macOS or Linux. The example accepts
   local publishers and keeps all three listeners on this computer.

   ```sh
   env -i PATH="$PATH" SAPFLOW_OPEN_PUBLISH=1 \
     SAPFLOW_HTTP_ADDR=127.0.0.1:8888 SAPFLOW_RTMP_ADDR=127.0.0.1:1935 \
     SAPFLOW_SRT_ADDR=127.0.0.1:8890 target/release/sapflow
   ```

2. In **Video & stream…**, select **Test pattern** or a camera with sound.
   Start preview and choose **Stream to server…**. For the main stream use
   **Local RTMP**, port `1935` and stream key `event-main`.
3. Enable the secondary SRT feed. Enter `127.0.0.1:8890` for the receiver
   and `live/event-backup` for its path. Leave the passphrase blank for this
   loopback test. Choose a folder and use **Send and record**.
4. After several seconds, open
   `http://127.0.0.1:8888/live/event-backup/index.m3u8` in an HLS player.
   Listen for sound without a picture. Check the main stream separately at
   `http://127.0.0.1:8888/live/event-main/index.m3u8`.
5. **Stop sending only** stops both network feeds, including a secondary
   feed still running after a main stream failure. **Stop and save** ends
   the take. Wait for saving to finish, then stop the local server with Ctrl+C.

## Before a show

- Use a receiver that accepts audio-only MPEG-TS over SRT. Enter an IP
  address and UDP port, with brackets around an IPv6 address. For any
  destination outside loopback, configure a matching SRT passphrase of
  10 to 79 bytes and AES-128 on the receiver.
- Choose a separate stage path. The SRT stream ID `publish:live/event-backup`
  travels in clear text. Keep keys and passwords out of the path. The
  receiver must allow publication without credentials in that ID. Keep
  the open-publish example on loopback.
- Studio asks for a 1.2 second SRT recovery window. Start both feeds
  before the opening note. A receiver can request a longer window.
  Only the second feed incurs this delay. Confirm that the correct
  receiver is playing before arming automatic switching.
- A transport acknowledgement can arrive before the first audible
  packet. Even a normal stop can hide a receiver that gave up on an
  earlier packet. Check the receiver's drop count, its recording status
  and the audience return. If Studio's queue fills, it stops that feed
  and reports the failure. At a normal stop Studio allows 5.45 seconds
  for the usual connection, up to 14 seconds with a longer negotiated
  window. Keep Studio open until it finishes.
- Both streams share the mixer, encoder and computer, and can share an
  uplink. Rehearse with both running and keep an independent recorder for
  the performance.

## Stopping safely

Use **Stop and save** at the end of a performance. Even a short take can
end during connection setup. Studio lets an accepted audio block finish
its bounded handshake and drain. An unanswered receiver with queued
music reports a failure. **Stop sending only** is an immediate operator
cancellation and can leave the remote copy short.

Check the saved spare independently. Losing the very last datagram can
leave no later packet to reveal a hole at the receiver. Studio waits for
acknowledgement and allows time for delivery. A different sender can
close sooner. Compare the receiver recording with the WAV, including the
last note, before using it for repair.

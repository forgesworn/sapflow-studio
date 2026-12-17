// Created in a disposable headless browser. The graph has a silent output.
const records = [];
const log = (...values) => records.push([Math.round(performance.timeOrigin + performance.now()), ...values]);
addEventListener("error", e => log("error", e.message));
addEventListener("unhandledrejection", e => log("rejection", String(e.reason)));
setInterval(() => {
  if (records.length) fetch("/reading", { method: "POST", body: JSON.stringify(records.splice(0)) });
}, 200);

const player = document.createElement("script");
player.src = "/player.js";
await new Promise((resolve, reject) => {
  player.onload = resolve;
  player.onerror = () => reject(new Error("Cannot load the player bundle"));
  document.head.appendChild(player);
});
const root = document.getElementById("player");
const url = location.origin + "/live/event-studio/index.m3u8";
const sound = new AudioContext({sampleRate: 48000});
await sound.audioWorklet.addModule("/meter.js");
await sound.resume();
const observed = new WeakSet();
let current;
function inspect() {
  const video = root.querySelector("video");
  if (!video || observed.has(video)) return;
  observed.add(video);
  current = video;
  let frames = 0;
  function count() {
    frames++;
    if (current === video) video.requestVideoFrameCallback(count);
  }
  video.requestVideoFrameCallback(count);
  for (const name of ["playing", "pause", "waiting", "stalled", "ended", "error"]) {
    video.addEventListener(name, () => log(name, video.currentTime.toFixed(2), video.error?.code || 0));
  }
  const meter = new AudioWorkletNode(sound, "pilot-meter");
  meter.port.onmessage = ({data}) => {
    if (current === video) log("pcm", data[0], frames, data[1]);
  };
  sound.createMediaElementSource(video).connect(meter).connect(sound.destination);
  log("attached", sound.state);
}
new MutationObserver(inspect).observe(root, {childList: true, subtree: true});
if (typeof window.mountPlayer === "function") {
  window.mountPlayer(root, url);
} else if (typeof window.Hls === "function") {
  const video = document.createElement("video");
  root.appendChild(video);
  const hls = new window.Hls({lowLatencyMode: true});
  hls.on(window.Hls.Events.ERROR, (_, err) => log("hls", err.details, err.fatal));
  hls.on(window.Hls.Events.MANIFEST_PARSED, () => video.play());
  hls.loadSource(url);
  hls.attachMedia(video);
} else {
  throw new Error("Player must expose mountPlayer or Hls");
}
inspect();

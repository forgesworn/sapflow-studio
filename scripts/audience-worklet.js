// Measure only the generated player's output. Nothing is copied to the speakers.
class PilotMeter extends AudioWorkletProcessor {
  constructor() {
    super();
    this.size = sampleRate / 20;
    this.phase = 0;
    this.basis = [440, 880].map(hz => {
      const angle = 2 * Math.PI * hz / sampleRate;
      return [Math.sin, Math.cos].map(f => Float32Array.from({length: this.size}, (_, i) => f(angle * i)));
    });
    // Goertzel bins identify which second of the source was actually
    // played. The two stereo pilots alone cannot detect a jump to live.
    this.bins = Float64Array.from({length: 80}, (_, i) => 2 * Math.cos(2 * Math.PI * (1400 + 40 * i) / sampleRate));
    this.a = new Float64Array(this.bins.length);
    this.b = new Float64Array(this.bins.length);
    this.sums = new Float64Array(8);
  }
  process([channels], outputs) {
    for (let i = 0; i < outputs[0][0].length; i++) {
      for (let side = 0; side < 2; side++) {
        const sample = channels[side]?.[i] ?? 0;
        for (let f = 0; f < 2; f++) {
          const offset = 4 * side + 2 * f;
          this.sums[offset] += sample * this.basis[f][0][this.phase];
          this.sums[offset + 1] += sample * this.basis[f][1][this.phase];
        }
      }
      const input = channels[0]?.[i] ?? 0;
      for (let k = 0; k < this.bins.length; k++) {
        const next = input + this.bins[k] * this.a[k] - this.b[k];
        this.b[k] = this.a[k];
        this.a[k] = next;
      }
      if (++this.phase === this.size) {
        const amplitude = n => Math.hypot(this.sums[n], this.sums[n + 1]) * 2 / this.size;
        const left = amplitude(0), right = amplitude(6);
        const okL = left >= .012 && left >= 1.5 * amplitude(2);
        const okR = right >= .012 && right >= 1.5 * amplitude(4);
        let best = (.02 * this.size / 2) ** 2, marker = -1;
        for (let k = 0; k < this.bins.length; k++) {
          const a = this.a[k], b = this.b[k];
          const power = a * a + b * b - this.bins[k] * a * b;
          if (power > best) { best = power; marker = k; }
        }
        this.a.fill(0);
        this.b.fill(0);
        this.port.postMessage([(okL ? 1 : 0) | (okR ? 2 : 0), marker]);
        this.sums.fill(0);
        this.phase = 0;
      }
    }
    return true;
  }
}
registerProcessor("pilot-meter", PilotMeter);

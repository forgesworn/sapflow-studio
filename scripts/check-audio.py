"""Interrupt only our generated tone process. Never open a microphone."""
import json
from pathlib import Path
import selectors
import subprocess
import sys
import tempfile
import wave


def verify(path):
    with wave.open(str(path), "rb") as wav:
        assert (wav.getnchannels(), wav.getsampwidth(), wav.getframerate()) == (2,3,48000)
        frames = wav.getnframes()
        assert path.stat().st_size == 60 + frames*6
        assert len(wav.readframes(frames)) == frames*6
        wav.rewind()
        pcm = wav.readframes(48000)
        for start, hz, peak in [(0,440,0.25),(3,880,0.125)]:
            samples = [int.from_bytes(pcm[i:i+3], "little", signed=True) / 8388608.
                       for i in range(start,len(pcm),6)]
            assert abs(max(samples)-peak)<0.0001
            assert abs(sum(a<0<=b for a,b in zip(samples,samples[1:]))-hz)<=1
    print(f"Verified {frames} frames, 24-bit stereo at 48 kHz, 440 and 880 Hz")
    return frames


def interruption(check):
    with tempfile.TemporaryDirectory(prefix="studio-audio-") as tmp:
        root = Path(tmp)
        with subprocess.Popen([check,"--interrupt-tone",tmp], stdout=subprocess.PIPE) as proc:
            try:
                with selectors.DefaultSelector() as ready:
                    ready.register(proc.stdout,selectors.EVENT_READ)
                    assert ready.select(timeout=12), "Fixture did not start"
                    assert proc.stdout.readline().strip() == b"READY"
            finally:
                proc.kill()
                proc.wait(timeout=5)
        [wav] = root.glob("Test tone */Audio-001.wav")
        log = [json.loads(line) for line in (wav.parent/"Cues.jsonl").read_text().splitlines()]
        assert [x["event"] for x in log] == ["start","cue"]
        original = wav.read_bytes()
        out = root/"Recovered.wav"
        subprocess.run([check,"--recover",str(wav),str(out)],check=True,timeout=10)
        frames = verify(out)
        assert wav.read_bytes()==original
        assert out.read_bytes()[60:]==original[60:60+frames*6]
        assert frames == (len(original)-60)//6
        with wave.open(str(wav),"rb") as file:
            before = file.getnframes()
            assert 48000 <= before < frames
            print(f"Recovered {frames-before} extra frames after forced exit. Original unchanged.")


if __name__ == "__main__":
    interruption(str(Path(sys.argv[1]).resolve()))

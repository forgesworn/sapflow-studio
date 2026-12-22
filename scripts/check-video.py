"""Check native Studio output with external decoders. Uses synthetic inputs only."""
import array
import json
import math
from pathlib import Path
from operator import mul
import runpy
import selectors
import subprocess
import sys
import tempfile


quiet_runs = runpy.run_path(str(Path(__file__).with_name("check-pilots.py")))["quiet_runs"]


def decode(*args):
    return subprocess.check_output(args,timeout=25)


def check(root, interrupted=False, silent=False, skipped=()):
    [directory] = root.glob("Video test *")
    default_movie = directory / ("Video-001.mp4" if (directory / "Video-001.mp4").exists() else "Video.mp4")
    path = str(root / "Recovered.mp4" if interrupted else default_movie)
    [cue] = [json.loads(line) for line in (directory / "Cues.jsonl").read_text().splitlines()]
    assert cue["title"]=="Test cue" and 1200<=cue["movie_ms"]<=2000, cue
    # This fixture delivers one 1600-sample audio block and one picture
    # per tick. The async VideoToolbox callback can still be in flight.
    assert 0 <= cue["video_pending"] <= 16 and cue["frames_written"] > 0, cue
    if silent:
        slot = cue["frames_written"] - 1
        assert "master_frame" not in cue and "sample_rate" not in cue
    else:
        slot = cue["frames_written"] + cue["video_pending"] - 1
        assert cue["sample_rate"] == 48000 and cue["master_frame"] == slot * 1600, cue
    assert abs(slot/30 - cue["movie_ms"]/1000)<.001, cue
    count = measure(path, "Interrupted prefix" if interrupted else "Finished MP4",
                   60 if interrupted else 165, silent, cue["movie_ms"], skipped=skipped)

    assert count > slot and slot not in skipped, (slot, count)
    if silent:
        assert not list(directory.glob("*.wav"))
    else:
        [master] = directory.glob("Audio-*.wav")
        with master.open("rb") as f:
            header = f.read(60)
        assert header[36:40] == b"JUNK" and header[44:52] == b"SFPCM001"
        assert int.from_bytes(header[24:28], "little") == 48000
        assert int.from_bytes(header[34:36], "little") == 24
        assert int.from_bytes(header[22:24], "little") == 2
        if not interrupted:
            assert master.stat().st_size == 60 + count*1600*6
            assert int.from_bytes(header[56:60], "little") == count*1600*6
        stereo(str(master))
        print("24-bit WAV", (master.stat().st_size-60)//6, "frames")
    return count


def attack(master, received, delay=1088):
    # Generated 48 kHz Apple AAC has 2112 priming samples. The stream keeps
    # one whole overlap packet and the 64 samples in the first music packet.
    def opening(path):
        return array.array("h", decode("ffmpeg", "-nostdin", "-v", "error", "-i", str(path),
                                       "-vn", "-t", "0.1", "-f", "s16le", "-"))

    ref, got = opening(master), opening(received)
    for side in (0, 1):
        # Compare each of the first five 2 ms windows, including the attack.
        for i in range(0, 480, 96):
            a = ref[2*i+side:2*(i+96):2]
            b = got[2*(i+delay)+side:2*(i+delay+96):2]
            assert len(a) == len(b) == 96
            power = sum(map(mul, a, a))
            level = math.sqrt(sum(map(mul, b, b))/power)
            assert .8 < level < 1.2, ("Opening level", side, i, level)
            assert sum(map(mul, a, b))/(level*power) > .9, ("Opening waveform", side, i)
    print("Opening 10 ms match the WAV on both channels")


def stream_length(master, received):
    # Apple AAC keeps 1088 samples of decoder overlap and encoder delay.
    # Require the recording to reach the last WAV sample with less than one
    # access unit of padding, even across missing pictures.
    expected = (master.stat().st_size - 60) // 6
    samples = len(decode("ffmpeg", "-nostdin", "-v", "error", "-i", str(received),
                         "-vn", "-f", "s16le", "-")) // 4
    extra = samples - 1088 - expected
    assert 0 <= extra < 1024, (samples, expected)
    print(f"Received audio covers all {expected} WAV frames with {extra} samples of padding")


def stereo(path):
    # 50 ms holds an integer number of cycles of both pilot tones. Check
    # windows across the whole file, including the receiver stall.
    pcm = array.array("h", decode("ffmpeg","-nostdin","-v","error","-i",path,
                                 "-vn","-f","s16le","-"))
    gaps = quiet_runs(pcm, 32768)
    assert not gaps, ("Missing pilot audio (side, start ms, length ms)", gaps[:10])
    phase = [2*math.pi*i/48000 for i in range(2400)]
    basis = {freq: ([math.cos(freq*t) for t in phase], [math.sin(freq*t) for t in phase])
             for freq in (440,880)}
    def amplitude(block, freq):
        return math.hypot(*(sum(map(mul, block, vector)) for vector in basis[freq])) / 1200

    clean=0
    windows=range(9600,len(pcm)-9600,9600)
    for i in windows:
        # Avoid spectral leakage from a partial 1 kHz sync pulse. Those
        # pulses are measured independently against the video below.
        if max(map(abs, pcm[i:i+4800])) > 8000:
            continue
        clean+=1
        for channel, freq in enumerate([440,880]):
            block = pcm[i+channel:i+4800:2]
            desired = amplitude(block, freq)
            other = amplitude(block,1320-freq)
            assert desired > 740 and desired > 4*other, (i/96000,channel,desired,other)
    assert clean>=len(windows)*.7, (clean,len(windows))


def measure(path, label, minimum, silent=False, cue=None, stream=False, skipped=()):
    streams = json.loads(decode("ffprobe","-v","error","-show_streams","-of","json",path))["streams"]
    av = [s for s in streams if s.get("codec_tag_string") != "tmcd"]
    assert len(av)==(1 if silent else 2)
    if label == "Finished MP4":
        assert any(s.get("codec_tag_string") == "tmcd" for s in streams), streams
    video = next(s for s in av if s.get("codec_name")=="h264")
    assert (video["width"],video["height"])==(1280,720)
    times = [float(f["best_effort_timestamp_time"]) for f in json.loads(decode(
        "ffprobe","-v","error","-select_streams","v:0","-show_frames",
        "-show_entries","frame=best_effort_timestamp_time","-of","json",path))["frames"]]
    # Studio preserves 1,088 samples of Apple overlap and priming.
    # The first picture has DTS zero but *all* presentation timestamps
    # carry the same compensation. Check the first offset separately.
    lead = 1088/48000 if stream and not silent else 0.
    # Every expected picture must land in its original slot, including the
    # first picture after a deliberately busy hardware encoder.
    count = len(times) + len(skipped)
    slots = [i for i in range(count) if i not in skipped]
    assert len(slots) == len(times) and count >= minimum, (label, count)
    worst = max(abs(t-times[0]-i/30) for i,t in zip(slots, times))
    assert worst < .0011, (label, times[:3], worst)
    if cue is not None:
        slot = round(cue * 30 / 1000)
        assert abs(times[slots.index(slot)] - times[0] - cue / 1000) < .001, (label, cue)
    if skipped:
        print(f"{label} held the picture for slots {skipped[0]}–{skipped[-1]} and resumed on time")
    cmd = ["ffmpeg","-nostdin","-v","error","-i",path]
    levels = decode(*cmd,"-vf","crop=64:64:16:630,scale=1:1","-fps_mode","passthrough","-pix_fmt","gray","-f","rawvideo","-")
    assert len(levels)==len(times), (label,len(times))
    if silent:
        print(f"{label}: {len(times)} video frames and no sound track")
        return count
    audio = next(s for s in av if s.get("codec_name")=="aac")
    assert (audio["sample_rate"],audio["channels"])==("48000",2)
    stereo(path)
    packets = json.loads(decode("ffprobe","-v","error","-select_streams","a:0",
        "-show_entries","packet=pts_time","-of","json",path))["packets"]
    at = [float(p["pts_time"]) for p in packets]
    if stream:
        assert abs(times[0]-at[0]-lead)<.0011, (label, times[:3], at[:3], lead)
    # RTMP rounds 1024 samples to integer milliseconds. Neither an individual
    # lost AAC packet nor accumulated timestamp drift may go unnoticed.
    assert all(abs((t-at[0])-i*1024/48000)<.0011 for i,t in enumerate(at)), label
    print(f"{label}: separate L/R pilots, {len(at)} AAC packets, {int(audio['bit_rate'])/1000:.0f} kb/s measured")
    pcm = array.array("h", decode(*cmd,"-vn","-ar","48000","-ac","1","-f","s16le","-"))
    assert abs(len(pcm)/48000 - count/30 - lead)<.05
    flashes = [times[i] for i,v in enumerate(levels) if i and v>180 and levels[i-1]<80]
    loud = [max(map(abs,pcm[i:i+48]))>4000 for i in range(0,len(pcm),48)]
    pulses = [i/1000+float(audio["start_time"]) for i,v in enumerate(loud) if i and v and not loud[i-1]]
    # The opening and closing flash may be partial. Check every interior pair.
    interior = [t for t in flashes if times[0]+.2<t<times[-1]-.2]
    assert len(interior)>=max(1,minimum//30-1) and pulses
    errors = [round(1000*(min(pulses,key=lambda a:abs(a-v))-v),1) for v in interior]
    assert max(map(abs,errors))<1000/30, errors
    mark = f", cue {cue} ms" if cue is not None else ""
    print(f"{label}: {len(times)} video frames, "
          f"{len(pcm)} decoded audio samples per channel{mark}, audio minus flash {errors} ms")
    return count


def run(executable):
    with tempfile.TemporaryDirectory(prefix="studio-camera-") as tmp:
        folder = Path(tmp)
        subprocess.run([executable,tmp],timeout=24,check=True)
        check(folder)
    with tempfile.TemporaryDirectory(prefix="studio-silent-") as tmp:
        subprocess.run([executable,tmp,"--silent"],timeout=24,check=True)
        check(Path(tmp),silent=True)
    with tempfile.TemporaryDirectory(prefix="studio-crash-") as tmp:
        with subprocess.Popen([executable,tmp,"--interrupt"],stdout=subprocess.PIPE) as proc:
            try:
                with selectors.DefaultSelector() as ready:
                    ready.register(proc.stdout, selectors.EVENT_READ)
                    assert ready.select(timeout=20)
                    assert proc.stdout.readline().strip()==b"INTERRUPT"
            finally:
                proc.kill()
                proc.wait(timeout=4)
        root = Path(tmp)
        files = list(root.glob("Video test */Video-001.mp4")) or list(root.glob("Video test */Video.mp4"))
        [source] = files
        original = source.read_bytes()
        streams = json.loads(decode("ffprobe","-v","error","-show_streams","-of","json",str(source)))["streams"]
        print("Interrupted durations", [(s.get("codec_name", s.get("codec_tag_string")), s.get("duration")) for s in streams])
        subprocess.run([executable,"--recover",str(source),str(root/"Recovered.mp4")],timeout=25,check=True)
        assert source.read_bytes()==original
        check(root,interrupted=True)


if __name__=="__main__":
    run(str(Path(sys.argv[1]).resolve()))

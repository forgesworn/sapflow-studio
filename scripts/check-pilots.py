"""Continuity check for the constant stereo test signals only."""
def quiet_runs(pcm, full_scale):
    """Interior gaps in the continuous generated pilots, interleaved 48 kHz stereo.

    Inspect the raw decode before any spectral analysis. A valid AAC packet
    clock can still contain silence. Exclude 100 ms of priming and tail padding.
    """
    if len(pcm) % 2 or len(pcm) < 201*96:
        raise ValueError("Need at least 201 ms of complete stereo frames")
    threshold = .008 * full_scale
    end = len(pcm) // 96 - 100
    gaps = []
    for c, side in enumerate(("L", "R")):
        start = None
        for ms in range(100, end):
            # The quietest pilot peaks at 0.04 of full scale.
            if max(map(abs, pcm[ms*96+c:(ms+1)*96:2])) < threshold:
                if start is None:
                    start = ms
            elif start is not None:
                gaps.append((side, start, ms - start))
                start = None
        if start is not None:
            gaps.append((side, start, end - start))
    return gaps


if __name__ == "__main__":
    from array import array
    import math

    for kind, scale in (("h", 32768), ("f", 1)):
        data = array(kind)
        for i in range(48000):
            for frequency in (440, 880):
                sample = .04 * scale * math.sin(2 * math.pi * frequency * i / 48000)
                data.append(round(sample) if kind == "h" else sample)
        data[:96*50] = array(kind, [0]) * (96*50)
        assert not quiet_runs(data, scale)
        data[96*500:96*520] = array(kind, [0]) * (96*20)
        data[96*700+1:96*703+1:2] = array(kind, [0]) * (48*3)
        data[96*895:96*910:2] = array(kind, [0]) * (48*15)
        assert quiet_runs(data, scale) == [
            ("L", 500, 20), ("L", 895, 5), ("R", 500, 20), ("R", 700, 3)
        ]
    print("Signed 16-bit and float pilot checks passed")

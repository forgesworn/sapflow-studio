"""Independent pixel and timeline tests for generated pictures."""
from contextlib import redirect_stdout
import io
from pathlib import Path
import runpy
import unittest
from unittest.mock import Mock, patch

clock = runpy.run_path(str(Path(__file__).with_name("check-picture-clock.py")))
counter, Measurement = clock["counter"], clock["Measurement"]


def marker(i):
    return bytes(232 if ((i >> (bit // 2)) ^ bit) & 1 else 20 for bit in range(40))


def finish(track, master=False):
    with redirect_stdout(io.StringIO()):
        track.finish(master)


class TestPictures(unittest.TestCase):
    def test_local_failure_preserves_receiver_measurement(self):
        verify = clock["verify"]
        receiver = Mock()
        with patch.dict(verify.__globals__, pictures=lambda *_: [], verify_receiver=receiver):
            with self.assertRaises(AssertionError):
                verify("unavailable", [], 160000, {}, False)
        receiver.assert_called_once_with([], 160000, {}, False)

    def test_complementary_cells_and_card(self):
        for i in (0, 1, 107, 54000, 216000, 864000, 1048575):
            self.assertEqual(counter(marker(i), False), i)
        self.assertIsNone(counter(bytes([241]) * 40, True))
        for line in (marker(1)[:-1], bytes([240]) * 40, bytes([97]) * 2 + marker(7)[2:]):
            with self.assertRaises(AssertionError):
                counter(line, False)
        with self.assertRaises(AssertionError):
            Measurement(1600 * 1000, True).add([(322, bytes([240]) * 40)], 0)

    def test_local_six_injected_omissions_and_shifted_clock(self):
        for lost, delta in [(6, 0), (6, 1), (7, 0), (5, 0)]:
            take = Measurement(160000, False)
            take.add(((i * 1600 + delta, marker(i)) for i in range(100) if not 72 <= i < 72 + lost), 0)
            if lost == 6 and not delta:
                finish(take, True)
            else:
                with self.assertRaises(AssertionError):
                    finish(take, True)

    def test_relay_restart_and_audio_only_gap(self):
        for shift in [0, -97, 97]:
            relay = Measurement(160000, False)
            relay.add([(1088, marker(0)), (2688, marker(1))], -1088)
            relay.add([(2624 + shift, marker(99))], 99 * 1600 - 2624)
            if shift == 0:
                finish(relay)
                self.assertEqual(relay.longest, 97)
            else:
                with self.assertRaises(AssertionError):
                    finish(relay)

    def test_only_complete_picture_recovery_passes_the_desk(self):
        def desk(cut=None):
            relay = Measurement(1600 * 90 * 30, True)
            for number, (start, stop) in enumerate([(0, 120), (730, 850), (1200, 1360), (1700, 2700)]):
                if cut == "one" and number > 0 or cut == "missed" and number == 2:
                    continue
                if cut == "tail" and number == 3:
                    stop -= 30
                if cut == "slow" and number == 3:
                    start += 420
                relay.add(((i * 1600, bytes([241]) * 40 if i < 770 and i >= 730 and cut != "card"
                            else marker(i)) for i in range(start, stop)), 0)
            finish(relay)
        desk()
        for fault in ("one", "missed", "tail", "slow", "card"):
            with self.subTest(fault=fault), self.assertRaises(AssertionError):
                desk(fault)

    def test_two_fast_restores_can_keep_one_continuous_recording(self):
        def long_desk(lost=None):
            relay = Measurement(1600 * 600 * 30, True)
            for start, stop in [(0, 120), (730, 850), (1200, 1360), (1700, 16000), (16530, 18000)]:
                def rows():
                    for i in range(start, stop):
                        if 8970 <= i < 9000 or 15270 <= i < 15300:
                            continue
                        if lost and lost[0] * 30 <= i < lost[1] * 30:
                            continue
                        yield i * 1600, bytes([241]) * 40 if 730 <= i < 770 else marker(i)
                relay.add(rows(), 0)
            finish(relay)
            self.assertEqual(len(relay.returns), 7)
        long_desk()
        for fault in [(302, 322), (512, 533)]:
            with self.subTest(fault=fault), self.assertRaisesRegex(AssertionError, "missing restored video"):
                long_desk(fault)

    def test_each_restoration_must_be_decodable(self):
        relay = Measurement(1600 * 600 * 30, True)
        keys = [t * 48000 for t in (0, 24, 39, 56, 301, 510, 546)]
        relay.check_keys(keys)
        for i in range(len(keys)):
            with self.assertRaisesRegex(AssertionError, "no usable keyframe"):
                relay.check_keys(keys[:i] + keys[i+1:])

    def test_no_repeats_reversal_or_invented_tail(self):
        for pts, seq in [(3200, 1), (3200, 0), (1600, 2), (160000, 100)]:
            with self.assertRaises(AssertionError):
                Measurement(160000, False).add([(1600, marker(1)), (pts, marker(seq))], 0)


if __name__ == "__main__":
    unittest.main()

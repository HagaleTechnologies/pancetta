"""Standard-library unit tests for scripts/pan592_replay_summary.py (PAN-592).

Run: python3 -m unittest discover -s scripts/tests -p test_pan592_replay_summary.py
"""

import contextlib
import io
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))

import pan592_replay_summary as summ

PREFIX = "2026-12-24T06:00:00.123456Z DEBUG pancetta::coordinator::ft8: "
BUDGET = "2026-12-24T06:00:00.123456Z DEBUG decode.budget: "
# A coloured tracing prefix, as the default stderr formatter writes it.
ANSI_PREFIX = (
    "\x1b[2m2026-12-24T06:00:15.123456Z\x1b[0m \x1b[34mDEBUG\x1b[0m "
    "\x1b[2mpancetta::coordinator::ft8\x1b[0m\x1b[2m:\x1b[0m "
)


def timing(native, over, prefix=BUDGET):
    return (
        f"{prefix}window timing: waterfall=3ms scoped=0ms ft8lib=120ms "
        f"pre_native=5ms headroom_at_native=2400ms native={native}ms passes_run=2 "
        f"total={native + 130}ms over_deadline={over}ms overlap_skew_us=12"
    )


WINDOW_A = [
    PREFIX + "FT8 decoder: received window (180000 samples)",
    BUDGET + 'primary decode: elapsed=361ms exhausted=true stages=[("S1-floor", 12, 30, 0), '
    '("S2-rest", 40, 20, 3), ("fft-fallback", 5, 10, 0), ("ap-retry", 30, 1, 4), '
    '("ap-retry-work", 90, 12, 504)]',
    BUDGET + "window total: elapsed=361ms exhausted=true",
    timing(361, 25),
    PREFIX + "FT8 decoder: 3 messages decoded (1 ft8lib + 2 native + 0 cross-seq)",
    PREFIX + "FT8 decoded: CQ K1ABC FN42 (SNR: -12, freq: 1234.5, ap=0)",
    PREFIX + "FT8 decoded: W9XYZ K1ABC -15 (SNR: -21, freq: 800.0, ap=2)",
    PREFIX + "FT8 decoded: <PJ4/K1ABC> W9XYZ RR73 (SNR: -19, freq: 640.2, ap=3)",
]

# Same shape, every line ANSI-coloured, no ap-retry rows.
WINDOW_B = [
    ANSI_PREFIX + '\x1b[3mprimary decode\x1b[0m: elapsed=200ms exhausted=false stages=[("S1-floor", 10, 25, 0), '
    '("S2-rest", 30, 15, 0)]',
    timing(200, 0, prefix=ANSI_PREFIX).replace("native=200ms", "\x1b[1mnative\x1b[0m=200ms"),
    ANSI_PREFIX + "FT8 decoder: 2 messages decoded (1 ft8lib + 1 native + 0 cross-seq)",
    ANSI_PREFIX + "FT8 decoded: CQ DL1AA JO62 (SNR: 3, freq: 1500.0, ap=0)",
    ANSI_PREFIX + "FT8 decoded: K1ABC DL1AA R-08 (SNR: -18, freq: 1500.0, ap=1)",
]

# A slow window past the deadline.
WINDOW_C = [
    BUDGET + 'primary decode: elapsed=500ms exhausted=true stages=[("S1-floor", 15, 30, 0), '
    '("S2-rest", 60, 22, 1), ("ap-retry", 40, 2, 0), ("ap-retry-work", 120, 20, 800)]',
    timing(500, 75),
    PREFIX + "FT8 decoder: 4 messages decoded (2 ft8lib + 2 native + 0 cross-seq)",
]


class ParseTests(unittest.TestCase):
    def test_plain_window(self):
        [w] = summ.parse_log(WINDOW_A)
        self.assertEqual(w["native_ms"], 361)
        self.assertEqual(w["primary_elapsed_ms"], 361)
        self.assertTrue(w["exhausted"])
        self.assertEqual(w["over_deadline_ms"], 25)
        self.assertEqual(w["stages"][0], ("S1-floor", 12, 30, 0))
        self.assertEqual(w["stages"][1], ("S2-rest", 40, 20, 3))
        self.assertIn(("ap-retry", 30, 1, 4), w["stages"])
        self.assertIn(("ap-retry-work", 90, 12, 504), w["stages"])
        self.assertEqual(w["delivered"], 3)
        self.assertEqual(w["ft8lib"], 1)
        self.assertEqual(w["native_added"], 2)
        self.assertEqual(len(w["decodes"]), 3)
        self.assertEqual(
            [(d["text"], d["ap"]) for d in summ.ap_decodes(w)],
            [("W9XYZ K1ABC -15", 2), ("<PJ4/K1ABC> W9XYZ RR73", 3)],
        )

    def test_native_does_not_match_pre_native_or_headroom(self):
        [w] = summ.parse_log(
            [
                BUDGET + 'primary decode: elapsed=9ms exhausted=false stages=[]',
                BUDGET + "window timing: waterfall=1ms scoped=0ms ft8lib=1ms pre_native=77ms "
                "headroom_at_native=888ms native=42ms passes_run=1 total=50ms "
                "over_deadline=0ms overlap_skew_us=0",
            ]
        )
        self.assertEqual(w["native_ms"], 42)
        self.assertEqual(w["over_deadline_ms"], 0)

    def test_ansi_window(self):
        [w] = summ.parse_log(WINDOW_B)
        self.assertEqual(w["native_ms"], 200)
        self.assertFalse(w["exhausted"])
        self.assertEqual(w["over_deadline_ms"], 0)
        self.assertEqual(w["stages"], [("S1-floor", 10, 25, 0), ("S2-rest", 30, 15, 0)])
        self.assertEqual(w["delivered"], 2)
        self.assertEqual(w["native_added"], 1)
        self.assertEqual(
            [d["text"] for d in summ.ap_decodes(w)], ["K1ABC DL1AA R-08"]
        )

    def test_windows_split_on_primary_decode(self):
        windows = summ.parse_log(WINDOW_A + WINDOW_B + WINDOW_C)
        self.assertEqual(len(windows), 3)
        self.assertEqual([w["native_ms"] for w in windows], [361, 200, 500])
        self.assertEqual([w["delivered"] for w in windows], [3, 2, 4])
        self.assertEqual([len(w["decodes"]) for w in windows], [3, 2, 0])

    def test_lines_before_primary_open_a_window(self):
        windows = summ.parse_log(
            [PREFIX + "FT8 decoded: CQ K1ABC FN42 (SNR: -1, freq: 900.0, ap=0)"] + WINDOW_C
        )
        self.assertEqual(len(windows), 2)
        self.assertEqual(len(windows[0]["decodes"]), 1)
        self.assertIsNone(windows[0]["native_ms"])
        self.assertEqual(windows[1]["native_ms"], 500)

    def test_unrelated_lines_give_no_windows(self):
        self.assertEqual(
            summ.parse_log(
                [
                    PREFIX + "FT8 decoder: received window (180000 samples)",
                    "\x1b[32m INFO\x1b[0m FP filter dropped 0 of 3 decodes",
                ]
            ),
            [],
        )


class SummaryTests(unittest.TestCase):
    def test_summary_counts_and_means(self):
        s = summ.summarise(summ.parse_log(WINDOW_A + WINDOW_B + WINDOW_C))
        self.assertEqual(s["windows"], 3)
        self.assertAlmostEqual(s["mean_native_ms"], (361 + 200 + 500) / 3)
        self.assertEqual(s["max_native_ms"], 500)
        self.assertEqual(s["past_deadline"], 2)
        self.assertEqual(s["native_over_300"], 2)
        self.assertAlmostEqual(s["mean_overrun_ms"], (25 + 75) / 2)
        self.assertEqual(s["delivered_total"], 9)
        self.assertEqual(s["native_total"], 5)
        self.assertEqual(s["ap_retry"], {"decodes": 3, "skipped": 4})
        self.assertEqual(s["ap_retry_work"], {"candidates": 32, "bp_runs": 1304})
        self.assertEqual(
            [(d["window"], d["text"]) for d in s["ap_decodes"]],
            [(0, "W9XYZ K1ABC -15"), (0, "<PJ4/K1ABC> W9XYZ RR73"), (1, "K1ABC DL1AA R-08")],
        )

    def test_summary_without_ap_retry_rows(self):
        s = summ.summarise(summ.parse_log(WINDOW_B))
        self.assertIsNone(s["ap_retry"])
        self.assertIsNone(s["ap_retry_work"])
        self.assertEqual(s["past_deadline"], 0)
        self.assertEqual(s["mean_overrun_ms"], 0.0)

    def test_delta(self):
        first = summ.summarise(summ.parse_log(WINDOW_B))
        second = summ.summarise(summ.parse_log(WINDOW_A + WINDOW_C))
        d = summ.delta(first, second)
        self.assertAlmostEqual(d["mean_native_ms"], (361 + 500) / 2 - 200)
        self.assertEqual(d["past_deadline"], 2)
        self.assertEqual(d["delivered_total"], 7 - 2)
        self.assertEqual(d["native_total"], 4 - 1)
        self.assertEqual(d["ap_only_first"], ["K1ABC DL1AA R-08"])
        self.assertEqual(d["ap_only_second"], ["<PJ4/K1ABC> W9XYZ RR73", "W9XYZ K1ABC -15"])


class MainTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)

    def write(self, name, lines):
        path = os.path.join(self.tmp.name, name)
        with open(path, "w", encoding="utf-8") as fh:
            fh.write("\n".join(lines) + "\n")
        return path

    def run_main(self, argv):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = summ.main(argv)
        return code, out.getvalue(), err.getvalue()

    def test_empty_log_fails(self):
        path = self.write("empty.log", [])
        code, out, err = self.run_main([path])
        self.assertNotEqual(code, 0)
        self.assertIn("no decode windows", err)
        self.assertEqual(out, "")

    def test_log_without_windows_fails(self):
        path = self.write("noise.log", [PREFIX + "FT8 decoder: received window (1 samples)"])
        code, _, err = self.run_main([path])
        self.assertEqual(code, 1)
        self.assertIn("no decode windows", err)

    def test_second_log_empty_fails(self):
        good = self.write("good.log", WINDOW_A)
        empty = self.write("empty.log", [])
        code, _, err = self.run_main([good, empty])
        self.assertEqual(code, 1)
        self.assertIn("empty.log", err)

    def test_single_log_report(self):
        path = self.write("a.log", WINDOW_A + WINDOW_B + WINDOW_C)
        code, out, _ = self.run_main([path])
        self.assertEqual(code, 0)
        self.assertIn("windows: 3", out)
        self.assertIn("ap-retry: 30ms decodes=1 skipped=4", out)
        self.assertIn("ap-retry-work: 90ms candidates=12 bp_runs=504", out)
        self.assertIn("windows past deadline: 2", out)
        self.assertIn("AP decode: W9XYZ K1ABC -15", out)
        self.assertNotIn("delta", out)

    def test_two_log_report(self):
        first = self.write("base.log", WINDOW_B)
        second = self.write("new.log", WINDOW_A + WINDOW_C)
        code, out, _ = self.run_main([first, second])
        self.assertEqual(code, 0)
        self.assertIn("=== delta", out)
        self.assertIn("delivered total: +5", out)
        self.assertIn("windows past deadline: +2", out)
        self.assertIn("AP decodes only in first (1):", out)
        self.assertIn("AP decodes only in second (2):", out)

    def test_usage(self):
        code, _, err = self.run_main([])
        self.assertEqual(code, 2)
        self.assertIn("usage", err)


if __name__ == "__main__":
    unittest.main()

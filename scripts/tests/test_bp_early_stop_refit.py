"""Standard-library unit tests for scripts/bp_early_stop_refit.py (PAN-585).

Run: python3 -I -m unittest discover -s scripts/tests -p 'test_bp_early_stop_refit.py'
"""

import contextlib
import io
import os
import sys
import tempfile
import unittest

SCRIPT = os.path.join(os.path.dirname(__file__), "..", "bp_early_stop_refit.py")
REPO = os.path.join(os.path.dirname(__file__), "..", "..")

if REPO not in sys.path:
    sys.path.insert(0, REPO)

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
import bp_early_stop_refit as refit  # noqa: E402


def counts(n, fill, at=None):
    """n counts of `fill`, with `at` = {iteration: count} overrides (1-based)."""
    out = [fill] * n
    for k, v in (at or {}).items():
        out[k - 1] = v
    return out


def row(converged_at, values):
    return ",".join(str(x) for x in [converged_at] + list(values))


# Fixture runs (checkpoints 10,15,20,25,30,40,50,60,75):
#   A converged at 1: no counts.
#   B converged at 12: c10=5.
#   C converged at 33 after wandering high: c10=9 c15=14 c20=6 c25=11 c30=8;
#     best_so_far 10:9 15:9 20:6 25:6 30:6.
#   D converged at 45: c10=20 c15=7 c20=16 c25=4 c30=9 c40=10;
#     best_so_far 10:20 15:7 20:7 25:4 30:4 40:4.
#   E failed (100 its), all 25 except c10=22: stopped at 10 (22 > 21).
#   F failed (100 its), all 18 except c15=12: passes 10 (18 <= 21), stopped
#     at 15 (12 > 10).
#   G failed after 30 its, all 3: never stopped (checkpoints < 30 all pass).
#   H failed (100 its), all 1: never stopped; 50 under the sweep ceiling.
RUN_A = (1, [])
RUN_B = (12, [30, 25, 20, 18, 15, 12, 10, 8, 7, 5, 3])
RUN_C = (33, counts(32, 12, {10: 9, 15: 14, 20: 6, 25: 11, 30: 8}))
RUN_D = (45, counts(44, 12, {10: 20, 15: 7, 20: 16, 25: 4, 30: 9, 40: 10}))
RUN_E = (0, counts(100, 25, {10: 22}))
RUN_F = (0, counts(100, 18, {15: 12}))
RUN_G = (0, counts(30, 3))
RUN_H = (0, counts(100, 1))
FIXTURE_RUNS = [RUN_A, RUN_B, RUN_C, RUN_D, RUN_E, RUN_F, RUN_G, RUN_H]
FIXTURE = (
    "\n".join([refit.HEADER] + [row(c, v) for c, v in FIXTURE_RUNS] + [f"{refit.END},8"])
    + "\n"
)

EXPECTED_MK = {
    10: (20, 3),  # B 5, C 9, D 20
    15: (9, 2),  # C 9, D 7
    20: (7, 2),  # C 6, D 7
    25: (6, 2),  # C 6, D 4
    30: (6, 2),  # C 6, D 4
    40: (4, 1),  # D 4
    50: (None, 0),
    60: (None, 0),
    75: (None, 0),
}
EXPECTED_TABLE = [
    (10, 21), (15, 10), (20, 8), (25, 7), (30, 7), (40, 5), (50, 5), (60, 5), (75, 5),
]


class ParseProbeTests(unittest.TestCase):
    def test_parses_fixture(self):
        runs = refit.parse_probe(FIXTURE.splitlines())
        self.assertEqual(runs, FIXTURE_RUNS)

    def test_skips_repeated_headers_and_blank_lines(self):
        lines = [
            refit.HEADER,
            "1",
            "0,5,4,3",
            "",
            refit.HEADER,
            "3,7,6",
            refit.HEADER + "\n",
            "2,9\n",
        ]
        self.assertEqual(
            refit.parse_probe(lines), [(1, []), (0, [5, 4, 3]), (3, [7, 6]), (2, [9])]
        )

    def test_rejects_wrong_count_length(self):
        with self.assertRaises(ValueError):
            refit.parse_probe(["4,1,2"])

    def test_rejects_garbage(self):
        with self.assertRaises(ValueError):
            refit.parse_probe(["converged,x"])

    def test_complete_capture_parses_under_require_complete(self):
        runs = refit.parse_probe(FIXTURE.splitlines(), require_complete=True)
        self.assertEqual(runs, FIXTURE_RUNS)

    def test_rejects_capture_without_end_line(self):
        # PAN-585: a probe whose writes failed ends mid-file with no end
        # line; its last row may even parse. It is a prefix, not data.
        truncated = [refit.HEADER, "1", "0,5,4,3", "0,12,1"]
        self.assertEqual(len(refit.parse_probe(truncated)), 3)
        with self.assertRaisesRegex(ValueError, "no end line"):
            refit.parse_probe(truncated, require_complete=True)

    def test_rejects_end_line_with_wrong_count(self):
        with self.assertRaisesRegex(ValueError, "counts 3 runs"):
            refit.parse_probe([refit.HEADER, "1", "0,5", f"{refit.END},3"])

    def test_rejects_header_before_previous_end(self):
        lines = [refit.HEADER, "1", refit.HEADER, "1", f"{refit.END},1"]
        with self.assertRaisesRegex(ValueError, "previous capture is incomplete"):
            refit.parse_probe(lines, require_complete=True)

    def test_rejects_run_line_outside_capture(self):
        lines = [refit.HEADER, "1", f"{refit.END},1", "0,5"]
        with self.assertRaisesRegex(ValueError, "outside a capture"):
            refit.parse_probe(lines, require_complete=True)


class FitTests(unittest.TestCase):
    def test_best_so_far_uses_checkpoints_only(self):
        _, c = RUN_C
        self.assertEqual(refit.best_so_far(c, 10), 9)
        self.assertEqual(refit.best_so_far(c, 15), 9)
        self.assertEqual(refit.best_so_far(c, 20), 6)
        self.assertEqual(refit.best_so_far(c, 30), 6)
        # Non-checkpoint iterations (all 12 here, and c1..c9) never count.
        self.assertEqual(refit.best_so_far(counts(20, 1, {10: 9}), 10), 9)
        self.assertIsNone(refit.best_so_far([], 10))

    def test_fit_mk_hand_computed(self):
        self.assertEqual(refit.fit_mk(FIXTURE_RUNS), EXPECTED_MK)

    def test_failed_runs_do_not_enter_mk(self):
        self.assertEqual(refit.fit_mk([RUN_E, RUN_F])[10], (None, 0))

    def test_thresholds_from_fixture(self):
        self.assertEqual(refit.thresholds(EXPECTED_MK), EXPECTED_TABLE)

    def test_thresholds_carry_forward(self):
        mk = {
            10: (None, 0),
            15: (8, 3),
            20: (None, 0),
            25: (5, 1),
            30: (None, 0),
            40: (None, 0),
            50: (None, 0),
            60: (None, 0),
            75: (None, 0),
        }
        self.assertEqual(
            refit.thresholds(mk),
            [(10, 6), (15, 9), (20, 9), (25, 6), (30, 6), (40, 6), (50, 6), (60, 6), (75, 6)],
        )

    def test_thresholds_empty_when_nothing_defined(self):
        self.assertEqual(refit.thresholds({k: (None, 0) for k in refit.CHECKPOINTS}), [])


class SimulateTests(unittest.TestCase):
    def test_fitted_table_cuts_no_converged_run_and_saves(self):
        result = refit.simulate(FIXTURE_RUNS, EXPECTED_TABLE)
        self.assertEqual(result["converged_runs"], 4)
        self.assertEqual(result["converged_cut"], 0)
        self.assertEqual(result["failed_runs"], 4)
        self.assertEqual(result["failed_stopped"], 2)
        self.assertEqual(result["failed_iters_before"], 330)  # 100+100+30+100
        self.assertEqual(result["failed_iters_after"], 155)  # 10+15+30+100
        self.assertAlmostEqual(result["saving_pct"], 100.0 * 175 / 330)

    def test_sweep_ceiling_caps_failed_runs(self):
        result = refit.simulate(FIXTURE_RUNS, EXPECTED_TABLE, ceiling=50)
        self.assertEqual(result["converged_cut"], 0)
        self.assertEqual(result["failed_iters_after"], 105)  # 10+15+30+50
        self.assertAlmostEqual(result["saving_pct"], 100.0 * 225 / 330)

    def test_too_tight_table_cuts_converged_run(self):
        result = refit.simulate(FIXTURE_RUNS, [(10, 10)])
        self.assertEqual(result["converged_cut"], 1)  # D: best 20 > 10 at k=10
        self.assertEqual(result["cut_examples"], [(45, 10, 20, 10)])


class MainTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.path = os.path.join(self.tmp.name, "fixture.probe")
        with open(self.path, "w", encoding="utf-8") as fh:
            fh.write(FIXTURE)

    def run_main(self, *extra):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = refit.main(["--corpus", f"fixture={self.path}", "--pool", "FT8=fixture", *extra])
        return code, out.getvalue()

    def test_main_prints_rust_table_and_returns_zero(self):
        code, out = self.run_main()
        self.assertEqual(code, 0)
        self.assertIn(
            "[(10, 21), (15, 10), (20, 8), (25, 7), (30, 7), (40, 5), (50, 5), (60, 5), (75, 5)]",
            out,
        )
        self.assertIn("M_k  10:20(3) 15:9(2) 20:7(2) 25:6(2) 30:6(2) 40:4(1) 50:-(0)", out)
        self.assertIn("converged runs cut: 0", out)
        self.assertIn("before 330, after 155, saving 53.0%", out)
        self.assertIn("upper bound", out)

    def test_main_returns_one_when_table_cuts_converged_run(self):
        code, out = self.run_main("--table", "[(10, 10)]")
        self.assertEqual(code, 1)
        self.assertIn("converged runs cut: 1", out)

    def test_main_rejects_an_incomplete_probe(self):
        with open(self.path, "w", encoding="utf-8") as fh:
            fh.write(FIXTURE.rsplit(f"{refit.END},", 1)[0])
        err = io.StringIO()
        with contextlib.redirect_stderr(err), self.assertRaises(SystemExit) as ctx:
            self.run_main()
        self.assertEqual(ctx.exception.code, 2)
        self.assertIn("no end line", err.getvalue())

    def test_concatenated_logs_with_repeated_headers(self):
        with open(self.path, "a", encoding="utf-8") as fh:
            fh.write(FIXTURE)
        code, out = self.run_main()
        self.assertEqual(code, 0)
        self.assertIn("runs=16 converged=8 failed=8", out)
        self.assertIn("M_k  10:20(6)", out)


if __name__ == "__main__":
    unittest.main()

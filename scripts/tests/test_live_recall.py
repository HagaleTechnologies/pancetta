"""Standard-library unit tests for scripts/live_recall.py (PAN-533).

Run: python3 -I -m unittest discover -s scripts/tests -p 'test_live_recall.py'
"""

import contextlib
import datetime
import glob
import hashlib
import io
import json
import os
import re
import sys
import tempfile
import unittest
import wave

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
FIXTURES = os.path.join(HERE, "fixtures", "live_recall")
LIVE_SET = os.path.join(REPO, "research", "corpus", "live-air", "ft8_20m_20261205_2353.manifest.json")

sys.path.insert(0, os.path.join(HERE, ".."))
import live_recall  # noqa: E402


# ---------------------------------------------------------------------------
# builders
# ---------------------------------------------------------------------------


def T(text, freq=1000.0, dt=0.5, snr=-10, i3n3="1.", ann=()):
    """A manifest truth entry."""
    return {"snr_db": snr, "dt_s": dt, "freq_hz": freq, "text": text,
            "annotations": list(ann), "i3n3": i3n3, "type_name": None}


def D(text, freq=1000.0, dt=1.0, snr=-10.0):
    """A run decode entry (opt_profile window shape)."""
    return {"text": text, "snr_db": snr, "freq_hz": freq, "dt_s": dt}


def C(freq, dt, decoded=False):
    """A native candidate record."""
    return {"freq_hz": freq, "dt_s": dt, "sync_score": 3.0, "decoded": decoded, "pass": 1}


def S(freq, dt):
    """An ft8_lib seed."""
    return {"freq_hz": freq, "dt_s": dt, "score": 20}


def build(windows, passes, candidates=None, preset_budget=1000, raw=4000):
    """Return (manifest, run).

    windows: [(path, [truths])]
    passes: [(budget_ms, {path: {"reference": [...], "native": [...], "delivered": [...]}})]
    candidates: {path: {"native_candidates": [...], "ft8lib_seeds": [...], "native_texts": [...]}}
    """
    candidates = candidates or {}
    mwins = []
    recs = []
    for path, truths in windows:
        sha = "sha-" + path
        mwins.append({"slot_utc": None, "file": path, "expected_jt9_count": None,
                      "status": "imported", "sha256": sha, "samples": 180000,
                      "jt9_count": len(truths), "truth": truths})
        recs.append({"path": path, "sha256": sha, "samples": 180000, "decoded_samples": 180000})
    manifest = {
        "schema": 1, "kind": "pancetta-live-air-set", "name": "test_set",
        "description": "test", "wav_root": None,
        "jt9": {"args": ["-8", "-d", "3"], "binary_sha256": "ab" * 32, "label": "test jt9",
                "imported_at": "2026-12-25T00:00:00Z", "ft8code_sha256": "cd" * 32},
        "windows": mwins,
    }
    run_passes = []
    for budget, per in passes:
        wins = []
        for path, _ in windows:
            legs = per.get(path, {})
            wins.append({"path": path, "decoded_samples": 180000,
                         "reference": legs.get("reference", []),
                         "native": legs.get("native", []),
                         "delivered": legs.get("delivered", [])})
        run_passes.append({"budget_ms": budget, "windows": wins, "counters": None})
    unl = next((per for b, per in passes if b == 0), {})
    cand_list = []
    for path, _ in windows:
        c = dict(candidates.get(path, {}))
        c.setdefault("native_candidates", [])
        c.setdefault("ft8lib_seeds", [])
        c.setdefault("native_texts", [d["text"] for d in unl.get(path, {}).get("native", [])])
        c.setdefault("native_raw_candidates", raw)
        c["path"] = path
        c["sha256"] = "sha-" + path
        cand_list.append(c)
    run = {
        "schema": 1, "kind": "pancetta-opt-gate-run", "label": "test", "revision": "r",
        "collector_id": "x",
        "host": {"os": "linux", "arch": "x86_64", "cpu_model": "Test CPU", "rayon_threads": 4,
                 "ft8lib_available": True},
        "config": {"protocol": "ft8", "mode": "prod", "window": "recorded",
                   "budgets_ms": [b for b, _ in passes], "ldpc_iterations": 100,
                   "station_preset": "deep", "station_preset_budget_ms": preset_budget,
                   "decoder_overrides": {"fine_sync_enabled": False, "impulse_robust_llr": 6.0,
                                         "max_decode_passes": 1,
                                         "time_varying_subtraction_enabled": False}},
        "recordings": recs,
        "passes": run_passes,
        "candidates": cand_list,
    }
    return manifest, run


def dump_json(path, obj):
    with open(path, "w") as f:
        json.dump(obj, f)


def read_text(path):
    with open(path) as f:
        return f.read()


def sha_of(path):
    with open(path, "rb") as f:
        return hashlib.sha256(f.read()).hexdigest()


def call(argv):
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = live_recall.main(argv)
    return code, out.getvalue(), err.getvalue()


def write_wav(path, rate=12000, channels=1, frames=1200):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with wave.open(path, "wb") as w:
        w.setnchannels(channels)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(b"\x00\x00" * channels * frames)


def write_exe(path, body):
    with open(path, "w") as f:
        f.write(f"#!{sys.executable}\n{body}")
    os.chmod(path, 0o755)


FAKE_JT9 = r"""
import os, sys
assert os.listdir(".") == [], "cwd not empty: %r" % os.listdir(".")
assert sys.argv[1:4] == ["-8", "-d", "3"], sys.argv
assert os.path.isabs(sys.argv[-1]), "relative wav path: %r" % sys.argv[-1]
log = os.environ.get("FAKE_JT9_LOG")
if log:
    with open(log, "a") as f:
        f.write(os.getcwd() + "\t" + sys.argv[-1] + "\n")
print("235313 -12  0.6 1497 ~  CQ K1ABC FN42")
print("235313 -21  0.7  500 ~  KV4ZY NX8G 539 OH                    ? a1")
print("<DecodeFinished>   0   2        0")
"""

FAKE_FT8CODE = r"""
import sys
msg = sys.argv[1]
print("    Message                               Decoded                             Err i3.n3")
print("-" * 100)
if "539" in msg:
    print(" 1. %-37s %-40s 3.  ARRL RTTY Roundup" % (msg, msg))
else:
    print(" 1. %-37s %-40s 1.  Standard msg" % (msg, msg))
"""


def one_window(truths, unl, headline=None, cands=None, extra_passes=()):
    passes = [(0, {"a.wav": unl})]
    passes.append((1000, {"a.wav": headline if headline is not None else unl}))
    passes.extend(extra_passes)
    return build([("a.wav", truths)], passes, {"a.wav": cands or {}})


def outcomes(report):
    return [t["outcome"] for t in report["truths"]]


# ---------------------------------------------------------------------------
# AC1: recall
# ---------------------------------------------------------------------------


class Recall(unittest.TestCase):
    def test_recall_counts_truths_in_delivered_set(self):
        truths = [T("CQ A1A FN42"), T("CQ B1B FN42"), T("CQ C1C FN42")]
        unl = {"delivered": [D(t["text"]) for t in truths]}
        head = {"delivered": [D("CQ A1A FN42"), D("CQ B1B FN42"), D("CQ X1X EM00")]}
        m, r = one_window(truths, unl, head)
        rep = live_recall.score(m, r)
        self.assertEqual((rep["recall"]["recovered"], rep["recall"]["total"]), (2, 3))
        self.assertIn("RECALL at 1000 ms  2/3  66.7%", live_recall.render_report(rep, False))
        self.assertEqual(rep["delivered_not_in_truth"], 1)

    def test_duplicate_truth_matched_per_occurrence(self):
        truths = [T("CQ A1A FN42"), T("CQ A1A FN42")]
        m, r = one_window(truths, {"delivered": [D("CQ A1A FN42")]})
        self.assertEqual(live_recall.score(m, r)["recall"]["recovered"], 1)
        m, r = one_window(truths, {"delivered": [D("CQ A1A FN42"), D("CQ A1A FN42")]})
        self.assertEqual(live_recall.score(m, r)["recall"]["recovered"], 2)

    def test_annotation_tokens_do_not_block_a_match(self):
        self.assertEqual(live_recall.normalise("CQ  KB8CR   EM79   ? a1"), "CQ KB8CR EM79")
        truths = [T("CQ KB8CR EM79 ? a1", ann=("?", "a1"))]
        m, r = one_window(truths, {"delivered": [D("CQ KB8CR EM79")]})
        self.assertEqual(live_recall.score(m, r)["recall"]["recovered"], 1)

    def test_free_text_question_mark_matches(self):
        # PAN-675: a free-text `?` with no `aN` after it is message text on both sides.
        self.assertEqual(live_recall.normalise("WHO IS THAT ?"), "WHO IS THAT ?")
        m, r = one_window([T("WHO IS THAT ?", i3n3="0.0")], {"delivered": [D("WHO IS THAT ?")]})
        self.assertEqual(live_recall.score(m, r)["recall"]["recovered"], 1)

    def test_hash_renderings_match(self):
        self.assertEqual(live_recall.normalise("<PJ4/K1ABC> W9XYZ -11"), "<...> W9XYZ -11")
        truths = [T("<PJ4/K1ABC> W9XYZ -11"), T("K1ABC <W9XYZ/P> RR73")]
        delivered = [D("<...> W9XYZ -11"), D("K1ABC <...> RR73")]
        m, r = one_window(truths, {"delivered": delivered})
        self.assertEqual(live_recall.score(m, r)["recall"]["recovered"], 2)

    def test_ceiling_uses_unlimited_pass(self):
        truths = [T("CQ A1A FN42"), T("CQ B1B FN42"), T("CQ C1C FN42")]
        unl = {"delivered": [D(t["text"]) for t in truths]}
        head = {"delivered": [D("CQ A1A FN42")]}
        m, r = one_window(truths, unl, head)
        rep = live_recall.score(m, r)
        self.assertEqual((rep["ceiling"]["recovered"], rep["ceiling"]["total"]), (3, 3))
        self.assertEqual(rep["recall"]["recovered"], 1)
        self.assertIn("ceiling (unlimited)   3/3  100.0%", live_recall.render_report(rep, False))

    def test_accepted_type_recall_excludes_rejected_types(self):
        truths = [T("CQ A1A FN42", i3n3="1."), T("KV4ZY NX8G 539 OH", i3n3="3."),
                  T("TNX BOB 73 GL", i3n3="0.0"), T("CQ UW5EJX/MM", i3n3="4.")]
        m, r = one_window(truths, {"delivered": [D("CQ A1A FN42")]})
        rep = live_recall.score(m, r)
        self.assertEqual((rep["accepted_types"]["recovered"], rep["accepted_types"]["total"]), (1, 2))
        self.assertIn("types pancetta accepts (i3 1, 2, 4)   1/2  50.0%",
                      live_recall.render_report(rep, False))


# ---------------------------------------------------------------------------
# AC2: stage attribution
# ---------------------------------------------------------------------------


class Stages(unittest.TestCase):
    def test_stage_merge_when_a_leg_has_it(self):
        truths = [T("CQ A1A FN42"), T("CQ B1B FN42")]
        unl = {"reference": [D("CQ A1A FN42")], "native": [D("CQ B1B FN42")],
               "delivered": [D("CQ A1A FN42"), D("CQ B1B FN42")]}
        head = {"reference": [D("CQ A1A FN42")], "native": [D("CQ B1B FN42")], "delivered": []}
        m, r = one_window(truths, unl, head)
        rep = live_recall.score(m, r)
        self.assertEqual(outcomes(rep), ["merge", "merge"])
        self.assertEqual(rep["stages"]["merge"]["missed"], 2)

    def test_stage_time_budget_when_only_unlimited_has_it(self):
        truths = [T("CQ A1A FN42")]
        unl = {"native": [D("CQ A1A FN42")], "delivered": [D("CQ A1A FN42")]}
        m, r = one_window(truths, unl, {})
        rep = live_recall.score(m, r)
        self.assertEqual(outcomes(rep), ["time_budget"])
        self.assertEqual(rep["stages"]["time_budget"]["missed"], 1)

    def test_stage_decode_with_native_candidate_in_gate(self):
        truths = [T("CQ A1A FN42", freq=1000.0, dt=0.5), T("CQ B1B FN42", freq=2000.0, dt=0.5)]
        cands = {"native_candidates": [C(1005.0, 1.1), C(2010.0, 1.0)]}
        m, r = one_window(truths, {}, cands=cands)
        rep = live_recall.score(m, r)
        # 1005 Hz / 1.1 s sits inside +/-6.25 Hz, 0.5 s +0.50 +/-0.16; 2010 Hz is outside.
        self.assertEqual(outcomes(rep), ["decode", "candidate_search"])

    def test_stage_decode_with_ft8lib_seed_in_gate(self):
        truths = [T("CQ A1A FN42", freq=1000.0, dt=0.5), T("CQ B1B FN42", freq=2000.0, dt=0.5)]
        cands = {"ft8lib_seeds": [S(1000.0, 1.16), S(2000.0, 1.5)]}
        m, r = one_window(truths, {}, cands=cands)
        rep = live_recall.score(m, r)
        self.assertEqual(outcomes(rep), ["decode", "candidate_search"])

    def test_stage_candidate_search_without_candidate(self):
        m, r = one_window([T("CQ A1A FN42")], {})
        rep = live_recall.score(m, r)
        self.assertEqual(outcomes(rep), ["candidate_search"])
        self.assertEqual(rep["stages"]["candidate_search"]["missed"], 1)

    def test_stage_counts_sum_to_misses(self):
        truths = [T("CQ R1R FN42", freq=500.0), T("CQ M1M FN42", freq=800.0),
                  T("CQ B1B FN42", freq=1100.0), T("CQ D1D FN42", freq=1400.0),
                  T("CQ C1C FN42", freq=1700.0), T("CQ C2C FN42", freq=2000.0)]
        unl = {"native": [D("CQ R1R FN42", 500.0), D("CQ M1M FN42", 800.0), D("CQ B1B FN42", 1100.0)],
               "delivered": [D("CQ R1R FN42"), D("CQ M1M FN42"), D("CQ B1B FN42")]}
        head = {"native": [D("CQ R1R FN42", 500.0), D("CQ M1M FN42", 800.0)],
                "delivered": [D("CQ R1R FN42")]}
        cands = {"native_candidates": [C(1400.0, 1.0)]}
        m, r = one_window(truths, unl, head, cands)
        rep = live_recall.score(m, r)
        self.assertEqual(outcomes(rep), ["recovered", "merge", "time_budget", "decode",
                                         "candidate_search", "candidate_search"])
        missed = sum(rep["stages"][s]["missed"] for s in live_recall.STAGES)
        self.assertEqual(missed, rep["recall"]["total"] - rep["recall"]["recovered"])
        text = live_recall.render_report(rep, False)
        self.assertRegex(text, r"\n  total\s+5\s+100\.0%")
        row = rep["windows"][0]
        self.assertEqual(row["recovered"] + sum(row[s] for s in live_recall.STAGES), row["jt9"])


# ---------------------------------------------------------------------------
# AC3: gate offsets and calibration
# ---------------------------------------------------------------------------


def five_truths():
    return [T(f"CQ K{i}AA FN42", freq=500.0 + 300 * i, dt=0.5) for i in range(5)]


class Gate(unittest.TestCase):
    def test_gate_offset_is_median_per_leg(self):
        truths = five_truths()
        nat = [D(t["text"], t["freq_hz"], 0.5 + d) for t, d in zip(truths, [0.4, 0.45, 0.5, 0.55, 0.9])]
        ref = [D(t["text"], t["freq_hz"], 0.5 + d) for t, d in zip(truths, [0.6, 0.62, 0.7, 0.7, 0.8])]
        m, r = one_window(truths, {"native": nat, "reference": ref, "delivered": nat})
        rep = live_recall.score(m, r)
        off = rep["gate"]["offsets"]
        self.assertAlmostEqual(off["native"]["offset_s"], 0.5)
        self.assertAlmostEqual(off["ft8lib"]["offset_s"], 0.7)
        self.assertEqual(off["native"]["source"], "median")
        text = live_recall.render_report(rep, False)
        self.assertIn("dt offset native +0.50 s (median of 5), ft8_lib +0.70 s (median of 5)", text)

    def test_gate_offset_default_below_five_matches(self):
        truths = five_truths()[:4]
        nat = [D(t["text"], t["freq_hz"], 0.5 + 0.3) for t in truths]
        m, r = one_window(truths, {"native": nat, "reference": nat, "delivered": nat})
        off = live_recall.score(m, r)["gate"]["offsets"]
        self.assertEqual(off["native"], {"offset_s": 0.50, "source": "default", "matches": 4})
        self.assertEqual(off["ft8lib"], {"offset_s": 0.66, "source": "default", "matches": 4})

    def _calibration_case(self, native_cover):
        truths = five_truths()
        nat = [D(t["text"], t["freq_hz"], 1.0) for t in truths]
        ref = [D(t["text"], t["freq_hz"], 1.16) for t in truths]
        cands = {"native_candidates": [C(t["freq_hz"], 1.0, True) for t in truths[:native_cover]],
                 "ft8lib_seeds": [S(t["freq_hz"], 1.16) for t in truths]}
        return one_window(truths, {"native": nat, "reference": ref, "delivered": nat}, cands=cands)

    def test_calibration_ratio_per_leg(self):
        m, r = self._calibration_case(4)
        rep = live_recall.score(m, r)
        self.assertEqual(rep["calibration"]["native"], {"inside": 4, "decoded": 5})
        self.assertEqual(rep["calibration"]["ft8lib"], {"inside": 5, "decoded": 5})
        self.assertIn("calibration native 4/5 (80%), ft8_lib 5/5 (100%)",
                      live_recall.render_report(rep, False))

    def test_calibration_warning_below_95_percent(self):
        m, r = self._calibration_case(4)
        text = live_recall.render_report(live_recall.score(m, r), False)
        self.assertIn("WARNING gate calibration native 4/5 (80%) is below 95%: "
                      "the decode and candidate-search split is unreliable", text)
        m, r = self._calibration_case(5)
        self.assertNotIn("WARNING gate calibration", live_recall.render_report(live_recall.score(m, r), False))
        with tempfile.TemporaryDirectory() as tmp:
            m, r = self._calibration_case(4)
            mp, rp = os.path.join(tmp, "m.json"), os.path.join(tmp, "r.json")
            dump_json(mp, m)
            dump_json(rp, r)
            code, out, _ = call(["score", "--manifest", mp, "--run", rp])
            self.assertEqual(code, 0)
            self.assertIn("WARNING gate calibration", out)


# ---------------------------------------------------------------------------
# AC4: rejected and unknown types
# ---------------------------------------------------------------------------


class Types(unittest.TestCase):
    def test_rejected_type_counts_by_i3(self):
        types = ["3.", "0.0", "1.", "4.", "2.", "0.5"]
        truths = [T(f"MSG {i} X", freq=500.0 + 200 * i, i3n3=ty) for i, ty in enumerate(types)]
        cands = {"native_candidates": [C(t["freq_hz"], 1.0) for t in truths]}
        m, r = one_window(truths, {}, cands=cands)
        rep = live_recall.score(m, r)
        self.assertEqual(rep["stages"]["decode"], {"missed": 6, "rejected_type": 3})
        self.assertEqual([t["rejected_type"] for t in rep["truths"]],
                         [True, True, False, False, False, True])

    def test_unknown_type_line(self):
        m, r = one_window([T("CQ A1A FN42", i3n3=None), T("CQ B1B FN42")], {})
        rep = live_recall.score(m, r)
        self.assertEqual(rep["unknown_type"], 1)
        self.assertEqual(rep["stages"]["candidate_search"]["rejected_type"], 0)
        self.assertIn("unknown type: 1", live_recall.render_report(rep, False))
        m, r = one_window([T("CQ B1B FN42")], {})
        self.assertNotIn("unknown type", live_recall.render_report(live_recall.score(m, r), False))


# ---------------------------------------------------------------------------
# AC5: repeated runs and other budgets
# ---------------------------------------------------------------------------


def multi_run_case(recovered_per_run, tb_per_run=None, extra=()):
    truths = [T(f"CQ K{i}AA FN42", freq=500.0 + 100 * i) for i in range(6)]
    unl = {"native": [D(t["text"]) for t in truths], "delivered": [D(t["text"]) for t in truths]}
    passes = [(0, {"a.wav": unl})]
    for n in recovered_per_run:
        passes.append((1000, {"a.wav": {"native": [D(t["text"]) for t in truths[:n]],
                                        "delivered": [D(t["text"]) for t in truths[:n]]}}))
    passes.extend(extra)
    return build([("a.wav", truths)], passes)


class Runs(unittest.TestCase):
    def test_median_run_is_shown(self):
        m, r = multi_run_case([4, 3, 5])
        rep = live_recall.score(m, r)
        self.assertEqual(rep["recall"]["runs"], [4, 3, 5])
        self.assertEqual(rep["recall"]["recovered"], 4)
        self.assertEqual(rep["recall"]["median_run"], 0)
        text = live_recall.render_report(rep, False)
        self.assertIn("RECALL at 1000 ms  4/6  66.7%   (3 runs: 4 3 5; median run shown)", text)
        m, r = multi_run_case([1, 2, 3, 4])
        self.assertEqual(live_recall.score(m, r)["recall"]["recovered"], 2)

    def test_time_budget_range_across_runs(self):
        m, r = multi_run_case([4, 5, 5])
        rep = live_recall.score(m, r)
        self.assertEqual(rep["time_budget_range"], [1, 2])
        self.assertIn("time budget across runs: 1-2", live_recall.render_report(rep, False))

    def test_other_budget_gets_a_section(self):
        truths = [T(f"CQ K{i}AA FN42", freq=500.0 + 100 * i) for i in range(6)]
        extra = [(250, {"a.wav": {"native": [D(t["text"]) for t in truths[:2]],
                                  "delivered": [D(t["text"]) for t in truths[:2]]}})]
        m, r = multi_run_case([5], extra=extra)
        rep = live_recall.score(m, r)
        self.assertEqual(len(rep["other_budgets"]), 1)
        other = rep["other_budgets"][0]
        self.assertEqual(other["budget_ms"], 250)
        self.assertEqual(other["median"]["recovered"], 2)
        self.assertEqual(other["median"]["stages"]["time_budget"]["missed"], 4)
        text = live_recall.render_report(rep, False)
        self.assertIn("AT 250 ms   2/6  33.3%", text)
        self.assertIn("time budget 4", text)


# ---------------------------------------------------------------------------
# AC6: jt9 parser
# ---------------------------------------------------------------------------


class Parser(unittest.TestCase):
    def test_parse_plain_line(self):
        got = live_recall.parse_jt9_output("000000 -15  1.7 1497 ~  W1HFB W6TOX DM24\n")
        self.assertEqual(got, [{"snr_db": -15, "dt_s": 1.7, "freq_hz": 1497.0,
                                "text": "W1HFB W6TOX DM24", "annotations": []}])

    def test_parse_moves_annotations(self):
        got = live_recall.parse_jt9_output(
            "000001 -21  0.2  500 ~  CQ KB8CR EM79                       ? a1\n"
            "000001 -21  0.3 2600 ~  CQ HB9EVC JN47                        a1\n"
            "180245  -2 -0.0  754 ~  CQ UW5EJX/MM\n"
        )
        self.assertEqual([(t["text"], t["annotations"]) for t in got],
                         [("CQ KB8CR EM79", ["?", "a1"]), ("CQ HB9EVC JN47", ["a1"]),
                          ("CQ UW5EJX/MM", [])])
        self.assertEqual(got[2]["dt_s"], 0.0)

    def test_parse_keeps_free_text_question_mark(self):
        # PAN-675: jt9 writes its `?` only with an `aN` token; a free-text `?` stays.
        line = "000001  -8  0.0 1500 ~  WHO IS THAT ?"
        for text in (line + "\n", line + " " * 30 + "\n"):
            got = live_recall.parse_jt9_output(text)
            self.assertEqual([(t["text"], t["annotations"]) for t in got],
                             [("WHO IS THAT ?", [])], repr(text))

    def test_split_matches_pan607_rule(self):
        # Same split as pancetta-research's `split_jt9_annotations` (PAN-607).
        glued = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"
        cases = [
            ("CQ HB9EVC JN47 a1", "CQ HB9EVC JN47", ["a1"]),
            (glued + "? a1", glued, ["?", "a1"]),
            ("CQ K1ABC A1", "CQ K1ABC A1", []),
            ("?", "?", []),
            ("? a1", "", ["?", "a1"]),
            ("WHO IS THAT ? ?", "WHO IS THAT ? ?", []),
        ]
        for message, text, annotations in cases:
            self.assertEqual(live_recall.split_annotations(message), (text, annotations),
                             message)
        self.assertEqual(live_recall.parse_jt9_output("000001 -21  0.2  500 ~  ? a1\n"), [])

    def test_parse_ignores_non_decode_lines(self):
        text = ("<DecodeFinished>   0   5        0\n\n"
                "some diagnostic text\n"
                "000000  -3  0.1 1200 +  CQ FT4 LINE\n"
                "000000  -3  0.1 1200 ~  CQ K1ABC FN42\n")
        got = live_recall.parse_jt9_output(text)
        self.assertEqual([t["text"] for t in got], ["CQ K1ABC FN42"])

    def test_parse_real_jt9_output_fixture(self):
        with open(os.path.join(FIXTURES, "000000_000001.jt9.txt")) as f:
            got = live_recall.parse_jt9_output(f.read())
        self.assertEqual(len(got), 5)
        self.assertEqual(got[0]["text"], "CQ KB8CR EM79")
        self.assertEqual(got[0]["annotations"], ["?", "a1"])
        self.assertEqual(sum(1 for t in got if t["annotations"]), 4)
        with open(os.path.join(FIXTURES, "181201_180245.jt9.txt")) as f:
            rtty = live_recall.parse_jt9_output(f.read())
        self.assertEqual(len(rtty), 22)
        self.assertIn("KV4ZY NX8G 539 OH", [t["text"] for t in rtty])
        self.assertIn("CQ UW5EJX/MM", [t["text"] for t in rtty])


# ---------------------------------------------------------------------------
# AC7: truth import
# ---------------------------------------------------------------------------


def live_manifest(windows):
    return {"schema": 1, "kind": "pancetta-live-air-set", "name": "t",
            "description": "test set", "station": "test", "band": "20m", "protocol": "ft8",
            "wav_root": None, "where_to_find": "test", "jt9": None,
            "windows": [{"slot_utc": slot, "file": name, "expected_jt9_count": expected,
                         "status": "pending", "sha256": None, "samples": None,
                         "jt9_count": None, "truth": None}
                        for slot, name, expected in windows]}


class Truth(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = self.tmp.name
        self.bin = os.path.join(self.root, "bin")
        self.tools = os.path.join(self.root, "tools")
        self.wavs = os.path.join(self.root, "wavs")
        for d in (self.bin, self.tools, self.wavs):
            os.makedirs(d)
        self.jt9 = os.path.join(self.bin, "jt9")
        write_exe(self.jt9, FAKE_JT9)
        self.ft8code = os.path.join(self.tools, "ft8code")
        write_exe(self.ft8code, FAKE_FT8CODE)
        self.manifest = os.path.join(self.root, "set.manifest.json")

    def tearDown(self):
        self.tmp.cleanup()

    def write_manifest(self, windows):
        with open(self.manifest, "w") as f:
            json.dump(live_manifest(windows), f)

    def read_manifest(self):
        with open(self.manifest) as f:
            return json.load(f)

    def truth(self, *extra):
        return call(["truth", "--manifest", self.manifest, "--wav-dir", self.wavs, *extra])

    def test_truth_runs_jt9_in_empty_cwd_with_absolute_path(self):
        self.write_manifest([("2026-12-05T23:53:00Z", "ft8_20261205_235313_20m.wav", None)])
        write_wav(os.path.join(self.wavs, "ft8_20261205_235313_20m.wav"))
        log = os.path.join(self.root, "jt9.log")
        os.environ["FAKE_JT9_LOG"] = log
        old = os.getcwd()
        os.chdir(self.root)
        try:
            code, out, err = call(["truth", "--manifest", self.manifest, "--wav-dir", "wavs",
                                   "--jt9", self.jt9, "--ft8code", self.ft8code])
        finally:
            os.chdir(old)
            del os.environ["FAKE_JT9_LOG"]
        self.assertEqual(code, 0, err)
        cwd, wav = read_text(log).strip().split("\t")
        self.assertTrue(os.path.isabs(wav))
        self.assertEqual(os.path.realpath(wav),
                         os.path.realpath(os.path.join(self.wavs, "ft8_20261205_235313_20m.wav")))
        self.assertNotEqual(os.path.realpath(cwd), os.path.realpath(self.root))
        self.assertFalse(os.path.exists(cwd), "jt9 scratch directory should be removed")
        w = self.read_manifest()["windows"][0]
        self.assertEqual((w["status"], w["jt9_count"]), ("imported", 2))

    def test_truth_records_identity_and_types(self):
        self.write_manifest([("2026-12-05T23:53:00Z", "ft8_20261205_235313_20m.wav", None)])
        path = os.path.join(self.wavs, "ft8_20261205_235313_20m.wav")
        write_wav(path, frames=1500)
        code, out, err = self.truth("--jt9", self.jt9, "--ft8code", self.ft8code,
                                    "--jt9-label", "wsjtx test")
        self.assertEqual(code, 0, err)
        m = self.read_manifest()
        sha = sha_of
        self.assertEqual(m["jt9"]["args"], ["-8", "-d", "3"])
        self.assertEqual(m["jt9"]["binary_sha256"], sha(self.jt9))
        self.assertEqual(m["jt9"]["ft8code_sha256"], sha(self.ft8code))
        self.assertEqual(m["jt9"]["label"], "wsjtx test")
        self.assertRegex(m["jt9"]["imported_at"], r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$")
        w = m["windows"][0]
        self.assertEqual(w["sha256"], sha(path))
        self.assertEqual(w["samples"], 1500)
        self.assertEqual(w["truth"][0], {"snr_db": -12, "dt_s": 0.6, "freq_hz": 1497.0,
                                         "text": "CQ K1ABC FN42", "annotations": [],
                                         "i3n3": "1.", "type_name": "Standard msg"})
        self.assertEqual((w["truth"][1]["text"], w["truth"][1]["annotations"]),
                         ("KV4ZY NX8G 539 OH", ["?", "a1"]))
        self.assertEqual((w["truth"][1]["i3n3"], w["truth"][1]["type_name"]), ("3.", "ARRL RTTY Roundup"))
        # The real ft8code format, with a single space before the type name.
        line = " 1. K1ABC W9XYZ 6A WI                    K1ABC W9XYZ 6A WI                        0.3 ARRL Field Day"
        self.assertEqual(live_recall.parse_ft8code_output(line), ("0.3", "ARRL Field Day"))

    def test_slot_match_floors_emit_time(self):
        self.write_manifest([("2026-12-05T23:53:00Z", "ft8_20261205_235313_20m.wav", None),
                             ("2026-12-05T23:53:30Z", "ft8_20261205_235343_20m.wav", None)])
        # Emit time jittered by one second: still floors to 23:53:00, not 23:53:30.
        write_wav(os.path.join(self.wavs, "ft8_20261205_235314_20m.wav"))
        code, out, err = self.truth("--jt9", self.jt9)
        self.assertEqual(code, 0, err)
        ws = self.read_manifest()["windows"]
        self.assertEqual([w["status"] for w in ws], ["imported", "no_recording"])
        self.assertEqual(ws[0]["file"], "ft8_20261205_235313_20m.wav")
        self.assertEqual(live_recall.emit_slot("ft8_20261205_235328_20m.wav"),
                         datetime.datetime(2026, 12, 5, 23, 53, 15))

    def test_slot_match_keeps_the_band(self):
        self.write_manifest([("2026-12-05T23:53:00Z", "ft8_20261205_235313_20m.wav", None)])
        # Same slot, another band: never stands in for the 20m window.
        write_wav(os.path.join(self.wavs, "ft8_20261205_235312_40m.wav"))
        code, out, err = self.truth("--jt9", self.jt9)
        self.assertEqual(code, 0, err)
        self.assertEqual(self.read_manifest()["windows"][0]["status"], "no_recording")

    def test_reimport_keeps_truth_without_recording(self):
        self.write_manifest([("2026-12-05T23:53:00Z", "ft8_20261205_235313_20m.wav", None)])
        path = os.path.join(self.wavs, "ft8_20261205_235313_20m.wav")
        write_wav(path)
        code, out, err = self.truth("--jt9", self.jt9)
        self.assertEqual(code, 0, err)
        before = self.read_manifest()["windows"][0]
        self.assertEqual(before["status"], "imported")
        os.remove(path)
        code, out, err = self.truth("--jt9", self.jt9)
        self.assertEqual(code, 0, err)
        after = self.read_manifest()["windows"][0]
        self.assertEqual(after, before)
        self.assertIn("KEPT 2026-12-05T23:53:00Z", out)

    def test_reimport_without_recordings_keeps_provenance(self):
        self.write_manifest([("2026-12-05T23:53:00Z", "ft8_20261205_235313_20m.wav", None)])
        path = os.path.join(self.wavs, "ft8_20261205_235313_20m.wav")
        write_wav(path)
        code, out, err = self.truth("--jt9", self.jt9, "--jt9-label", "first")
        self.assertEqual(code, 0, err)
        before = self.read_manifest()["jt9"]
        os.remove(path)
        code, out, err = self.truth("--jt9", self.jt9, "--ft8code", self.ft8code,
                                    "--jt9-label", "second")
        self.assertEqual(code, 0, err)
        self.assertEqual(self.read_manifest()["jt9"], before)

    def test_partial_reimport_refuses_mixed_provenance(self):
        self.write_manifest([("2026-12-05T23:53:00Z", "ft8_20261205_235313_20m.wav", None),
                             ("2026-12-05T23:53:15Z", "ft8_20261205_235328_20m.wav", None)])
        first = os.path.join(self.wavs, "ft8_20261205_235313_20m.wav")
        write_wav(first)
        write_wav(os.path.join(self.wavs, "ft8_20261205_235328_20m.wav"))
        code, out, err = self.truth("--jt9", self.jt9, "--jt9-label", "first")
        self.assertEqual(code, 0, err)
        before = read_text(self.manifest)
        os.remove(first)
        code, out, err = self.truth("--jt9", self.jt9, "--jt9-label", "second")
        self.assertEqual(code, 2)
        self.assertIn("truth would mix jt9 imports", err)
        self.assertIn("label", err)
        self.assertEqual(read_text(self.manifest), before)
        # The same jt9, ft8code and label may re-import the windows it has.
        code, out, err = self.truth("--jt9", self.jt9, "--jt9-label", "first")
        self.assertEqual(code, 0, err)
        m = self.read_manifest()
        self.assertEqual(m["jt9"]["label"], "first")
        self.assertEqual([w["status"] for w in m["windows"]], ["imported", "imported"])

    def test_manifest_refuses_escaping_paths(self):
        for bad in ("../../etc/x.wav", "/abs/x.wav", "a/../../x.wav"):
            self.write_manifest([("2026-12-05T23:53:00Z", bad, None)])
            code, out, err = self.truth("--jt9", self.jt9)
            self.assertEqual(code, 2, bad)
            self.assertIn("relative path", err)

    def test_month_shard_lookup(self):
        self.write_manifest([("2026-12-05T23:53:00Z", "ft8_20261205_235313_20m.wav", None)])
        write_wav(os.path.join(self.wavs, "2026-12", "ft8_20261205_235313_20m.wav"))
        code, out, err = self.truth("--jt9", self.jt9)
        self.assertEqual(code, 0, err)
        self.assertEqual(self.read_manifest()["windows"][0]["status"], "imported")

    def test_missing_recording_marked(self):
        self.write_manifest([("2026-12-05T23:53:00Z", "ft8_20261205_235313_20m.wav", 42)])
        code, out, err = self.truth("--jt9", self.jt9)
        self.assertEqual(code, 0, err)
        w = self.read_manifest()["windows"][0]
        self.assertEqual(w["status"], "no_recording")
        self.assertIsNone(w["truth"])
        self.assertIsNone(w["sha256"])
        self.assertEqual(w["expected_jt9_count"], 42)
        self.assertIn("NO RECORDING 2026-12-05T23:53:00Z ft8_20261205_235313_20m.wav", out)

    def test_expected_count_mismatch_printed(self):
        self.write_manifest([("2026-12-05T23:53:00Z", "ft8_20261205_235313_20m.wav", 5),
                             ("2026-12-05T23:53:15Z", "ft8_20261205_235328_20m.wav", 2)])
        write_wav(os.path.join(self.wavs, "ft8_20261205_235313_20m.wav"))
        write_wav(os.path.join(self.wavs, "ft8_20261205_235328_20m.wav"))
        code, out, err = self.truth("--jt9", self.jt9)
        self.assertEqual(code, 0, err)
        self.assertIn("MISMATCH 2026-12-05T23:53:00Z expected 5 got 2", out)
        self.assertNotIn("MISMATCH 2026-12-05T23:53:15Z", out)

    def test_rejects_non_12k_or_stereo_wav(self):
        self.write_manifest([("2026-12-05T23:53:00Z", "ft8_20261205_235313_20m.wav", None)])
        path = os.path.join(self.wavs, "ft8_20261205_235313_20m.wav")
        write_wav(path, rate=8000)
        code, out, err = self.truth("--jt9", self.jt9)
        self.assertEqual(code, 2)
        self.assertIn("ft8_20261205_235313_20m.wav", err)
        self.assertIn("not 12 kHz mono 16-bit", err)
        os.remove(path)
        write_wav(path, channels=2)
        code, out, err = self.truth("--jt9", self.jt9)
        self.assertEqual(code, 2)
        self.assertIn("ft8_20261205_235313_20m.wav", err)

    def test_jt9_output_dir_replaces_jt9(self):
        self.write_manifest([("2026-12-05T23:53:00Z", "ft8_20261205_235313_20m.wav", None)])
        write_wav(os.path.join(self.wavs, "ft8_20261205_235313_20m.wav"))
        outdir = os.path.join(self.root, "jt9out")
        os.makedirs(outdir)
        with open(os.path.join(FIXTURES, "000000_000001.jt9.txt")) as src, \
                open(os.path.join(outdir, "ft8_20261205_235313_20m.txt"), "w") as dst:
            dst.write(src.read())
        code, out, err = self.truth("--jt9-output-dir", outdir, "--ft8code", self.ft8code)
        self.assertEqual(code, 0, err)
        m = self.read_manifest()
        self.assertIsNone(m["jt9"]["binary_sha256"])
        self.assertEqual(m["jt9"]["source"], "jt9-output-dir")
        w = m["windows"][0]
        self.assertEqual(w["jt9_count"], 5)
        self.assertEqual(w["truth"][0]["i3n3"], "1.")

    def test_truth_keeps_free_text_question_mark(self):
        # PAN-675: the manifest stores a free-text `?` as text, and an AP `? aN` as annotations.
        self.write_manifest([("2026-12-05T23:53:00Z", "ft8_20261205_235313_20m.wav", None)])
        write_wav(os.path.join(self.wavs, "ft8_20261205_235313_20m.wav"))
        outdir = os.path.join(self.root, "jt9out")
        os.makedirs(outdir)
        with open(os.path.join(outdir, "ft8_20261205_235313_20m.txt"), "w") as dst:
            dst.write("000001  -8  0.0 1500 ~  WHO IS THAT ?\n"
                      "000001 -21  0.2  500 ~  CQ KB8CR EM79                       ? a1\n"
                      "<DecodeFinished>   0   2        0\n")
        code, out, err = self.truth("--jt9-output-dir", outdir, "--ft8code", self.ft8code)
        self.assertEqual(code, 0, err)
        w = self.read_manifest()["windows"][0]
        self.assertEqual(w["jt9_count"], 2)
        self.assertEqual([(t["text"], t["annotations"]) for t in w["truth"]],
                         [("WHO IS THAT ?", []), ("CQ KB8CR EM79", ["?", "a1"])])

    def test_ft8code_defaults_next_to_jt9(self):
        self.write_manifest([("2026-12-05T23:53:00Z", "ft8_20261205_235313_20m.wav", None)])
        write_wav(os.path.join(self.wavs, "ft8_20261205_235313_20m.wav"))
        code, out, err = self.truth("--jt9", self.jt9)
        self.assertEqual(code, 0, err)
        self.assertIsNone(self.read_manifest()["windows"][0]["truth"][0]["i3n3"])
        write_exe(os.path.join(self.bin, "ft8code"), FAKE_FT8CODE)
        code, out, err = self.truth("--jt9", self.jt9)
        self.assertEqual(code, 0, err)
        m = self.read_manifest()
        self.assertEqual([t["i3n3"] for t in m["windows"][0]["truth"]], ["1.", "3."])
        self.assertIsNotNone(m["jt9"]["ft8code_sha256"])


# ---------------------------------------------------------------------------
# AC8: the committed sets and `list`
# ---------------------------------------------------------------------------

TICKET_COUNTS = {
    "235313": 42, "235328": 34, "235343": 36, "235358": 36, "235413": 40, "235428": 37,
    "235443": 37, "235458": 42, "235513": 33, "235528": 38, "235543": 34, "235558": 38,
    "235613": 32, "235628": 37, "235643": 41, "235713": 32,
}


class ListAndSets(unittest.TestCase):
    def test_live_set_has_the_20_slots_and_ticket_counts(self):
        with open(LIVE_SET) as f:
            m = json.load(f)
        self.assertEqual(m["name"], "ft8_20m_20261205_2353")
        ws = m["windows"]
        self.assertEqual(len(ws), 20)
        start = datetime.datetime(2026, 12, 5, 23, 53, 0)
        for i, w in enumerate(ws):
            slot = start + datetime.timedelta(seconds=15 * i)
            self.assertEqual(w["slot_utc"], slot.strftime("%Y-%m-%dT%H:%M:%SZ"))
            emit = (slot + datetime.timedelta(seconds=13)).strftime("%H%M%S")
            self.assertEqual(w["file"], f"ft8_20261205_{emit}_20m.wav")
            self.assertEqual(w["expected_jt9_count"], TICKET_COUNTS.get(emit))
            self.assertEqual(w["status"], "pending")
        self.assertEqual(sum(w["expected_jt9_count"] or 0 for w in ws), 589)
        nulls = [w["slot_utc"] for w in ws if w["expected_jt9_count"] is None]
        self.assertEqual(nulls, ["2026-12-05T23:56:45Z", "2026-12-05T23:57:15Z",
                                 "2026-12-05T23:57:30Z", "2026-12-05T23:57:45Z"])

    def test_list_prints_truth_decodes_for_imported_window(self):
        m = live_manifest([("2026-12-05T23:53:00Z", "ft8_20261205_235313_20m.wav", 42),
                           ("2026-12-05T23:53:15Z", "ft8_20261205_235328_20m.wav", 34)])
        w = m["windows"][0]
        w.update({"status": "imported", "sha256": "ab" * 32, "samples": 162000, "jt9_count": 1,
                  "truth": [T("CQ KB8CR EM79", freq=500.0, dt=0.7, snr=-21, ann=("?", "a1"))]})
        with tempfile.TemporaryDirectory() as tmp:
            p = os.path.join(tmp, "m.json")
            dump_json(p, m)
            code, out, _ = call(["list", "--manifest", p])
        self.assertEqual(code, 0)
        self.assertIn("windows 2: 1 imported, 1 pending, 0 no recording", out)
        self.assertRegex(out, r"2026-12-05 23:53:00\s+ft8_20261205_235313_20m\.wav\s+imported\s+162000\s+1\s+42")
        self.assertRegex(out, r"\n\s+-21\s+0\.7\s+500\s+CQ KB8CR EM79\s+\? a1\s+1\.")
        self.assertRegex(out, r"2026-12-05 23:53:15\s+ft8_20261205_235328_20m\.wav\s+pending\s+-\s+-\s+34")
        self.assertNotIn("truth not imported yet", out)

    def test_list_prints_import_hint_when_pending(self):
        code, out, _ = call(["list", "--manifest", LIVE_SET])
        self.assertEqual(code, 0)
        self.assertIn("set ft8_20m_20261205_2353: sophon, 20m FT8, 2026-12-05 23:53Z-23:57Z (PAN-533)", out)
        self.assertIn("windows 20: 0 imported, 20 pending, 0 no recording", out)
        self.assertIn("expected jt9 decodes from the ticket: 589 over 16 windows", out)
        self.assertIn("truth not imported yet: run on a host with the recordings", out)
        self.assertIn("python3 scripts/live_recall.py truth --manifest", out)
        self.assertRegex(out, r"2026-12-05 23:57:45\s+ft8_20261205_235758_20m\.wav\s+pending")

    def test_committed_manifests_are_path_free(self):
        paths = sorted(glob.glob(os.path.join(REPO, "research", "corpus", "live-air", "*.manifest.json")))
        self.assertGreaterEqual(len(paths), 2)

        def strings(node):
            if isinstance(node, str):
                yield node
            elif isinstance(node, dict):
                for k, v in node.items():
                    yield k
                    yield from strings(v)
            elif isinstance(node, list):
                for v in node:
                    yield from strings(v)

        for p in paths:
            with open(p) as f:
                m = json.load(f)
            for s in strings(m):
                self.assertFalse(s.startswith("/") or s.startswith("~"), f"{p}: {s!r}")
                self.assertIsNone(re.match(r"^[A-Za-z]:[\\/]", s), f"{p}: {s!r}")
                self.assertNotIn(".pancetta/recordings", s, f"{p}: {s!r}")


# ---------------------------------------------------------------------------
# Phase 4: score and run commands
# ---------------------------------------------------------------------------


class ScoreCommand(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.mp = os.path.join(self.tmp.name, "m.json")
        self.rp = os.path.join(self.tmp.name, "r.json")
        self.jp = os.path.join(self.tmp.name, "report.json")

    def tearDown(self):
        self.tmp.cleanup()

    def dump(self, m, r):
        dump_json(self.mp, m)
        dump_json(self.rp, r)

    def mixed(self):
        truths = [T("CQ R1R FN42", freq=500.0), T("CQ M1M FN42", freq=800.0, i3n3="3."),
                  T("CQ D1D FN42", freq=1400.0), T("CQ C1C FN42", freq=1700.0)]
        unl = {"native": [D("CQ R1R FN42"), D("CQ M1M FN42")],
               "delivered": [D("CQ R1R FN42")]}
        head = {"native": [D("CQ R1R FN42"), D("CQ M1M FN42")], "delivered": [D("CQ R1R FN42")]}
        return one_window(truths, unl, head, {"native_candidates": [C(1400.0, 1.0)]})

    def test_json_report_lists_every_truth_outcome(self):
        self.dump(*self.mixed())
        code, out, err = call(["score", "--manifest", self.mp, "--run", self.rp, "--json", self.jp])
        self.assertEqual(code, 0, err)
        rep = json.loads(read_text(self.jp))
        self.assertEqual((rep["schema"], rep["kind"]), (1, "pancetta-live-recall-report"))
        self.assertEqual(len(rep["truths"]), 4)
        self.assertEqual([t["outcome"] for t in rep["truths"]],
                         ["recovered", "merge", "decode", "candidate_search"])
        self.assertEqual([t["rejected_type"] for t in rep["truths"]], [False, True, False, False])
        for t in rep["truths"]:
            self.assertIn(t["outcome"], ("recovered", "merge", "time_budget", "decode", "candidate_search"))

    def test_json_report_has_unlimited_split(self):
        self.dump(*self.mixed())
        call(["score", "--manifest", self.mp, "--run", self.rp, "--json", self.jp])
        u = json.loads(read_text(self.jp))["unlimited"]
        self.assertEqual((u["recovered"], u["total"]), (1, 4))
        self.assertEqual(set(u["stages"]), {"merge", "decode", "candidate_search"})
        self.assertEqual(u["stages"]["merge"], {"missed": 1, "rejected_type": 1})
        self.assertEqual(u["stages"]["decode"], {"missed": 1, "rejected_type": 0})
        self.assertEqual(u["stages"]["candidate_search"], {"missed": 1, "rejected_type": 0})

    def test_misses_listing(self):
        self.dump(*self.mixed())
        code, out, _ = call(["score", "--manifest", self.mp, "--run", self.rp, "--misses"])
        self.assertEqual(code, 0)
        self.assertIn('MISS candidate_search a.wav -10 dB 0.5 s 1700 Hz "CQ C1C FN42" 1.', out)
        self.assertIn('MISS merge a.wav -10 dB 0.5 s 800 Hz "CQ M1M FN42" 3.', out)
        self.assertNotIn('"CQ R1R FN42"', out.split("PER WINDOW")[1])

    def test_score_refuses_run_without_unlimited_or_candidates(self):
        m, r = self.mixed()
        r["passes"] = [p for p in r["passes"] if p["budget_ms"] != 0]
        self.dump(m, r)
        code, out, err = call(["score", "--manifest", self.mp, "--run", self.rp])
        self.assertEqual(code, 2)
        self.assertIn("no unlimited pass", err)
        m, r = self.mixed()
        r["candidates"] = None
        self.dump(m, r)
        code, out, err = call(["score", "--manifest", self.mp, "--run", self.rp])
        self.assertEqual(code, 2)
        self.assertIn("--candidates", err)

    def test_score_refuses_single_leg_run(self):
        for mode in ("native", "ref", None):
            m, r = self.mixed()
            r["config"]["mode"] = mode
            self.dump(m, r)
            code, out, err = call(["score", "--manifest", self.mp, "--run", self.rp])
            self.assertEqual(code, 2, mode)
            self.assertIn("not the shipped pipeline", err)
            self.assertIn("--mode prod", err)

    def test_score_refuses_unknown_window_sha(self):
        m, r = self.mixed()
        r["recordings"][0]["sha256"] = "deadbeef"
        self.dump(m, r)
        code, out, err = call(["score", "--manifest", self.mp, "--run", self.rp])
        self.assertEqual(code, 2)
        self.assertIn("deadbeef", err)
        self.assertIn("not an imported window", err)

    def test_score_refuses_run_decoded_on_other_geometry(self):
        # opt_profile --window production over a 180,000-sample recording:
        # same file sha256, but only 162,000 samples decoded.
        m, r = self.mixed()
        r["recordings"][0]["decoded_samples"] = 162000
        self.dump(m, r)
        code, out, err = call(["score", "--manifest", self.mp, "--run", self.rp])
        self.assertEqual(code, 2)
        self.assertIn("decoded 162000 samples", err)
        self.assertIn("180000", err)
        self.assertIn("--window recorded", err)

    def test_candidate_pass_mismatch_warns(self):
        m, r = self.mixed()
        r["candidates"][0]["native_texts"] = ["CQ R1R FN42"]
        rep = live_recall.score(m, r)
        self.assertIn("WARNING candidate pass native texts differ from the unlimited pass on a.wav",
                      live_recall.render_report(rep, False))
        m, r = self.mixed()
        self.assertNotIn("WARNING candidate pass", live_recall.render_report(live_recall.score(m, r), False))

    def test_no_imported_windows_exits_2(self):
        code, out, err = call(["score", "--manifest", LIVE_SET, "--run", self.rp])
        self.assertEqual(code, 2)
        self.assertIn("no imported windows in ft8_20m_20261205_2353; run 'live_recall.py truth' "
                      "on a host that has the recordings", err)


class RunCommand(unittest.TestCase):
    def test_run_dry_run_plans_build_and_collector_args(self):
        with tempfile.TemporaryDirectory() as tmp:
            wavs = os.path.join(tmp, "wavs")
            path = os.path.join(wavs, "ft8_20261205_235313_20m.wav")
            write_wav(path)
            m = live_manifest([("2026-12-05T23:53:00Z", "ft8_20261205_235313_20m.wav", None)])
            sha = sha_of(path)
            m["windows"][0].update({"status": "imported", "sha256": sha, "samples": 1200,
                                    "jt9_count": 0, "truth": []})
            mp = os.path.join(tmp, "m.json")
            dump_json(mp, m)
            code, out, err = call(["run", "--manifest", mp, "--wav-dir", wavs, "--threads", "3", "--dry-run"])
            self.assertEqual(code, 0, err)
            self.assertIn("cargo build --release -p pancetta-ft8 --example opt_profile", out)
            self.assertIn("--corpus '<stage>' --protocol ft8 --window recorded --station-preset deep "
                          "--budgets unlimited,1000,1000,1000 --candidates --threads 3 --json", out)
            code, out, err = call(["run", "--manifest", mp, "--wav-dir", wavs, "--preset", "standard",
                                   "--repeat", "2", "--threads", "1", "--opt-profile", "/x/opt_profile",
                                   "--dry-run"])
            self.assertEqual(code, 0, err)
            self.assertIn("--station-preset standard --budgets unlimited,250,250", out)
            self.assertNotIn("cargo build", out)
            # A WAV whose sha256 differs from the manifest is refused, naming file and expected hash.
            m["windows"][0]["sha256"] = "00" * 32
            dump_json(mp, m)
            code, out, err = call(["run", "--manifest", mp, "--wav-dir", wavs, "--dry-run"])
            self.assertEqual(code, 2)
            self.assertIn("ft8_20261205_235313_20m.wav", err)
            self.assertIn("00" * 32, err)


if __name__ == "__main__":
    unittest.main()

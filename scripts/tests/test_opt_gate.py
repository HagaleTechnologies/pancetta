"""Standard-library unit tests for scripts/opt_gate.py (PAN-582).

Run: python3 -I -m unittest discover -s scripts/tests -p 'test_opt_gate.py'
"""

import json
import os
import subprocess
import sys
import tempfile
import unittest

SCRIPT = os.path.join(os.path.dirname(__file__), "..", "opt_gate.py")
REPO = os.path.join(os.path.dirname(__file__), "..", "..")

if REPO not in sys.path:
    sys.path.insert(0, REPO)

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
import opt_gate  # noqa: E402


def entry(text, snr, freq, dt=0.5):
    return {"text": text, "snr_db": snr, "freq_hz": freq, "dt_s": dt}


def window(path="jtdx/190227_155815.wav", reference=(), native=(), delivered=()):
    return {
        "path": path,
        "decoded_samples": 180000,
        "reference": list(reference),
        "native": list(native),
        "delivered": list(delivered),
        "reference_ms": 20.0,
        "native_ms": 3000.0,
        "wall_ms": 3000.0,
        "cpu_ms": 3100.0,
        "instructions": None,
        "budget_exhausted": False,
        "passes_run": 1,
        "stages": [
            ["S1-floor", 100, 4, 0],
            ["fft-fallback", 12, 17000, 58],
            ["S4-cross-cycle", 8, 1, 0],
        ],
    }


def run_file(
    label="base",
    revision="e5095a146d84977c18b277864199c8718b5d6e85",
    budgets=(0,),
    windows=None,
    recordings=None,
    host=None,
    ldpc=100,
    collector_id="same",
    counters=None,
):
    if windows is None:
        windows = [window()]
    passes = []
    for b in budgets:
        snap = counters if counters is not None else None
        passes.append({"budget_ms": b, "windows": windows, "counters": snap})
    if recordings is None:
        recordings = [
            {"path": "jtdx/190227_155815.wav", "sha256": "h1", "samples": 180000,
             "decoded_samples": 180000}
        ]
    return {
        "schema": 1,
        "kind": "pancetta-opt-gate-run",
        "label": label,
        "revision": revision,
        "collector_id": collector_id,
        "host": host
        or {
            "os": "linux",
            "arch": "x86_64",
            "cpu_model": "Test CPU 5950X",
            "rustc": "rustc 1.98",
            "rayon_threads": 1,
            "debug_assertions": False,
            "cpu_source": "getrusage(RUSAGE_SELF)",
            "instructions": {"available": False, "reason": "perf_event_open failed with EPERM (kernel.perf_event_paranoid = 4; 2 or lower allows user-space counting)", "multiplexed": False},
            "ft8lib_available": True,
        },
        "config": {
            "protocol": "ft8",
            "mode": "prod",
            "window": "recorded",
            "budgets_ms": list(budgets),
            "ldpc_iterations": ldpc,
            "ap_context": "default",
            "budget_anchor": "dispatch",
            "counters": "unavailable",
        },
        "recordings": recordings,
        "passes": passes,
    }


class Gate(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.base_path = os.path.join(self.tmp.name, "base.json")
        self.head_path = os.path.join(self.tmp.name, "head.json")
        with open(self.base_path, "w") as f:
            json.dump(run_file(label="base"), f)
        with open(self.head_path, "w") as f:
            json.dump(run_file(label="head"), f)

    def tearDown(self):
        self.tmp.cleanup()

    def compare(self, extra=()):
        out = subprocess.run(
            [sys.executable, SCRIPT, "compare", "--base", self.base_path,
             "--head", self.head_path, *extra],
            capture_output=True,
            text=True,
            cwd=REPO,
        )
        return out

    def test_identical_results_pass(self):
        out = self.compare()
        self.assertEqual(out.returncode, 0, out.stderr + out.stdout)
        self.assertIn("RESULT: PASS", out.stdout)
        self.assertIn("unlimited reference, native and delivered sets match", out.stdout)
        self.assertIn("lost 0  gained 0", out.stdout)
        self.assertIn("max |dSNR| 0.00 dB, max |dfreq| 0.00 Hz", out.stdout)

    def test_lost_delivered_decode_fails_and_is_named(self):
        delivered = [
            entry("IE2JUO ZP1EUJ R HL33", -12.7, 2615.6),
            entry("W0RSJ EA3BMU RR73", -5.0, 800.0),
        ]
        base = run_file(label="base", windows=[window(delivered=delivered)])
        head = run_file(
            label="head",
            windows=[window(delivered=delivered[1:])],
        )
        with open(self.base_path, "w") as f:
            json.dump(base, f)
        with open(self.head_path, "w") as f:
            json.dump(head, f)
        out = self.compare()
        self.assertEqual(out.returncode, 1, out.stdout + out.stderr)
        self.assertIn("RESULT: FAIL", out.stdout)
        self.assertIn("LOST", out.stdout)
        self.assertIn("delivered", out.stdout)
        self.assertIn("jtdx/190227_155815.wav", out.stdout)
        self.assertIn('"IE2JUO ZP1EUJ R HL33"', out.stdout)

    def test_run_files_with_live_recall_fields_compare(self):
        # PAN-533: `--station-preset` and `--candidates` add config keys and a
        # top-level `candidates` section; the gate compares such runs normally.
        def with_live_recall_fields(label):
            data = run_file(label=label)
            data["config"]["station_preset"] = "deep"
            data["config"]["station_preset_budget_ms"] = 1000
            data["config"]["decoder_overrides"] = {
                "fine_sync_enabled": False,
                "impulse_robust_llr": 6.0,
                "max_decode_passes": 1,
                "time_varying_subtraction_enabled": False,
            }
            data["candidates"] = [
                {
                    "path": "jtdx/190227_155815.wav",
                    "sha256": "h1",
                    "native_candidates": [
                        {"freq_hz": 1494.0, "dt_s": 1.3, "sync_score": 4.2,
                         "decoded": True, "pass": 1}
                    ],
                    "native_raw_candidates": 4761,
                    "native_texts": ["YD1GNL UA8CW MO07"],
                    "ft8lib_seeds": [{"freq_hz": 1494.0, "dt_s": 1.46, "score": 31}],
                }
            ]
            return data

        with open(self.base_path, "w") as f:
            json.dump(with_live_recall_fields("base"), f)
        with open(self.head_path, "w") as f:
            json.dump(with_live_recall_fields("head"), f)
        out = self.compare()
        self.assertEqual(out.returncode, 0, out.stderr + out.stdout)
        self.assertIn("RESULT: PASS", out.stdout)
        self.assertIn("unlimited reference, native and delivered sets match", out.stdout)

    def test_snr_shift_over_tolerance_fails(self):
        base_msg = [entry("CQ RT4S LO36", 1.0, 400.0)]
        head_msg = [entry("CQ RT4S LO36", 4.76, 400.0)]
        base = run_file(label="base", windows=[window(reference=base_msg)])
        head = run_file(label="head", windows=[window(reference=head_msg)])
        with open(self.base_path, "w") as f:
            json.dump(base, f)
        with open(self.head_path, "w") as f:
            json.dump(head, f)
        out = self.compare()
        self.assertEqual(out.returncode, 1, out.stdout)
        self.assertIn("SHIFT", out.stdout)
        self.assertIn("SNR +3.76 dB (limit 0.10)", out.stdout)
        self.assertIn("reference", out.stdout)
        self.assertIn('"CQ RT4S LO36"', out.stdout)

    def test_snr_shift_within_tolerance_passes(self):
        base_msg = [entry("CQ RT4S LO36", 1.0, 400.0)]
        head_msg = [entry("CQ RT4S LO36", 1.1, 400.0)]
        base = run_file(label="base", windows=[window(reference=base_msg)])
        head = run_file(label="head", windows=[window(reference=head_msg)])
        with open(self.base_path, "w") as f:
            json.dump(base, f)
        with open(self.head_path, "w") as f:
            json.dump(head, f)
        out = self.compare()
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertIn("RESULT: PASS", out.stdout)

    def test_frequency_shift_fails(self):
        base_msg = [entry("W0RSJ EA3BMU RR73", -5.0, 800.0)]
        head_msg = [entry("W0RSJ EA3BMU RR73", -5.0, 800.5)]
        base = run_file(label="base", windows=[window(native=base_msg)])
        head = run_file(label="head", windows=[window(native=head_msg)])
        with open(self.base_path, "w") as f:
            json.dump(base, f)
        with open(self.head_path, "w") as f:
            json.dump(head, f)
        out = self.compare()
        self.assertEqual(out.returncode, 1, out.stdout)
        self.assertIn("SHIFT", out.stdout)
        self.assertIn("freq +0.50 Hz (limit 0.10)", out.stdout)

    def test_native_only_loss_fails(self):
        native_msg = [entry("VO1AE KA3KQO FM29", -10.0, 300.0)]
        base = run_file(label="base", windows=[window(native=native_msg)])
        head = run_file(label="head", windows=[window(native=[])])
        with open(self.base_path, "w") as f:
            json.dump(base, f)
        with open(self.head_path, "w") as f:
            json.dump(head, f)
        out = self.compare()
        self.assertEqual(out.returncode, 1, out.stdout)
        self.assertIn("LOST", out.stdout)
        self.assertIn("native", out.stdout)
        self.assertIn('"VO1AE KA3KQO FM29"', out.stdout)

    def test_reference_only_loss_fails(self):
        ref_msg = [entry("I07OGE LC1TVY EI22", -13.0, 500.0)]
        base = run_file(label="base", windows=[window(reference=ref_msg)])
        head = run_file(label="head", windows=[window(reference=[])])
        with open(self.base_path, "w") as f:
            json.dump(base, f)
        with open(self.head_path, "w") as f:
            json.dump(head, f)
        out = self.compare()
        self.assertEqual(out.returncode, 1, out.stdout)
        self.assertIn("LOST", out.stdout)
        self.assertIn("reference", out.stdout)
        self.assertIn('"I07OGE LC1TVY EI22"', out.stdout)

    def test_gained_decode_reported_not_failed(self):
        gained = [entry("K1ABC W9XYZ FN20", 3.0, 700.0)]
        head = run_file(label="head", windows=[window(delivered=gained)])
        with open(self.head_path, "w") as f:
            json.dump(head, f)
        out = self.compare()
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn("gained 1", out.stdout)
        self.assertIn("GAINED", out.stdout)
        self.assertIn('"K1ABC W9XYZ FN20"', out.stdout)
        self.assertIn("RESULT: PASS", out.stdout)

    def test_duplicate_texts_matched_by_frequency_order(self):
        # The same text twice in one recording: keyed in frequency order,
        # so a frequency swap is a shift on the shared decodes.
        base_dups = [
            entry("CQ RT4S LO36", 1.0, 400.0),
            entry("CQ RT4S LO36", 2.0, 500.0),
        ]
        head_dups = [
            entry("CQ RT4S LO36", 1.0, 500.0),
            entry("CQ RT4S LO36", 2.0, 400.0),
        ]
        base = run_file(label="base", windows=[window(reference=base_dups)])
        head = run_file(label="head", windows=[window(reference=head_dups)])
        with open(self.base_path, "w") as f:
            json.dump(base, f)
        with open(self.head_path, "w") as f:
            json.dump(head, f)
        out = self.compare()
        self.assertEqual(out.returncode, 1, out.stdout)
        self.assertIn("SHIFT", out.stdout)
        # No lost/gained: both occurrences exist on both sides.
        self.assertIn("lost 0  gained 0", out.stdout)

class Accept(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.base_path = os.path.join(self.tmp.name, "base.json")
        self.head_path = os.path.join(self.tmp.name, "head.json")
        delivered = [
            entry("IE2JUO ZP1EUJ R HL33", -12.7, 2615.6),
            entry("W0RSJ EA3BMU RR73", -5.0, 800.0),
        ]
        with open(self.base_path, "w") as f:
            json.dump(run_file(label="base", windows=[window(delivered=delivered)]), f)
        with open(self.head_path, "w") as f:
            json.dump(run_file(label="head", windows=[window(delivered=delivered[1:])]), f)

    def tearDown(self):
        self.tmp.cleanup()

    def compare(self, extra=()):
        return subprocess.run(
            [sys.executable, SCRIPT, "compare", "--base", self.base_path,
             "--head", self.head_path, *extra],
            capture_output=True,
            text=True,
            cwd=REPO,
        )

    def test_accept_named_loss_passes(self):
        out = self.compare(["--accept", "jtdx/190227_155815.wav::IE2JUO ZP1EUJ R HL33"])
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn("RESULT: PASS (1 accepted)", out.stdout)
        self.assertIn("ACCEPTED", out.stdout)

    def test_accept_file_with_comments(self):
        accept_file = os.path.join(self.tmp.name, "accept.txt")
        with open(accept_file, "w") as f:
            f.write("# named differences to accept\n")
            f.write("jtdx/190227_155815.wav::IE2JUO ZP1EUJ R HL33\n")
            f.write("\n")
        out = self.compare(["--accept-file", accept_file])
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn("RESULT: PASS (1 accepted)", out.stdout)

    def test_stale_accept_fails(self):
        out = self.compare(["--accept", "jtdx/190227_155815.wav::NOT A REAL DECODE"])
        self.assertEqual(out.returncode, 2, out.stdout + out.stderr)
        self.assertIn("accepted difference not found", out.stdout)
        self.assertIn("NOT A REAL DECODE", out.stdout)


class Budgets(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.base_path = os.path.join(self.tmp.name, "base.json")
        self.head_path = os.path.join(self.tmp.name, "head.json")

    def tearDown(self):
        self.tmp.cleanup()

    def write(self, base, head):
        with open(self.base_path, "w") as f:
            json.dump(base, f)
        with open(self.head_path, "w") as f:
            json.dump(head, f)

    def compare(self, extra=()):
        return subprocess.run(
            [sys.executable, SCRIPT, "compare", "--base", self.base_path,
             "--head", self.head_path, *extra],
            capture_output=True,
            text=True,
            cwd=REPO,
        )

    def test_default_budgets_per_protocol(self):
        # The report renders one section per configured budget, FT8
        # defaults unlimited/1000/250 and FT4 unlimited/800/250.
        for protocol, budgets in (
            ("ft8", (0, 1000, 250)),
            ("ft4", (0, 800, 250)),
        ):
            base = run_file(label="base", budgets=budgets)
            head = run_file(label="head", budgets=budgets)
            for r in (base, head):
                r["config"]["protocol"] = protocol
            self.write(base, head)
            out = self.compare()
            self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
            self.assertIn("== unlimited (gate) ==", out.stdout)
            for b in budgets[1:]:
                self.assertIn(f"== {b} ms ==", out.stdout)
        # FT4's second budget is 800 ms, never 1000 ms.
        self.assertNotIn("== 1000 ms ==", out.stdout)

    def test_budgeted_loss_reported_not_failed(self):
        unlimited = window()
        budgeted = window(reference=[entry("KD3ACB KB9DED R-03", -12.7, 2615.6)])
        base = run_file(label="base", budgets=(0, 250))
        # First pass unlimited, second budgeted.
        base["passes"][0]["windows"] = [unlimited]
        base["passes"][1]["windows"] = [budgeted]
        head = run_file(label="head", budgets=(0, 250))
        head["passes"][0]["windows"] = [unlimited]
        head["passes"][1]["windows"] = [window()]
        self.write(base, head)
        out = self.compare()
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn("== 250 ms ==", out.stdout)
        self.assertIn("lost (in every base run, in no head run)", out.stdout)
        self.assertIn("KD3ACB KB9DED R-03", out.stdout)
        self.assertIn("RESULT: PASS", out.stdout)

    def test_budgeted_lost_means_every_base_run_no_head_run(self):
        lost = [entry("KD3ACB KB9DED R-03", -12.7, 2615.6)]
        # Present in base run 1, absent in base run 2: not "in every base
        # run", so not listed as a budgeted loss.
        base_budgeted_1 = window(reference=lost)
        base_budgeted_2 = window()
        base = run_file(label="base", budgets=(0, 250))
        head = run_file(label="head", budgets=(0, 250))
        base["passes"][1]["windows"] = [base_budgeted_1]
        head["passes"][1]["windows"] = [window()]
        # A second run on each side with the decode absent from base.
        base2 = json.loads(json.dumps(base))
        base2["passes"][1]["windows"] = [base_budgeted_2]
        head2 = json.loads(json.dumps(head))
        self.write(base, head)
        base2_path = os.path.join(self.tmp.name, "base2.json")
        head2_path = os.path.join(self.tmp.name, "head2.json")
        with open(base2_path, "w") as f:
            json.dump(base2, f)
        with open(head2_path, "w") as f:
            json.dump(head2, f)
        out = subprocess.run(
            [sys.executable, SCRIPT, "compare",
             "--base", self.base_path, base2_path,
             "--head", self.head_path, head2_path],
            capture_output=True,
            text=True,
            cwd=REPO,
        )
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn("lost (in every base run, in no head run): none", out.stdout)

    def test_budgets_without_unlimited_is_usage_error(self):
        base = run_file(label="base", budgets=(250,))
        head = run_file(label="head", budgets=(250,))
        self.write(base, head)
        out = self.compare()
        self.assertEqual(out.returncode, 2, out.stdout + out.stderr)
        self.assertIn("the gate needs the unlimited budget", out.stderr)


class Identity(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.base_path = os.path.join(self.tmp.name, "base.json")
        self.head_path = os.path.join(self.tmp.name, "head.json")
        with open(self.base_path, "w") as f:
            json.dump(run_file(label="base"), f)
        with open(self.head_path, "w") as f:
            json.dump(run_file(label="head"), f)

    def tearDown(self):
        self.tmp.cleanup()

    def rewrite_head(self, mutate):
        data = json.loads(open(self.head_path).read())
        mutate(data)
        with open(self.head_path, "w") as f:
            json.dump(data, f)

    def compare(self):
        return subprocess.run(
            [sys.executable, SCRIPT, "compare", "--base", self.base_path,
             "--head", self.head_path],
            capture_output=True,
            text=True,
            cwd=REPO,
        )

    def test_platform_mismatch_refused(self):
        self.rewrite_head(
            lambda d: d["host"].update({"os": "macos", "arch": "aarch64"})
        )
        out = self.compare()
        self.assertEqual(out.returncode, 2)
        self.assertIn("platform mismatch", out.stderr)

    def test_cpu_model_mismatch_refused(self):
        self.rewrite_head(lambda d: d["host"].update({"cpu_model": "Apple M2"}))
        out = self.compare()
        self.assertEqual(out.returncode, 2)
        self.assertIn("platform mismatch on cpu_model", out.stderr)

    def test_corpus_mismatch_refused(self):
        def mutate(d):
            d["recordings"][0]["sha256"] = "different"

        self.rewrite_head(mutate)
        out = self.compare()
        self.assertEqual(out.returncode, 2)
        self.assertIn("corpus mismatch", out.stderr)

    def test_thread_mismatch_refused(self):
        self.rewrite_head(lambda d: d["host"].update({"rayon_threads": 4}))
        out = self.compare()
        self.assertEqual(out.returncode, 2)
        self.assertIn("host mismatch on rayon_threads", out.stderr)

    def test_collector_id_mismatch_refused(self):
        self.rewrite_head(lambda d: d.update({"collector_id": "other"}))
        out = self.compare()
        self.assertEqual(out.returncode, 2)
        self.assertIn("collector id mismatch", out.stderr)

    def test_missing_or_empty_input_exit_2(self):
        missing = os.path.join(self.tmp.name, "missing.json")
        out = subprocess.run(
            [sys.executable, SCRIPT, "compare", "--base", missing, "--head", self.head_path],
            capture_output=True,
            text=True,
            cwd=REPO,
        )
        self.assertEqual(out.returncode, 2)
        self.assertIn("input missing", out.stderr)
        empty = os.path.join(self.tmp.name, "empty.json")
        with open(empty, "w") as f:
            f.write("   ")
        out = subprocess.run(
            [sys.executable, SCRIPT, "compare", "--base", empty, "--head", self.head_path],
            capture_output=True,
            text=True,
            cwd=REPO,
        )
        self.assertEqual(out.returncode, 2)
        self.assertIn("input empty", out.stderr)
        notjson = os.path.join(self.tmp.name, "notjson.json")
        with open(notjson, "w") as f:
            f.write("this is not json")
        out = subprocess.run(
            [sys.executable, SCRIPT, "compare", "--base", notjson, "--head", self.head_path],
            capture_output=True,
            text=True,
            cwd=REPO,
        )
        self.assertEqual(out.returncode, 2)
        self.assertIn("not valid JSON", out.stderr)

    def test_runs_on_one_side_must_share_revision(self):
        other = os.path.join(self.tmp.name, "base2.json")
        with open(other, "w") as f:
            json.dump(run_file(label="base", revision="0" * 40), f)
        out = subprocess.run(
            [sys.executable, SCRIPT, "compare", "--base", self.base_path, other,
             "--head", self.head_path],
            capture_output=True,
            text=True,
            cwd=REPO,
        )
        self.assertEqual(out.returncode, 2)
        self.assertIn("disagree on revision", out.stderr)

    def test_config_variant_fields_allowed(self):
        # ldpc_iterations, revision and rustc may differ between sides.
        def mutate(d):
            d["config"]["ldpc_iterations"] = 5
            d["revision"] = "1" * 40
            d["host"]["rustc"] = "rustc 1.90"

        self.rewrite_head(mutate)
        out = self.compare()
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn("ldpc base 100 / head 5", out.stdout)

    def test_bp_early_stop_may_differ_between_sides(self):
        # PAN-585: the --bp-early-stop kill switch is a config variant, like
        # ldpc_iterations; sides differing only on it pass identity.
        with open(self.base_path) as f:
            base = json.load(f)
        base["config"]["bp_early_stop"] = True
        with open(self.base_path, "w") as f:
            json.dump(base, f)

        def mutate(d):
            d["config"]["bp_early_stop"] = False

        self.rewrite_head(mutate)
        out = self.compare()
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn("RESULT: PASS", out.stdout)


class Report(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.base_path = os.path.join(self.tmp.name, "base.json")
        self.head_path = os.path.join(self.tmp.name, "head.json")
        with open(self.base_path, "w") as f:
            json.dump(run_file(label="base"), f)
        with open(self.head_path, "w") as f:
            json.dump(run_file(label="head"), f)

    def tearDown(self):
        self.tmp.cleanup()

    def compare(self, extra=()):
        return subprocess.run(
            [sys.executable, SCRIPT, "compare", "--base", self.base_path,
             "--head", self.head_path, *extra],
            capture_output=True,
            text=True,
            cwd=REPO,
        )

    def test_cost_lines_rendered(self):
        out = self.compare()
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertIn("cost per window", out.stdout)
        self.assertIn("CPU (median run)", out.stdout)
        self.assertIn("wall mean / p95", out.stdout)
        self.assertIn("instructions", out.stdout)

    def test_instructions_unavailable_rendered(self):
        out = self.compare()
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertIn(
            "instructions           unavailable: perf_event_open failed with EPERM",
            out.stdout,
        )
        self.assertIn("kernel.perf_event_paranoid = 4", out.stdout)

    def test_instructions_multiplexed_window_rendered_unavailable(self):
        # PAN-582 review: a window whose counter was multiplexed (PMU
        # overcommitted, time_running < time_enabled) carries no count and
        # the multiplexed flag. The report must not compare the remaining
        # windows' counts as a complete measurement.
        host = run_file()["host"]
        host["instructions"] = {"available": True, "reason": None, "multiplexed": False}
        clean = dict(window(), instructions=1_000_000, instructions_multiplexed=False)
        muxed = dict(window(path="jtdx/190227_155830.wav"), instructions=None,
                     instructions_multiplexed=True)
        base = run_file(label="base", host=host, windows=[clean, dict(clean)])
        head = run_file(label="head", host=host, windows=[dict(clean), muxed])
        with open(self.base_path, "w") as f:
            json.dump(base, f)
        with open(self.head_path, "w") as f:
            json.dump(head, f)
        out = self.compare()
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertIn("instructions           unavailable: multiplexed", out.stdout)
        self.assertIn("head 1 of 2 windows", out.stdout)

    def test_instructions_compared_when_no_window_multiplexed(self):
        host = run_file()["host"]
        host["instructions"] = {"available": True, "reason": None, "multiplexed": False}
        b = dict(window(), instructions=1_000_000, instructions_multiplexed=False)
        h = dict(window(), instructions=900_000, instructions_multiplexed=False)
        with open(self.base_path, "w") as f:
            json.dump(run_file(label="base", host=host, windows=[b]), f)
        with open(self.head_path, "w") as f:
            json.dump(run_file(label="head", host=host, windows=[h]), f)
        out = self.compare()
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertIn("-10.0%", out.stdout)
        self.assertNotIn("instructions           unavailable", out.stdout)

    def test_stage_table_includes_every_label(self):
        out = self.compare()
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertIn("stages (sum over windows", out.stdout)
        for label in ("S1-floor", "fft-fallback", "S4-cross-cycle"):
            self.assertIn(label, out.stdout)
        self.assertIn("(inside S1/S2; sweep trials done)", out.stdout)

    def test_counters_rendered(self):
        # --counters was requested and both sides carry snapshots: the
        # histograms render.
        counters = {
            "bp_converged_at": [0] * 256,
            "bp_not_converged": 3,
            "bp_continuations": 1,
            "sweeps_started": 21,
            "sweep_success": [[0] * 3 for _ in range(7)],
            "sweep_success_trial": [0] * 21,
        }
        counters["bp_converged_at"][4] = 7
        counters["sweep_success"][6][2] = 1
        counters["sweep_success_trial"][20] = 1
        base = run_file(label="base", counters=counters)
        head = run_file(label="head", counters=counters)
        for r in (base, head):
            r["config"]["counters"] = "on"
        with open(self.base_path, "w") as f:
            json.dump(base, f)
        with open(self.head_path, "w") as f:
            json.dump(head, f)
        # --counters is a run-subcommand flag; the compare report shows it
        # when the runs carry counters.
        out = self.compare()
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertIn("counters (base, unlimited) BP runs histogram", out.stdout)
        self.assertIn("iterations    5-8: 7", out.stdout)
        self.assertIn("not converged: 3", out.stdout)
        self.assertIn("continuation runs: 1", out.stdout)
        self.assertIn("sweep success trial ordinals: 21:1", out.stdout)
        self.assertIn("[6,2]=1", out.stdout)
        self.assertIn("sweeps started 21", out.stdout)

    def test_counters_render_failed_iterations(self):
        # PAN-585: bp_failed_iterations renders in the counters block; JSON
        # from a collector that predates it renders n/a.
        counters = {
            "bp_converged_at": [0] * 256,
            "bp_not_converged": 3,
            "bp_continuations": 1,
            "bp_failed_iterations": 412,
            "sweeps_started": 21,
            "sweep_success": [[0] * 3 for _ in range(7)],
            "sweep_success_trial": [0] * 21,
        }
        old = {k: v for k, v in counters.items() if k != "bp_failed_iterations"}
        base = run_file(label="base", counters=counters)
        head = run_file(label="head", counters=old)
        for r in (base, head):
            r["config"]["counters"] = "on"
        with open(self.base_path, "w") as f:
            json.dump(base, f)
        with open(self.head_path, "w") as f:
            json.dump(head, f)
        out = self.compare()
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        base_block = out.stdout.split("counters (base, unlimited) BP runs histogram:\n")[1]
        base_block = base_block.split("counters (head")[0]
        self.assertIn("    failed iterations: 412\n", base_block)
        head_block = out.stdout.split("counters (head, unlimited) BP runs histogram:\n")[1]
        self.assertIn("    failed iterations: n/a\n", head_block.split("sweeps started")[0])

    def test_counters_unavailable_side(self):
        counters = {
            "bp_converged_at": [0] * 256,
            "bp_not_converged": 3,
            "bp_continuations": 1,
            "sweeps_started": 21,
            "sweep_success": [[0] * 3 for _ in range(7)],
            "sweep_success_trial": [0] * 21,
        }
        base = run_file(label="base", counters=counters)
        base["config"]["counters"] = "on"
        head = run_file(label="head", counters=None)
        with open(self.base_path, "w") as f:
            json.dump(base, f)
        with open(self.head_path, "w") as f:
            json.dump(head, f)
        out = self.compare()
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertIn("counters (base, unlimited) BP runs histogram", out.stdout)
        self.assertIn("counters (head): unavailable (build lacks decode-counters)", out.stdout)

    def test_every_budget_section_has_shift_cost_stages_and_counters(self):
        # The ticket asks for the SNR difference, CPU and instructions, the
        # stage report and (behind the switch) the counters "for each
        # budget", not only the unlimited one.
        counters = {
            "bp_converged_at": [0] * 256,
            "bp_not_converged": 3,
            "bp_continuations": 1,
            "sweeps_started": 21,
            "sweep_success": [[0] * 3 for _ in range(7)],
            "sweep_success_trial": [0] * 21,
        }
        budgets = (0, 1000, 250)
        base = run_file(label="base", budgets=budgets, counters=counters)
        head = run_file(label="head", budgets=budgets, counters=counters)
        for r in (base, head):
            r["config"]["counters"] = "on"
        # A shared 1000 ms decode whose SNR moved 0.5 dB: reported, not failed.
        base["passes"][1]["windows"] = [window(delivered=[entry("CQ K1ABC FN42", -10.0, 1500.0)])]
        head["passes"][1]["windows"] = [window(delivered=[entry("CQ K1ABC FN42", -9.5, 1500.0)])]
        with open(self.base_path, "w") as f:
            json.dump(base, f)
        with open(self.head_path, "w") as f:
            json.dump(head, f)
        out = self.compare()
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn("RESULT: PASS", out.stdout)
        for b in (1000, 250):
            section = out.stdout.split(f"== {b} ms ==\n")[1].split("\n== ")[0]
            self.assertIn("shared (min/median/max over run pairs)", section)
            self.assertIn("max |dSNR|", section)
            self.assertIn("cost per window", section)
            self.assertIn("CPU (median run)", section)
            self.assertIn("wall mean / p95", section)
            self.assertIn("instructions           unavailable:", section)
            self.assertIn("stages (sum over windows", section)
            self.assertIn("S1-floor", section)
            self.assertIn(f"counters (base, {b} ms) BP runs histogram", section)
            self.assertIn(f"counters (head, {b} ms) BP runs histogram", section)
        section_1000 = out.stdout.split("== 1000 ms ==\n")[1].split("\n== ")[0]
        self.assertIn("1/1/1: max |dSNR| 0.50 dB, max |dfreq| 0.00 Hz", section_1000)

    def test_stage_table_is_the_median_run_not_the_sum(self):
        # Three runs per side; S1-floor costs 100, 300 and 200 ms in them.
        # The table shows the median run (200 ms), never the sum (600 ms).
        paths = {"base": [], "head": []}
        for side in ("base", "head"):
            for i, ms in enumerate((100, 300, 200)):
                w = window()
                w["stages"] = [["S1-floor", ms, 4, 0]]
                path = os.path.join(self.tmp.name, f"{side}.{i}.json")
                with open(path, "w") as f:
                    json.dump(run_file(label=side, windows=[w]), f)
                paths[side].append(path)
        out = subprocess.run(
            [sys.executable, SCRIPT, "compare", "--base", *paths["base"],
             "--head", *paths["head"]],
            capture_output=True,
            text=True,
            cwd=REPO,
        )
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn("per-label median over runs", out.stdout)
        row = next(line for line in out.stdout.splitlines() if "S1-floor" in line)
        tokens = row.split()
        self.assertEqual(tokens[:3], ["S1-floor", "200", "200"], row)

    def test_geometry_note_when_longer_than_station_window(self):
        out = self.compare()
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertIn(
            "note: the station decodes 162000-sample FT8 windows; "
            "--window production matches it",
            out.stdout,
        )


def make_repo(with_libc=True, with_feature=True):
    """A tiny git repo shaped like pancetta for runner dry-run tests."""
    tmp = tempfile.TemporaryDirectory()
    root = os.path.join(tmp.name, "repo")
    os.makedirs(os.path.join(root, "pancetta-ft8", "examples", "opt_profile"))
    os.makedirs(os.path.join(root, "pancetta-ft8", "tests", "fixtures", "wav"))
    os.makedirs(os.path.join(root, ".github", "workflows"))
    manifest = [
        "[package]",
        "name = 'pancetta-ft8'",
        "version = '0.9.8'",
        "",
        "[dev-dependencies]",
        "serde_json = '1.0'",
    ]
    if with_libc:
        manifest.append("libc = '0.2'")
    manifest += ["", "[features]", "default = []"]
    if with_feature:
        manifest.append("decode-counters = []")
    with open(os.path.join(root, "pancetta-ft8", "Cargo.toml"), "w") as f:
        f.write("\n".join(manifest) + "\n")
    with open(os.path.join(root, "pancetta-ft8", "Cargo.lock"), "w") as f:
        f.write("[root]\n")
    with open(os.path.join(root, "pancetta-ft8", "examples", "opt_profile", "main.rs"), "w") as f:
        f.write("fn main() {}\n")
    with open(os.path.join(root, "pancetta-ft8", "examples", "opt_profile", "cost.rs"), "w") as f:
        f.write("pub fn x() {}\n")
    for args in (["init", "-q"], ["add", "-A"], ["commit", "-q", "-m", "init"],
                 ["branch", "-M", "main"]):
        subprocess.run(["git", *args], cwd=root, check=True, capture_output=True)
    # A second commit so --base HEAD~1 differs from HEAD.
    with open(os.path.join(root, "note.txt"), "w") as f:
        f.write("second\n")
    subprocess.run(["git", "add", "-A"], cwd=root, check=True, capture_output=True)
    subprocess.run(["git", "commit", "-q", "-m", "second"], cwd=root, check=True, capture_output=True)
    return tmp, root


class Runner(unittest.TestCase):
    def setUp(self):
        self.tmp, self.root = make_repo()
        self.work = os.path.join(self.tmp.name, "work")

    def tearDown(self):
        self.tmp.cleanup()

    def dry_run(self, extra=()):
        return subprocess.run(
            [sys.executable, SCRIPT, "run", "--base", "HEAD", "--head", "HEAD",
             "--repeat", "2", "--dry-run", "--work-dir", self.work, *extra],
            capture_output=True,
            text=True,
            cwd=self.root,
        )

    def steps(self, out):
        return [json.loads(line) for line in out.stdout.splitlines() if line.strip()]

    def test_run_dry_run_same_commit_plans_two_builds(self):
        out = self.dry_run()
        self.assertEqual(out.returncode, 0, out.stderr + out.stdout)
        steps = self.steps(out)
        kinds = [s["kind"] for s in steps]
        self.assertEqual(kinds.count("worktree"), 2)
        self.assertEqual(kinds.count("build"), 2)
        self.assertEqual(kinds.count("submodule"), 2)
        self.assertEqual(kinds.count("collector-copy"), 1)
        sides = [s["side"] for s in steps if s["kind"] == "build"]
        self.assertEqual(sides, ["base", "head"])
        # Two runs per side, same collector id on every run command.
        runs = [s for s in steps if s["kind"] == "run"]
        self.assertEqual(len(runs), 4)
        ids = {arg for s in runs for arg in [s["args"][s["args"].index("--collector-id") + 1]]}
        self.assertEqual(len(ids), 1)

    def test_run_dry_run_relative_work_dir_builds_where_it_runs(self):
        # The default --work-dir is relative. Each build runs with its
        # worktree as cwd, so the target dir it gets must be absolute and
        # the run step must look for the binary inside that same dir.
        out = subprocess.run(
            [sys.executable, SCRIPT, "run", "--base", "HEAD", "--head", "HEAD",
             "--repeat", "1", "--dry-run", "--work-dir", "rel-work"],
            capture_output=True,
            text=True,
            cwd=self.root,
        )
        self.assertEqual(out.returncode, 0, out.stderr + out.stdout)
        steps = self.steps(out)
        targets = {}
        for s in steps:
            if s["kind"] == "build":
                key, _, target = s["env"].partition("=")
                self.assertEqual(key, "CARGO_TARGET_DIR")
                self.assertTrue(os.path.isabs(target), target)
                self.assertTrue(
                    target.startswith(os.path.realpath(self.root)), target
                )
                targets[s["side"]] = target
        self.assertEqual(sorted(targets), ["base", "head"])
        runs = [s for s in steps if s["kind"] == "run"]
        self.assertEqual(len(runs), 2)
        for r in runs:
            self.assertEqual(
                r["args"][0],
                os.path.join(targets[r["side"]], "release", "examples", "opt_profile"),
            )

    def test_run_same_build_plans_one_build(self):
        out = subprocess.run(
            [sys.executable, SCRIPT, "run", "--same-build", "--base", "HEAD",
             "--repeat", "2", "--dry-run", "--work-dir", self.work],
            capture_output=True,
            text=True,
            cwd=self.root,
        )
        self.assertEqual(out.returncode, 0, out.stderr + out.stdout)
        steps = self.steps(out)
        kinds = [s["kind"] for s in steps]
        self.assertEqual(kinds.count("build"), 1)
        self.assertEqual(kinds.count("worktree"), 0)
        # Both sides still run, alternating.
        sides = [s["side"] for s in steps if s["kind"] == "run"]
        self.assertEqual(sides, ["base", "head", "base", "head"])

    def test_run_dry_run_populates_submodule_in_worktrees(self):
        out = self.dry_run()
        steps = self.steps(out)
        submodule_steps = [s for s in steps if s["kind"] == "submodule"]
        self.assertEqual(len(submodule_steps), 2)
        for s in submodule_steps:
            self.assertIn("fill pancetta-ft8/vendor/ft8_lib", s["command"])
            self.assertTrue(s["worktree"].endswith(f"wt-{s['side']}"))

    def test_run_dry_run_counters_feature_only_when_declared(self):
        out = self.dry_run(["--counters"])
        steps = self.steps(out)
        for s in steps:
            if s["kind"] == "build":
                self.assertIn("--features decode-counters", s["command"])
        # Now a repo without the feature: no --features on any build.
        self.tmp.cleanup()
        self.tmp, self.root = make_repo(with_libc=True, with_feature=False)
        out = self.dry_run(["--counters"])
        self.assertEqual(out.returncode, 0, out.stderr + out.stdout)
        for s in self.steps(out):
            if s["kind"] == "build":
                self.assertNotIn("--features", s["command"])

    def test_run_dry_run_pre_pan585_base_builds_collector_with_cfg(self):
        # PAN-585: the copied collector names library items a pre-PAN-585
        # base lacks, so that base builds it with the gate's cfg (through
        # `cargo rustc`, the collector alone); the head builds plainly.
        out = self.dry_run(["--counters"])
        self.assertEqual(out.returncode, 0, out.stderr + out.stdout)
        builds = {s["side"]: s for s in self.steps(out) if s["kind"] == "build"}
        self.assertEqual(builds["base"]["cfgs"], [opt_gate.PRE_PAN585_CFG])
        self.assertTrue(builds["base"]["command"].startswith("cargo rustc "))
        self.assertTrue(
            builds["base"]["command"].endswith(
                "--features decode-counters -- --cfg opt_profile_pre_pan585"
            ),
            builds["base"]["command"],
        )
        self.assertEqual(builds["head"]["cfgs"], [])
        self.assertTrue(builds["head"]["command"].startswith("cargo build "))
        # Once the base's library carries the PAN-585 API, no cfg.
        api = os.path.join(self.root, opt_gate.PAN585_API_FILE)
        os.makedirs(os.path.dirname(api), exist_ok=True)
        with open(api, "w") as f:
            f.write(f'{opt_gate.PAN585_API_MARKER}: &str = "end";\n')
        for args in (["add", "-A"], ["commit", "-q", "-m", "api"]):
            subprocess.run(["git", *args], cwd=self.root, check=True, capture_output=True)
        out = self.dry_run(["--counters"])
        self.assertEqual(out.returncode, 0, out.stderr + out.stdout)
        builds = {s["side"]: s for s in self.steps(out) if s["kind"] == "build"}
        self.assertEqual(builds["base"]["cfgs"], [])
        self.assertTrue(builds["base"]["command"].startswith("cargo build "))

    def test_run_refuses_a_base_with_part_of_the_pan585_api(self):
        # An unmerged PAN-585 commit has the counter but not the probe end
        # line: neither build path fits it, so the gate refuses it rather
        # than drop the early-stop switch it does have.
        api = os.path.join(self.root, opt_gate.PAN585_API_FILE)
        os.makedirs(os.path.dirname(api), exist_ok=True)
        with open(api, "w") as f:
            f.write(f"pub {opt_gate.PAN585_FIRST_MARKER}: u64,\n")
        for args in (["add", "-A"], ["commit", "-q", "-m", "partial"]):
            subprocess.run(["git", *args], cwd=self.root, check=True, capture_output=True)
        out = self.dry_run(["--counters"])
        self.assertEqual(out.returncode, 2, out.stderr + out.stdout)
        self.assertIn("part of the PAN-585 collector API", out.stderr + out.stdout)

    def test_build_command_passes_cfg_to_the_collector_only(self):
        self.assertEqual(
            opt_gate.build_command(["decode-counters"], ["x"]),
            ["cargo", "rustc", "--release", "--locked", "-p", "pancetta-ft8",
             "--example", "opt_profile", "--features", "decode-counters", "--", "--cfg", "x"],
        )
        self.assertEqual(
            opt_gate.build_command([], []),
            ["cargo", "build", "--release", "--locked", "-p", "pancetta-ft8",
             "--example", "opt_profile"],
        )

    def test_run_dry_run_alternates_base_and_head(self):
        out = self.dry_run()
        sides = [s["side"] for s in self.steps(out) if s["kind"] == "run"]
        self.assertEqual(sides, ["base", "head", "base", "head"])

    def test_run_refuses_base_without_libc_dev_dependency(self):
        self.tmp.cleanup()
        self.tmp, self.root = make_repo(with_libc=False)
        out = subprocess.run(
            [sys.executable, SCRIPT, "run", "--base", "HEAD", "--head", "HEAD",
             "--dry-run", "--work-dir", self.work],
            capture_output=True,
            text=True,
            cwd=self.root,
        )
        self.assertEqual(out.returncode, 2, out.stdout + out.stderr)
        self.assertIn("predates PAN-582", out.stderr)
        self.assertIn("no libc dev-dependency", out.stderr)


class EveryRun(unittest.TestCase):
    """compare with several runs per side checks every run, not just the
    first of each side."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()

    def tearDown(self):
        self.tmp.cleanup()

    def write(self, name, data):
        path = os.path.join(self.tmp.name, name)
        with open(path, "w") as f:
            json.dump(data, f)
        return path

    def compare(self, base, head):
        return subprocess.run(
            [sys.executable, SCRIPT, "compare", "--base", *base, "--head", *head],
            capture_output=True,
            text=True,
            cwd=REPO,
        )

    def test_second_head_run_from_another_cpu_is_refused(self):
        native = [entry("CQ RT4S LO36", -10.0, 1500.0)]
        b1 = self.write("b1.json", run_file(label="base", windows=[window(native=native)]))
        h1 = self.write("h1.json", run_file(label="head", windows=[window(native=native)]))
        other = run_file(label="head", windows=[window(native=native)])
        other["host"]["cpu_model"] = "Apple M2"
        for p in other["passes"]:
            for w in p["windows"]:
                w["cpu_ms"] = 1.0
        h2 = self.write("h2.json", other)
        out = self.compare([b1], [h1, h2])
        self.assertEqual(out.returncode, 2, out.stdout + out.stderr)
        self.assertIn("head run 2: platform mismatch on cpu_model", out.stderr)

    def test_ldpc_iterations_fixed_within_one_side(self):
        b1 = self.write("b1.json", run_file(label="base"))
        h1 = self.write("h1.json", run_file(label="head", ldpc=5))
        h2 = self.write("h2.json", run_file(label="head", ldpc=100))
        out = self.compare([b1], [h1, h2])
        self.assertEqual(out.returncode, 2, out.stdout + out.stderr)
        self.assertIn("head side disagree on config ldpc_iterations", out.stderr)

    def test_bp_early_stop_fixed_within_one_side(self):
        b1 = self.write("b1.json", run_file(label="base"))
        h1_data = run_file(label="head")
        h1_data["config"]["bp_early_stop"] = False
        h2_data = run_file(label="head")
        h2_data["config"]["bp_early_stop"] = True
        h1 = self.write("h1.json", h1_data)
        h2 = self.write("h2.json", h2_data)
        out = self.compare([b1], [h1, h2])
        self.assertEqual(out.returncode, 2, out.stdout + out.stderr)
        self.assertIn("head side disagree on config bp_early_stop", out.stderr)

    def test_snr_drift_in_a_later_unlimited_run_is_refused(self):
        same = [entry("CQ RT4S LO36", -10.0, 1500.0)]
        drifted = [entry("CQ RT4S LO36", -5.0, 1500.0)]
        b1 = self.write("b1.json", run_file(label="base", windows=[window(native=same)]))
        h1 = self.write("h1.json", run_file(label="head", windows=[window(native=same)]))
        h2 = self.write("h2.json", run_file(label="head", windows=[window(native=drifted)]))
        out = self.compare([b1], [h1, h2])
        self.assertNotEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertNotIn("RESULT: PASS", out.stdout)
        self.assertIn("unlimited native decode", out.stderr)
        self.assertIn("drifted between runs on the head side", out.stderr)

    def test_frequency_drift_in_a_later_base_run_is_refused(self):
        same = [entry("CQ RT4S LO36", -10.0, 1500.0)]
        drifted = [entry("CQ RT4S LO36", -10.0, 1500.5)]
        b1 = self.write("b1.json", run_file(label="base", windows=[window(delivered=same)]))
        b2 = self.write("b2.json", run_file(label="base", windows=[window(delivered=drifted)]))
        h1 = self.write("h1.json", run_file(label="head", windows=[window(delivered=same)]))
        out = self.compare([b1, b2], [h1])
        self.assertNotEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn("drifted between runs on the base side", out.stderr)

    def test_drift_within_tolerance_across_runs_passes(self):
        one = [entry("CQ RT4S LO36", -10.0, 1500.0)]
        two = [entry("CQ RT4S LO36", -10.05, 1500.05)]
        b1 = self.write("b1.json", run_file(label="base", windows=[window(native=one)]))
        h1 = self.write("h1.json", run_file(label="head", windows=[window(native=one)]))
        h2 = self.write("h2.json", run_file(label="head", windows=[window(native=two)]))
        out = self.compare([b1], [h1, h2])
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn("RESULT: PASS", out.stdout)


def _git(root, *args):
    return subprocess.run(
        ["git", *args], cwd=root, check=True, capture_output=True, text=True
    ).stdout.strip()


class RunnerSources(unittest.TestCase):
    """The base worktree runs the selected head revision's collector, and
    each worktree's vendor directory holds its own gitlinked commit."""

    def setUp(self):
        self.tmp, self.root = make_repo()
        self.work = os.path.join(self.tmp.name, "work")

    def tearDown(self):
        self.tmp.cleanup()

    def opts(self, base, head):
        return {
            "base": base,
            "head": head,
            "same_build": False,
            "corpus": None,
            "protocol": "ft8",
            "window": "recorded",
            "budgets": None,
            "repeat": 1,
            "threads": 1,
            "counters": False,
            "base_args": None,
            "head_args": None,
            "accept": [],
            "accept_file": None,
            "work_dir": self.work,
            "dry_run": False,
        }

    def test_collector_copy_uses_the_selected_head_revision(self):
        # HEAD (the checkout) carries a newer collector than --head HEAD~1.
        main_rs = os.path.join(self.root, "pancetta-ft8", "examples", "opt_profile", "main.rs")
        with open(main_rs, "w") as f:
            f.write("fn main() { /* checkout's collector */ }\n")
        _git(self.root, "commit", "-q", "-am", "newer collector")
        root = opt_gate.Path(self.root)
        opts = self.opts("HEAD~2", "HEAD~1")
        plan = opt_gate.plan_run(root, opts)
        plan["steps"] = [s for s in plan["steps"] if s["kind"] in ("worktree", "collector-copy")]
        opt_gate.execute_plan(root, plan, opts)
        copied = os.path.join(
            self.work, "wt-base", "pancetta-ft8", "examples", "opt_profile", "main.rs"
        )
        with open(copied) as f:
            self.assertEqual(f.read(), "fn main() {}\n")
        wt_base = opt_gate.Path(self.work) / "wt-base"
        self.assertEqual(
            opt_gate.collector_id(opt_gate.collector_sources(wt_base, "HEAD", True)),
            plan["collector_id"],
        )

    def make_vendor(self):
        """A vendor repository with commits A and B in the checkout's
        pancetta-ft8/vendor/ft8_lib (checked out at B), and superproject
        commits recording A then B. Returns (rev_a, rev_b, sha_a, sha_b)."""
        vendor = os.path.join(self.root, "pancetta-ft8", "vendor", "ft8_lib")
        os.makedirs(os.path.join(vendor, "ft8"))
        _git(vendor, "init", "-q")
        _git(vendor, "config", "user.email", "t@example.com")
        _git(vendor, "config", "user.name", "t")
        shas = []
        for tag in ("A", "B"):
            with open(os.path.join(vendor, "ft8", "decode.c"), "w") as f:
                f.write(f"/* {tag} */\n")
            _git(vendor, "add", "-A")
            _git(vendor, "commit", "-q", "-m", tag)
            shas.append(_git(vendor, "rev-parse", "HEAD"))
        revs = []
        for sha in shas:
            _git(
                self.root, "update-index", "--add", "--cacheinfo",
                f"160000,{sha},pancetta-ft8/vendor/ft8_lib",
            )
            _git(self.root, "commit", "-q", "-m", f"vendor {sha[:7]}")
            revs.append(_git(self.root, "rev-parse", "HEAD"))
        return revs[0], revs[1], shas[0], shas[1]

    def vendor_text(self, wt):
        with open(os.path.join(wt, "pancetta-ft8", "vendor", "ft8_lib", "ft8", "decode.c")) as f:
            return f.read()

    def test_vendor_filled_from_each_worktrees_gitlink(self):
        rev_a, rev_b, sha_a, _ = self.make_vendor()
        wt = os.path.join(self.work, "wt-base")
        _git(self.root, "worktree", "add", "--detach", "--force", wt, rev_a)
        # The checkout's vendor HEAD is B; the worktree records A.
        opt_gate.fill_submodule(opt_gate.Path(self.root), opt_gate.Path(wt))
        self.assertEqual(self.vendor_text(wt), "/* A */\n")
        self.assertEqual(opt_gate.vendor_gitlink(opt_gate.Path(wt)), sha_a)

    def test_reused_worktree_refills_a_stale_vendor_directory(self):
        rev_a, rev_b, _, _ = self.make_vendor()
        wt = os.path.join(self.work, "wt-base")
        _git(self.root, "worktree", "add", "--detach", "--force", wt, rev_a)
        opt_gate.fill_submodule(opt_gate.Path(self.root), opt_gate.Path(wt))
        self.assertEqual(self.vendor_text(wt), "/* A */\n")
        # Reuse the worktree at a revision that records B.
        _git(wt, "checkout", "--detach", "--force", rev_b)
        opt_gate.fill_submodule(opt_gate.Path(self.root), opt_gate.Path(wt))
        self.assertEqual(self.vendor_text(wt), "/* B */\n")


if __name__ == "__main__":
    unittest.main()

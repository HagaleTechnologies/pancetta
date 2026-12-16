import contextlib
import io
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import hb187_wav2vec_probe as probe


class _StopBeforeModel(Exception):
    """Raised by the patched load_wavs so main() never loads the model."""


def _make_wavs(directory: Path, count: int) -> list[Path]:
    directory.mkdir(parents=True, exist_ok=True)
    paths = []
    for i in range(count):
        path = directory / f"ft8_20260530_{150000 + i * 15:06d}.wav"
        path.write_bytes(b"")
        paths.append(path)
    return sorted(paths)


class RecordingsDirTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.home = self.root / "home"
        self.home.mkdir()
        # expanduser reads HOME on POSIX and USERPROFILE on Windows.
        env = mock.patch.dict(
            os.environ, {"HOME": str(self.home), "USERPROFILE": str(self.home)}
        )
        env.start()
        self.addCleanup(env.stop)
        self.cwd = self.root / "unrelated cwd"
        self.cwd.mkdir()
        old_cwd = os.getcwd()
        os.chdir(self.cwd)
        self.addCleanup(os.chdir, old_cwd)

    def run_probe(self, *args: str):
        """Run main() as the script does, with sys.argv set to the given args.

        Returns (exit_code, stdout, stderr, paths). exit_code is None when main()
        reached load_wavs; paths is what it passed to load_wavs, else None.
        """
        loaded = {}

        def fake_load_wavs(paths):
            loaded["paths"] = list(paths)
            raise _StopBeforeModel

        out, err = io.StringIO(), io.StringIO()
        code = None
        with mock.patch.object(
            sys, "argv", ["hb187_wav2vec_probe.py", *args]
        ), mock.patch.object(
            probe, "load_wavs", side_effect=fake_load_wavs
        ), contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                code = probe.main()
            except _StopBeforeModel:
                pass
        return code, out.getvalue(), err.getvalue(), loaded.get("paths")

    def test_default_dir_expands_under_home_from_any_cwd(self):
        recordings = self.home / ".pancetta" / "recordings"
        expected = _make_wavs(recordings, 10)

        code, out, err, paths = self.run_probe()

        self.assertIsNone(code, err)
        self.assertEqual(out.splitlines()[0], f"Loaded 10 WAVs from {recordings}")
        self.assertEqual(paths, expected)
        self.assertFalse((self.cwd / "~").exists())

    def test_relocated_dir_argument(self):
        recordings = self.root / "station archive" / "recordings"
        expected = _make_wavs(recordings, 10)
        # A default-location recording must not be picked up instead.
        _make_wavs(self.home / ".pancetta" / "recordings", 10)

        code, out, err, paths = self.run_probe(str(recordings))

        self.assertIsNone(code, err)
        self.assertEqual(out.splitlines()[0], f"Loaded 10 WAVs from {recordings}")
        self.assertEqual(paths, expected)

    def test_quoted_tilde_argument_expands_against_home(self):
        archive = self.home / "archive"
        expected = _make_wavs(archive, 10)

        code, out, err, paths = self.run_probe("~/archive")

        self.assertIsNone(code, err)
        self.assertEqual(out.splitlines()[0], f"Loaded 10 WAVs from {archive}")
        self.assertEqual(paths, expected)

    def test_fewer_than_ten_wavs_exits_2_naming_the_directory(self):
        recordings = self.root / "sparse" / "recordings"
        _make_wavs(recordings, 9)

        code, out, err, paths = self.run_probe(str(recordings))

        self.assertEqual(code, 2)
        self.assertEqual(out, "")
        self.assertEqual(
            err,
            f"FAIL: only found 9 WAVs matching ft8_20260530_*.wav in {recordings}\n",
        )
        self.assertIsNone(paths)


if __name__ == "__main__":
    unittest.main()

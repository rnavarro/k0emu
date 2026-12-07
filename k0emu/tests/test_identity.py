import os
import tempfile
import unittest

from k0emu.identity import build_digest


class BuildDigestTests(unittest.TestCase):

    def setUp(self):
        self._env = os.environ.pop("K0EMU_NATIVE", None)

    def tearDown(self):
        if self._env is not None:
            os.environ["K0EMU_NATIVE"] = self._env

    def test_stable_and_distinguishes_native_from_python(self):
        python = build_digest()
        self.assertEqual(python, build_digest())
        with tempfile.TemporaryDirectory() as tmp:
            lib = os.path.join(tmp, "lib.so")
            with open(lib, "wb") as fh:
                fh.write(b"one")
            first = build_digest(lib)
            os.environ["K0EMU_NATIVE"] = lib
            self.assertEqual(build_digest(), first)
            del os.environ["K0EMU_NATIVE"]
            with open(lib, "wb") as fh:
                fh.write(b"two")
            second = build_digest(lib)
        self.assertNotEqual(first, python)
        self.assertNotEqual(second, first)

    def test_an_unreadable_library_raises(self):
        with self.assertRaises(OSError):
            build_digest("/nonexistent/lib.so")

import os
import tempfile
import unittest

from k0emu.identity import build_digest


class BuildDigestTests(unittest.TestCase):

    def setUp(self):
        self._env = {k: os.environ.pop(k, None)
                     for k in ("K0EMU_NATIVE", "K0EMU_PYTHON")}

    def tearDown(self):
        for k, v in self._env.items():
            os.environ.pop(k, None)
            if v is not None:
                os.environ[k] = v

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

    def test_k0emu_python_forces_the_python_digest(self):
        python = build_digest()
        with tempfile.TemporaryDirectory() as tmp:
            lib = os.path.join(tmp, "lib.so")
            with open(lib, "wb") as fh:
                fh.write(b"one")
            os.environ["K0EMU_NATIVE"] = lib
            native = build_digest()
            os.environ["K0EMU_PYTHON"] = "1"
            self.assertEqual(build_digest(), python)
            os.environ["K0EMU_PYTHON"] = "0"
            self.assertEqual(build_digest(), native)
        self.assertNotEqual(native, python)

    def test_an_unreadable_library_raises(self):
        with self.assertRaises(OSError):
            build_digest("/nonexistent/lib.so")

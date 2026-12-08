"""The native core gives the same machine as the Python core, instruction for
instruction.  Runs only when K0EMU_NATIVE names the library.

Each case builds two identical machines from one random state, runs one
instruction with run(1) on the Python core and on the native one, and
compares the processor, every byte of plain memory, and the exact sequence
of accesses a device saw."""

import copy
import gc
import os
import random
import unittest

from k0emu.devices import (BaseDevice, MemoryDevice,
                           InterruptControllerDevice)
from k0emu.processor import Processor

LIB = os.environ.get("K0EMU_NATIVE")


class _Recorder(BaseDevice):
    """A device: logs every access; reads return a value derived from the
    register and the access count."""

    def __init__(self, name, size, log):
        super().__init__(name)
        self.size = size
        self.log = log

    def read(self, register):
        self.log.append(("r", self.name, register))
        return (register * 7 + len(self.log)) & 0xFF

    def write(self, register, value):
        self.log.append(("w", self.name, register, value))


class _Source:
    INT = 0


def _machine(native, log):
    env = os.environ.pop("K0EMU_NATIVE", None)
    try:
        proc = Processor()
    finally:
        if env is not None:
            os.environ["K0EMU_NATIVE"] = env
    bus = proc.bus
    bus.add_device(MemoryDevice("ram", size=0xF000), (0x0000, 0xEFFF))
    bus.add_device(_Recorder("dev", 0x100, log), (0xF000, 0xF0FF))
    bus.add_device(MemoryDevice("rom", size=0xA00, writable=False),
                   (0xF100, 0xFAFF))
    bus.add_device(MemoryDevice("hsram", size=0x400, high_speed=True),
                   (0xFB00, 0xFEFF))
    bus.add_device(MemoryDevice("sfr", size=0xE0), (0xFF00, 0xFFDF))
    intc = InterruptControllerDevice("intc")
    bus.add_device(intc, (0xFFE0, 0xFFEB))
    bus.add_device(MemoryDevice("top", size=0x14), (0xFFEC, 0xFFFF))
    bus.set_interrupt_controller(intc)
    source = _Source()
    intc.connect(source, _Source.INT, InterruptControllerDevice.INTP0)
    assert bus.set_lazy_interrupts(True)
    if native:
        from k0emu import native as nat
        nat.enable(proc, LIB)
    return proc, intc, source


PLAIN = ("ram", "rom", "hsram", "sfr", "top")


def _setup(proc, intc, source, rng, code, pending):
    bus = proc.bus
    for name in PLAIN:
        dev = bus.device(name)
        dev._data[:] = rng.randbytes(dev.size)
    pc = rng.randrange(0x0100, 0xEF00)
    for i, b in enumerate(code):
        bus.device("ram")._data[pc + i] = b
    proc.pc = pc
    proc.write_psw(rng.getrandbits(8))
    sp = rng.choice([rng.randrange(0xFB02, 0xFEDF), 0x0001, 0x0000,
                     0xF004, 0xFF20, rng.randrange(0x0100, 0xEF00)])
    proc.write_sp(sp)
    if pending:
        intc.write(intc.MK0L, 0xFD)
        intc.interrupt(source, _Source.INT)
    bus.tick(0)   # settle the controller: post anything pending


def _snapshot(proc, log):
    bus = proc.bus
    return {
        "pc": proc.pc, "cycles": proc.total_cycles,
        "inst": proc.inst_cycles, "run_state": proc.run_state,
        "delayed": proc._interrupt_delayed,
        "halt": proc._halt_rewind_pending,
        "owed": bus._owed,
        "pending": bus.pending_interrupt is not None,
        "memory": {n: bytes(bus.device(n)._data) for n in PLAIN},
        "intc": bytes(bus.device("intc")._regs),
        "log": list(log),
    }


def _one(seed, code, pending=False, steps=1):
    results = []
    for native in (False, True):
        rng = random.Random(seed)
        log = []
        proc, intc, source = _machine(native, log)
        _setup(proc, intc, source, rng, code, pending)
        del log[:]
        try:
            n = proc.run(steps)
            error = None
        except Exception as exc:          # Python raises: so must native
            n, error = None, type(exc).__name__
        results.append((n, error, _snapshot(proc, log),
                        getattr(proc.native, "stats", None)))
    return results


def _codes():
    """Every opcode with random operand bytes, prefixed tables included."""
    rng = random.Random(1)
    for op in range(256):
        if op in (0x31, 0x61, 0x71):
            for op2 in range(256):
                yield [op, op2] + [rng.getrandbits(8) for _ in range(3)]
        else:
            yield [op] + [rng.getrandbits(8) for _ in range(3)]


@unittest.skipUnless(LIB, "K0EMU_NATIVE is not set")
class NativeDifferentialTests(unittest.TestCase):

    def _check(self, seed, code, pending=False, steps=1):
        (pn, perr, pstate, _), (nn, nerr, nstate, stats) = _one(
            seed, code, pending, steps)
        self.assertEqual((nn, nerr), (pn, perr),
                         "code %s seed %d" % (bytes(code).hex(), seed))
        for key in pstate:
            self.assertEqual(nstate[key], pstate[key],
                             "code %s seed %d: %s differs"
                             % (bytes(code).hex(), seed, key))
        return stats

    def test_every_opcode_from_random_states(self):
        native_steps = 0
        for i, code in enumerate(_codes()):
            for k in range(4):
                stats = self._check(1000 * i + k, code)
                if stats:
                    native_steps += stats["native"] + stats["due"]
        self.assertGreater(native_steps, 0)

    def test_every_opcode_with_an_interrupt_pending(self):
        for i, code in enumerate(_codes()):
            self._check(7 + 1000 * i, code, pending=True)

    def test_runs_of_instructions(self):
        rng = random.Random(5)
        for i in range(200):
            code = [rng.getrandbits(8) for _ in range(64)]
            self._check(i, code, steps=20)

    def test_buffers_stay_coherent_across_collections(self):
        log = []
        proc, intc, source = _machine(True, log)
        ram = proc.bus.device("ram")
        # mov a,#5Ah ; mov !0E000h,a ; br !0100h
        ram._data[0x0100:0x0108] = bytes([0xA1, 0x5A, 0x9E, 0x00, 0xE0,
                                          0x9B, 0x00, 0x01])
        proc.pc = 0x0100
        proc.write_sp(0xFE00)
        for _ in range(50):
            garbage = [bytearray(4096) for _ in range(200)]
            del garbage
            gc.collect()
            ram._data[0xE000] = 0
            proc.run(3)
            self.assertEqual(ram._data[0xE000], 0x5A)

    def test_a_deep_copy_runs_on_its_own_backend(self):
        log = []
        proc, intc, source = _machine(True, log)
        ram = proc.bus.device("ram")
        ram._data[0x0100:0x0103] = bytes([0x9B, 0x00, 0x01])  # br !0100h
        proc.pc = 0x0100
        proc.run(5)
        twin = copy.deepcopy(proc)
        twin.run(5)
        proc.run(5)
        self.assertEqual(twin.total_cycles, proc.total_cycles)
        self.assertIsNot(twin.native, proc.native)


class ForcePythonTests(unittest.TestCase):
    """K0EMU_PYTHON=1 keeps the Python core even when K0EMU_NATIVE is set."""

    def test_k0emu_python_wins_over_k0emu_native(self):
        saved = {k: os.environ.pop(k, None)
                 for k in ("K0EMU_NATIVE", "K0EMU_PYTHON")}
        try:
            os.environ["K0EMU_NATIVE"] = "/nonexistent/libk0emu_native.so"
            os.environ["K0EMU_PYTHON"] = "1"
            self.assertIsNone(Processor().native)
        finally:
            for k, v in saved.items():
                os.environ.pop(k, None)
                if v is not None:
                    os.environ[k] = v

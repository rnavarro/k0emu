"""The interrupt controller ticked lazily (Bus.set_lazy_interrupts) gives the
same run, instruction for instruction, as ticked on every instruction."""
import unittest
from k0emu.devices import BaseDevice, MemoryDevice, InterruptControllerDevice
from k0emu.processor import Processor

if hasattr(InterruptControllerDevice, "lazy_next_due"):
    _Intc = InterruptControllerDevice
else:
    class _Intc(InterruptControllerDevice):
        """The controller with the hooks a lazy bus needs, for a tree whose
        controller lacks them.  lazy_next_due() is conservative."""
        on_change = None

        def _changed(self):
            if self.on_change is not None:
                self.on_change()

        def write(self, register, value):
            super().write(register, value)
            self._changed()

        def interrupt(self, device, device_int):
            super().interrupt(device, device_int)
            self._changed()

        def acknowledge_interrupt(self, source_index):
            super().acknowledge_interrupt(source_index)
            self._changed()

        def reset(self):
            super().reset()
            self._changed()

        def lazy_next_due(self):
            if self.bus is not None and self.bus.pending_interrupt is None:
                return 0
            return None

        def is_source(self, device):
            return any(key[0] is device or key[0] == id(device)
                       for key in self._connections)


class _Timer(BaseDevice):
    """Lazily ticked: raises its interrupt every `period` cycles.  Its one
    register reads how far it is into the period."""

    def __init__(self, name, period):
        super().__init__(name)
        self.size = 1
        self.period = period
        self.count = 0

    def next_due(self):
        return self.period - self.count

    def read(self, register):
        return self.count & 0xFF

    def write(self, register, value):
        pass

    def tick(self, cycles):
        self.count += cycles
        while self.count >= self.period:
            self.count -= self.period
            self.bus.interrupt(self, 0)


class _EagerTimer(_Timer):
    """The same, ticked on every instruction (no next_due)."""
    next_due = None


# Reset vector -> 0100.  INTP0/1/2 vectors (0006/0008/000A) -> 0200/0220/0240.
# 0100: EI
# 0102: NOP; MOV A,!0FFD0h; CLR1 0FFE0h.2 (IF0L.2: INTP1); HALT; NOP;
#       SET1 0FFE4h.3 (MK0L.3: mask INTP2); NOP; CLR1 0FFE4h.3; BR !0102h
# handlers: NOP; RETI / NOP; NOP; RETI / RETI
_PROGRAM = {
    0x0000: [0x00, 0x01],
    0x0006: [0x00, 0x02, 0x20, 0x02, 0x40, 0x02],
    0x0100: [0x7A, 0x1E,
             0x00,
             0x8E, 0xD0, 0xFF,
             0x71, 0x2B, 0xE0,
             0x71, 0x10,
             0x00,
             0x71, 0x3A, 0xE4,
             0x00,
             0x71, 0x3B, 0xE4,
             0x9B, 0x02, 0x01],
    0x0200: [0x00, 0x8F],
    0x0220: [0x00, 0x00, 0x8F],
    0x0240: [0x8F],
}


def _machine(order, lazy, intc_synced=False, due_only=False):
    """`order`: device names in registration order, from "intc", "a" (lazy
    timer on INTP0), "b" (lazy timer on INTP1) and "e" (eager timer on
    INTP2)."""
    proc = Processor()
    bus = proc.bus
    mem = MemoryDevice("mem", size=0xFFD0)
    bus.add_device(mem, (0x0000, 0xFFCF))
    devices = {
        "intc": (_Intc("intc"), (0xFFE0, 0xFFEB)),
        "a": (_Timer("a", 37), (0xFFD0, 0xFFD0)),
        "b": (_Timer("b", 101), (0xFFD1, 0xFFD1)),
        "e": (_EagerTimer("e", 53), (0xFFD2, 0xFFD2)),
    }
    for name in order:
        device, span = devices[name]
        bus.add_device(device, span)
    intc = devices["intc"][0]
    bus.set_interrupt_controller(intc)
    intc.connect(devices["a"][0], 0, InterruptControllerDevice.INTP0)
    intc.connect(devices["b"][0], 0, InterruptControllerDevice.INTP1)
    intc.connect(devices["e"][0], 0, InterruptControllerDevice.INTP2)
    if intc_synced:
        bus.set_sync_on_access(intc, True)
    for address, code in _PROGRAM.items():
        for i, byte in enumerate(code):
            mem.write(address + i, byte)
    bus.reset()
    proc.write_sp(0xFE00)
    intc.write(InterruptControllerDevice.MK0L, 0xF1)  # INTP0-2 unmasked
    engaged = bus.set_lazy_interrupts(lazy)
    if due_only:
        assert bus.set_due_only(True)
    return proc, intc, engaged


def _trace(order, lazy, steps=4000, intc_synced=False, due_only=False):
    proc, intc, engaged = _machine(order, lazy, intc_synced, due_only)
    trace = []
    for _ in range(steps):
        proc.step()
        trace.append((proc.pc, proc.total_cycles, proc.read_psw(),
                      proc.run_state))
    proc.bus.sync()
    return trace, bytes(intc._regs), engaged


class LazyInterruptControllerTests(unittest.TestCase):

    def _same(self, order, intc_synced=False, engages=True):
        eager = _trace(order, False, intc_synced=intc_synced)
        lazy = _trace(order, True, intc_synced=intc_synced)
        self.assertFalse(eager[2])
        self.assertEqual(lazy[2], engages)
        self.assertEqual(lazy[0], eager[0])
        self.assertEqual(lazy[1], eager[1])
        # the program does take interrupts from every source
        pcs = {pc for pc, _, _, _ in eager[0]}
        self.assertTrue({0x0200, 0x0220, 0x0240} <= pcs)

    def test_lazy_sources_before_and_after_the_controller(self):
        self._same(["a", "intc", "b", "e"])

    def test_controller_first(self):
        self._same(["intc", "e", "b", "a"])

    def test_with_controller_registers_synced(self):
        self._same(["a", "intc", "b", "e"], intc_synced=True)

    def test_eager_source_before_the_controller_keeps_it_eager(self):
        self._same(["e", "intc", "a", "b"], engages=False)

    def test_due_only_crossings_give_the_same_run(self):
        for order in (["a", "intc", "b", "e"], ["intc", "e", "b", "a"]):
            for synced in (False, True):
                reference = _trace(order, False, intc_synced=synced)
                due_only = _trace(order, True, intc_synced=synced,
                                  due_only=True)
                self.assertEqual(due_only[0], reference[0])
                self.assertEqual(due_only[1], reference[1])

    def test_off_by_default(self):
        proc = Processor()
        self.assertFalse(proc.bus.lazy_interrupts)

    def test_turning_it_off_again(self):
        proc, intc, engaged = _machine(["intc", "a", "b", "e"], True)
        self.assertTrue(engaged)
        self.assertFalse(proc.bus.set_lazy_interrupts(False))
        self.assertIsNone(intc.on_change)

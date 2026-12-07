import unittest
from k0emu.devices import BaseDevice, MemoryDevice, InterruptControllerDevice
from k0emu.processor import Processor


class _TestPeripheral:
    INT_0 = 0


class _Stopper(BaseDevice):
    """Calls proc.stop() on its `at`-th tick."""

    def __init__(self, proc, at):
        super().__init__("stopper")
        self.size = 1
        self.proc = proc
        self.at = at
        self.count = 0

    def tick(self, cycles):
        self.count += 1
        if self.count == self.at:
            self.proc.stop()


class _Timer(BaseDevice):
    """Raises INTP1 every `period` cycles.  Defines next_due(), so a bus
    that ticks lazily holds its cycles back."""

    def __init__(self, period):
        super().__init__("timer")
        self.size = 1
        self.period = period
        self.count = 0

    def next_due(self):
        return self.period - self.count

    def tick(self, cycles):
        self.count += cycles
        while self.count >= self.period:
            self.count -= self.period
            self.bus.interrupt(self, 0)


# 0000: reset vector -> 0100, INTP0 vector (0006) -> 0200
# 0100: EI; NOP x 4; BR !0100h
# 0200: NOP; RETI
_PROGRAM = {
    0x0000: [0x00, 0x01],
    0x0006: [0x00, 0x02, 0x20, 0x02],
    0x0220: [0x00, 0x00, 0x8F],
    0x0100: [0x7A, 0x1E, 0x00, 0x00, 0x00, 0x00, 0x9B, 0x00, 0x01],
    0x0200: [0x00, 0x8F],
    # 0300: EI; HALT; NOP; BR !0300h (started by setting pc)
    0x0300: [0x7A, 0x1E, 0x71, 0x10, 0x00, 0x9B, 0x00, 0x03],
}


def _make_processor(stop_at=None, timer=None):
    proc = Processor()
    mem = MemoryDevice("test_memory", size=0xFFD0)
    proc.bus.add_device(mem, (0x0000, 0xFFCF))
    stopper = _Stopper(proc, stop_at)
    proc.bus.add_device(stopper, (0xFFD0, 0xFFD0))
    intc = InterruptControllerDevice("intc")
    proc.bus.add_device(intc, (0xFFE0, 0xFFEB))
    proc.bus.set_interrupt_controller(intc)
    dev = _TestPeripheral()
    intc.connect(dev, _TestPeripheral.INT_0, InterruptControllerDevice.INTP0)
    if timer is not None:
        t = _Timer(timer)
        proc.bus.add_device(t, (0xFFD1, 0xFFD1))
        intc.connect(t, 0, InterruptControllerDevice.INTP1)
    for address, code in _PROGRAM.items():
        for i, byte in enumerate(code):
            mem.write(address + i, byte)
    proc.reset()
    proc.write_sp(0xFE00)
    intc.write(intc.MK0L, 0xFD)  # INTP0 unmasked
    return proc, mem, intc, dev


def _state(proc, mem):
    return (proc.pc, proc.total_cycles, proc.inst_cycles, proc.read_psw(),
            proc.read_sp(), proc.run_state, proc._interrupt_delayed,
            bytes(mem.read(a) for a in range(0xFD00, 0xFFCF)))


class RunTests(unittest.TestCase):

    def _both(self, steps, interrupt_after=None, start=None):
        """State after `steps` instructions by step() and by run(), with an
        INTP0 request made after `interrupt_after` instructions."""
        states = []
        for use_run in (False, True):
            proc, mem, intc, dev = _make_processor()
            if start is not None:
                proc.pc = start
            done = 0
            for chunk in ([interrupt_after, steps - interrupt_after]
                          if interrupt_after is not None else [steps]):
                if use_run:
                    self.assertEqual(proc.run(chunk), chunk)
                else:
                    for _ in range(chunk):
                        proc.step()
                done += chunk
                if done == interrupt_after:
                    intc.interrupt(dev, _TestPeripheral.INT_0)
            states.append(_state(proc, mem))
        return states

    def test_run_matches_step_with_a_lazily_ticked_timer(self):
        states = []
        for use_run in (False, True):
            proc, mem, intc, _ = _make_processor(stop_at=0, timer=29)
            intc.write(intc.MK0L, 0xF9)  # INTP0 and INTP1 unmasked
            if use_run:
                done = 0
                for chunk in (1, 7, 100, 333, 59):
                    done += proc.run(chunk)
                self.assertEqual(done, 500)
            else:
                for _ in range(500):
                    proc.step()
            sync = getattr(proc.bus, "sync", None)  # a lazily ticking bus
            if sync is not None:
                sync()
            states.append(_state(proc, mem))
        self.assertEqual(states[1], states[0])

    def test_register_fast_path_engages_on_plain_memory(self):
        proc, mem, _, _ = _make_processor()
        self.assertIsNotNone(proc._plain_range(0xFEE0, 0xFEFF))
        self.assertIsNotNone(proc._plain_range(0xFF1C, 0xFF1E))
        seen = []
        original = Processor.read_psw

        def spy(self):
            seen.append(self._fast_status is not None)
            return original(self)
        Processor.read_psw = spy  # run() reads PSW after every instruction
        try:
            proc.run(20)
        finally:
            Processor.read_psw = original
        self.assertTrue(seen and all(seen))
        self.assertIsNone(proc._fast_regs)  # only for the run's duration

    def test_register_fast_path_steps_aside_for_a_replaced_read(self):
        proc, mem, _, _ = _make_processor()
        reads = []
        read = mem.read

        def counting_read(register):
            reads.append(register)
            return read(register)
        mem.read = counting_read
        self.assertIsNone(proc._plain_range(0xFEE0, 0xFEFF))
        proc.run(20)
        self.assertTrue(any(0xFEE0 <= r <= 0xFEFF or r == 0xFF1E
                            for r in reads))

    def test_register_fast_path_needs_writable_memory(self):
        proc, mem, _, _ = _make_processor()
        mem._writable = False
        self.assertIsNone(proc._plain_range(0xFEE0, 0xFEFF))

    def test_run_matches_step(self):
        by_step, by_run = self._both(40)
        self.assertEqual(by_run, by_step)

    def test_run_matches_step_through_an_interrupt(self):
        by_step, by_run = self._both(40, interrupt_after=7)
        self.assertEqual(by_run, by_step)

    def test_run_matches_step_through_halt_and_wakeup(self):
        by_step, by_run = self._both(30, interrupt_after=9, start=0x0300)
        self.assertEqual(by_run, by_step)

    def test_run_calls_a_step_replaced_on_the_class(self):
        proc, _, _, _ = _make_processor()
        original = Processor.step
        seen = []

        def wrapper(self):
            seen.append(self.pc)
            return original(self)
        Processor.step = wrapper
        try:
            proc.run(3)
        finally:
            Processor.step = original
        self.assertEqual(seen, [0x0100, 0x0102, 0x0103])

    def test_until_cycle_stops_before_the_first_instruction_at_or_past_it(self):
        for goal in (1, 9, 21, 40):
            ref, _, _, _ = _make_processor()
            n = 0
            while ref.total_cycles < goal:
                ref.step()
                n += 1
            proc, _, _, _ = _make_processor()
            self.assertEqual(proc.run(1000, until_cycle=goal), n)
            self.assertEqual(proc.total_cycles, ref.total_cycles)

    def test_until_cycle_already_reached_runs_nothing(self):
        proc, _, _, _ = _make_processor()
        proc.run(3)
        self.assertEqual(proc.run(10, until_cycle=proc.total_cycles), 0)

    def test_stop_pcs_stops_after_the_instruction_that_reaches_one(self):
        proc, _, _, _ = _make_processor()
        self.assertEqual(proc.run(100, stop_pcs={0x0104}), 3)
        self.assertEqual(proc.pc, 0x0104)

    def test_stop_pcs_sees_the_pc_after_interrupt_dispatch(self):
        proc, _, intc, dev = _make_processor()
        proc.run(2)  # EI, then one more so the interrupt is not delayed
        intc.interrupt(dev, _TestPeripheral.INT_0)
        self.assertEqual(proc.run(100, stop_pcs={0x0200}), 1)
        self.assertEqual(proc.pc, 0x0200)

    def test_stop_ends_the_run_after_the_instruction(self):
        proc, _, _, _ = _make_processor(stop_at=5)
        self.assertEqual(proc.run(100), 5)
        self.assertEqual(proc.run(3), 3)  # the stop does not carry over

    def test_max_steps(self):
        proc, _, _, _ = _make_processor()
        self.assertEqual(proc.run(17), 17)
        self.assertEqual(proc.run(0), 0)

    def test_exception_reports_completed_steps(self):
        proc, _, _, _ = _make_processor()
        step = proc.step
        calls = []

        def failing_step():
            calls.append(proc.pc)
            if len(calls) == 5:
                raise RuntimeError("boom")
            step()
        proc.step = failing_step
        with self.assertRaises(RuntimeError):
            proc.run(100)
        self.assertEqual(proc.steps_run, 4)

    def test_run_calls_a_replaced_step_for_every_instruction(self):
        proc, _, _, _ = _make_processor()
        step = proc.step
        seen = []

        def recording_step():
            seen.append(proc.pc)
            step()
        proc.step = recording_step
        proc.run(8)
        self.assertEqual(seen, [0x0100, 0x0102, 0x0103, 0x0104, 0x0105,
                                0x0106, 0x0100, 0x0102])

    def test_pc_trace_marks_every_executed_pc(self):
        for use_run in (False, True):
            proc, _, _, _ = _make_processor()
            trace = bytearray(0x10000)
            proc.pc_trace = trace
            if use_run:
                proc.run(6)
            else:
                for _ in range(6):
                    proc.step()
            marked = [pc for pc in range(0x10000) if trace[pc]]
            self.assertEqual(marked, [0x0100, 0x0102, 0x0103, 0x0104,
                                      0x0105, 0x0106])

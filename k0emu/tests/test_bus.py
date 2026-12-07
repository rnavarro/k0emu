import unittest
from k0emu.bus import Bus
from k0emu.devices import BaseDevice, MemoryDevice


class _WaitingDevice(MemoryDevice):
    def __init__(self, name, size):
        MemoryDevice.__init__(self, name, size=size)
        self.calls = []

    def wait_cycles(self, register, write):
        self.calls.append((register, write))
        return 3 if write else 5


class _FakeProcessor:
    def __init__(self):
        self.reset_count = 0

    def reset(self):
        self.reset_count += 1


class _Countdown(BaseDevice):
    """Raises an event (logged with the log's running length) every
    `period` cycles.  Register 0 reads how far it is into the period."""

    def __init__(self, name, period, log, timed=True):
        super().__init__(name)
        self.size = 1
        self.period = period
        self.log = log
        self.count = 0
        self.calls = []
        if timed:
            self.next_due = self._next_due

    def _next_due(self):
        return self.period - self.count

    def read(self, register):
        return self.count

    def write(self, register, value):
        self.period = value

    def tick(self, cycles):
        self.calls.append(cycles)
        self.count += cycles
        while self.count >= self.period:
            self.count -= self.period
            self.log.append(self.name)


class _Recorder(BaseDevice):
    """Ticks on every instruction and logs each tick."""

    def __init__(self, name, log):
        super().__init__(name)
        self.size = 1
        self.log = log

    def tick(self, cycles):
        self.log.append(self.name)


class _Peeker(BaseDevice):
    """Ticks on every instruction and logs another device's count."""

    def __init__(self, name, other, seen):
        super().__init__(name)
        self.size = 1
        self.other = other
        self.seen = seen

    def tick(self, cycles):
        self.seen.append(self.other.count)


class BusTests(unittest.TestCase):

    # read/write routing

    def test_read_routes_to_device(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem = MemoryDevice("test", size=4)
        bus.add_device(mem, (0x1000, 0x1003))
        mem.write(2, 0x42)
        self.assertEqual(bus.read(0x1002), 0x42)

    def test_write_routes_to_device(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem = MemoryDevice("test", size=4)
        bus.add_device(mem, (0x1000, 0x1003))
        bus.write(0x1001, 0x42)
        self.assertEqual(mem.read(1), 0x42)

    # address translation

    def test_device_sees_local_address(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem = MemoryDevice("test", size=4)
        bus.add_device(mem, (0x8000, 0x8003))
        bus.write(0x8003, 0x42)
        self.assertEqual(mem.read(3), 0x42)

    # unmapped addresses

    def test_read_unmapped_returns_zero(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        self.assertEqual(bus.read(0x0000), 0)

    def test_write_unmapped_does_not_raise(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        bus.write(0x0000, 0x42)  # should not raise

    # multiple devices

    def test_two_devices_at_different_ranges(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem_a = MemoryDevice("a", size=4)
        mem_b = MemoryDevice("b", size=4)
        bus.add_device(mem_a, (0x1000, 0x1003))
        bus.add_device(mem_b, (0x2000, 0x2003))
        bus.write(0x1000, 0x11)
        bus.write(0x2000, 0x22)
        self.assertEqual(bus.read(0x1000), 0x11)
        self.assertEqual(bus.read(0x2000), 0x22)

    # registration validation

    def test_overlapping_device_raises(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem_a = MemoryDevice("a", size=4)
        mem_b = MemoryDevice("b", size=2)
        bus.add_device(mem_a, (0x1000, 0x1003))
        with self.assertRaises(ValueError):
            bus.add_device(mem_b, (0x1000, 0x1001))

    def test_start_negative_raises(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem = MemoryDevice("test", size=1)
        with self.assertRaises(ValueError):
            bus.add_device(mem, (-1, -1))

    def test_end_past_address_space_raises(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem = MemoryDevice("test", size=2)
        with self.assertRaises(ValueError):
            bus.add_device(mem, (0xFFFF, 0x10000))

    def test_start_greater_than_end_raises(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem = MemoryDevice("test", size=4)
        with self.assertRaises(ValueError):
            bus.add_device(mem, (0x1003, 0x1000))

    def test_range_size_mismatch_raises(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem = MemoryDevice("test", size=4)
        with self.assertRaises(ValueError):
            bus.add_device(mem, (0x1000, 0x1001))

    # non-contiguous ranges

    def test_non_contiguous_ranges_assign_sequential_registers(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem = MemoryDevice("test", size=3)
        bus.add_device(mem, (0x1000, 0x1000), (0x2000, 0x2001))
        bus.write(0x1000, 0xAA)  # register 0
        bus.write(0x2000, 0xBB)  # register 1
        bus.write(0x2001, 0xCC)  # register 2
        self.assertEqual(mem.read(0), 0xAA)
        self.assertEqual(mem.read(1), 0xBB)
        self.assertEqual(mem.read(2), 0xCC)

    # add_device sets bus reference

    def test_add_device_sets_bus_on_device(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem = MemoryDevice("test", size=4)
        self.assertIsNone(mem.bus)
        bus.add_device(mem, (0x1000, 0x1003))
        self.assertIs(mem.bus, bus)

    # reset

    def test_reset_resets_all_devices(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem = MemoryDevice("test", size=4)
        bus.add_device(mem, (0x1000, 0x1003))
        mem.ticks = 99
        bus.reset()
        # BaseDevice.reset() is a no-op, but processor.reset() is called
        self.assertEqual(proc.reset_count, 1)

    def test_reset_resets_processor(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        bus.reset()
        self.assertEqual(proc.reset_count, 1)

    # tick

    def test_tick_fans_out_to_all_devices(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem_a = MemoryDevice("a", size=4)
        mem_b = MemoryDevice("b", size=4)
        bus.add_device(mem_a, (0x1000, 0x1003))
        bus.add_device(mem_b, (0x2000, 0x2003))
        bus.tick(5)
        self.assertEqual(mem_a.ticks, 5)
        self.assertEqual(mem_b.ticks, 5)

    def test_tick_accumulates(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem = MemoryDevice("test", size=4)
        bus.add_device(mem, (0x1000, 0x1003))
        bus.tick(3)
        bus.tick(7)
        self.assertEqual(mem.ticks, 10)

    # device lookup by name

    def test_device_finds_by_name(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem = MemoryDevice("my_ram", size=4)
        bus.add_device(mem, (0x1000, 0x1003))
        self.assertIs(bus.device("my_ram"), mem)

    def test_device_raises_for_unknown_name(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        with self.assertRaises(KeyError):
            bus.device("nonexistent")

    # subscript access

    def test_getitem_reads_address(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem = MemoryDevice("test", size=4)
        bus.add_device(mem, (0x1000, 0x1003))
        mem.write(0, 0x42)
        self.assertEqual(bus[0x1000], 0x42)

    def test_setitem_writes_address(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem = MemoryDevice("test", size=4)
        bus.add_device(mem, (0x1000, 0x1003))
        bus[0x1001] = 0x42
        self.assertEqual(mem.read(1), 0x42)

    # memory map

    def test_memory_map_empty_bus(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        entries = bus.memory_map()
        self.assertEqual(len(entries), 1)
        self.assertEqual(entries[0][0], 0x0000)
        self.assertEqual(entries[0][1], 0xFFFF)
        self.assertEqual(entries[0][2].name, "unmapped")

    def test_memory_map_single_device(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem = MemoryDevice("ram", size=4)
        bus.add_device(mem, (0x1000, 0x1003))
        entries = bus.memory_map()
        self.assertEqual(entries[0], (0x0000, 0x0FFF, bus._unmapped))
        self.assertEqual(entries[1], (0x1000, 0x1003, mem))
        self.assertEqual(entries[2], (0x1004, 0xFFFF, bus._unmapped))
        self.assertEqual(len(entries), 3)

    def test_memory_map_contiguous_addresses_collapsed(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem = MemoryDevice("ram", size=0x1000)
        bus.add_device(mem, (0x2000, 0x2FFF))
        entries = [(s, e, d.name) for s, e, d in bus.memory_map()]
        self.assertEqual(entries[1], (0x2000, 0x2FFF, "ram"))

    def test_memory_map_non_contiguous_device_has_two_entries(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem = MemoryDevice("scattered", size=3)
        bus.add_device(mem, (0x1000, 0x1000), (0x2000, 0x2001))
        names = [(s, e, d.name) for s, e, d in bus.memory_map()]
        self.assertIn((0x1000, 0x1000, "scattered"), names)
        self.assertIn((0x2000, 0x2001, "scattered"), names)

    # lazy ticking

    def _run_lazy_bus(self, lazy, steps):
        log = []
        bus = Bus(_FakeProcessor())
        bus.add_device(_Recorder("before", log), (0x1000, 0x1000))
        bus.add_device(_Countdown("a", 7, log), (0x1001, 0x1001))
        bus.add_device(_Countdown("b", 11, log), (0x1002, 0x1002))
        bus.add_device(_Recorder("after", log), (0x1003, 0x1003))
        bus.set_lazy_ticks(lazy)
        for cycles in steps:
            bus.tick(cycles)
            log.append("|")
        bus.sync()
        return bus, log

    def test_lazy_ticks_raise_events_in_the_same_tick_and_order(self):
        steps = [1, 2, 3, 4, 5, 6] * 5
        _, eager_log = self._run_lazy_bus(False, steps)
        _, lazy_log = self._run_lazy_bus(True, steps)
        self.assertEqual(lazy_log, eager_log)

    def test_lazy_device_is_ticked_with_owed_cycles_when_due(self):
        bus, _ = self._run_lazy_bus(True, [2, 2, 2, 2])
        a = bus.device("a")
        # due at 7, reached on the 4th tick: the 6 cycles before it, then
        # that tick's own 2 in registration order
        self.assertEqual(a.calls, [6, 2])
        self.assertEqual(bus.device("b").calls, [6, 2])

    def test_devices_ticked_before_a_due_device_see_owed_cycles(self):
        def run(lazy):
            log = []
            seen = []
            bus = Bus(_FakeProcessor())
            counter = _Countdown("c", 100, log)
            bus.add_device(_Peeker("p", counter, seen), (0x1000, 0x1000))
            bus.add_device(counter, (0x1001, 0x1001))
            bus.add_device(_Countdown("due", 7, log), (0x1002, 0x1002))
            bus.set_lazy_ticks(lazy)
            for cycles in [2, 2, 2, 2, 2]:
                bus.tick(cycles)
            return seen
        # "due" is due on the 4th tick.  Ticked every time, the counter has
        # seen 3 ticks of 2 when the peeker (registered before it) looks.
        # Between due points a direct look at a lazy device is stale; that
        # is what Bus.sync() is for.
        self.assertEqual(run(False)[3], 6)
        self.assertEqual(run(True)[3], 6)

    def test_synced_access_reads_next_due_once(self):
        log = []
        bus = Bus(_FakeProcessor())
        dev = _Countdown("x", 100, log)
        calls = []

        def next_due():
            calls.append(1)
            return dev.period - dev.count
        dev.next_due = next_due
        bus.add_device(dev, (0x1000, 0x1000))
        bus.tick(3)
        del calls[:]
        bus.read(0x1000)
        self.assertEqual(len(calls), 1)
        del calls[:]
        bus.tick(1)
        bus.write(0x1000, 50)
        self.assertEqual(len(calls), 1)

    def test_counting_device_with_a_replaced_tick_still_gets_calls(self):
        log = []
        bus = Bus(_FakeProcessor())
        mem = MemoryDevice("ram", size=1)
        calls = []
        mem.tick = calls.append
        bus.add_device(mem, (0x2000, 0x2000))
        bus.add_device(_Countdown("x", 5, log), (0x1000, 0x1000))
        bus.tick(3)
        bus.tick(3)
        self.assertEqual(calls, [3, 3])  # owed 3, then the due tick's 3

    def test_counting_device_counts_without_tick_calls(self):
        log = []
        bus = Bus(_FakeProcessor())
        mem = MemoryDevice("ram", size=1)
        bus.add_device(mem, (0x2000, 0x2000))
        bus.add_device(_Countdown("x", 5, log), (0x1000, 0x1000))
        self.assertEqual(bus._counted, [mem])
        bus.tick(3)
        bus.tick(3)
        self.assertEqual(mem.ticks, 6)
        bus.tick(1)
        bus.sync()
        self.assertEqual(mem.ticks, 7)

    def test_map_version_counts_mapping_and_sync_changes(self):
        bus = Bus(_FakeProcessor())
        v0 = bus._map_version
        mem = MemoryDevice("ram", size=1)
        bus.add_device(mem, (0x2000, 0x2000))
        v1 = bus._map_version
        self.assertGreater(v1, v0)
        bus.set_sync_on_access(mem, True)
        self.assertGreater(bus._map_version, v1)

    # due-only crossings

    def _run_modes(self, build, steps):
        """Logs of the same run ticked every time, lazily, and due-only."""
        logs = []
        for mode in ("eager", "lazy", "due_only"):
            log = []
            bus = Bus(_FakeProcessor())
            build(bus, log)
            bus.set_lazy_ticks(mode != "eager")
            if mode == "due_only":
                self.assertTrue(bus.set_due_only(True))
            for cycles in steps:
                bus.tick(cycles)
                log.append("|")
            bus.sync()
            logs.append(log)
        return logs

    def test_due_only_raises_events_in_the_same_ticks_and_order(self):
        def build(bus, log):
            bus.add_device(_Recorder("before", log), (0x1000, 0x1000))
            bus.add_device(_Countdown("a", 7, log), (0x1001, 0x1001))
            bus.add_device(_Countdown("b", 11, log), (0x1002, 0x1002))
            bus.add_device(_Countdown("c", 23, log), (0x1003, 0x1003))
            bus.add_device(_Recorder("after", log), (0x1004, 0x1004))
        eager, lazy, due_only = self._run_modes(build, [1, 2, 3, 4, 5, 6] * 20)
        self.assertEqual(lazy, eager)
        self.assertEqual(due_only, eager)

    def test_due_only_ticks_only_the_due_device(self):
        log = []
        bus = Bus(_FakeProcessor())
        a = _Countdown("a", 7, log)
        b = _Countdown("b", 100, log)
        bus.add_device(a, (0x1001, 0x1001))
        bus.add_device(b, (0x1002, 0x1002))
        bus.set_due_only(True)
        for _ in range(4):
            bus.tick(2)                     # a due on the 4th tick
        self.assertEqual(a.calls, [6, 2])
        self.assertEqual(b.calls, [])       # not due: still owed
        bus.sync()
        self.assertEqual(b.calls, [8])
        self.assertEqual(log, ["a"])

    def test_notify_keeps_a_driven_device_exact(self):
        class Driver(_Countdown):
            """Every period, halves `other`'s period (changes its next_due
            from outside its tick)."""
            def __init__(self, name, period, log, other, notify):
                super().__init__(name, period, log)
                self.other = other
                self.notify = notify

            def tick(self, cycles):
                before = len(self.log)
                super().tick(cycles)
                if len(self.log) != before:
                    self.bus.sync_device(self.other)
                    self.other.period = max(2, self.other.period // 2)
                    if self.notify:
                        self.bus.notify(self.other)

        def run(mode, notify, driver_first):
            log = []
            bus = Bus(_FakeProcessor())
            other = _Countdown("other", 40, log)
            driver = Driver("driver", 9, log, other, notify)
            devices = [(driver, 0x1000), (other, 0x1001)]
            if not driver_first:
                devices.reverse()
            for device, address in devices:
                bus.add_device(device, (address, address))
            bus.set_lazy_ticks(mode != "eager")
            bus.set_due_only(mode == "due_only")
            for cycles in [3, 1, 4, 1, 5, 9, 2, 6] * 12:
                bus.tick(cycles)
                log.append("|")
            bus.sync()
            return log
        for driver_first in (True, False):
            reference = run("eager", True, driver_first)
            self.assertEqual(run("lazy", True, driver_first), reference)
            self.assertEqual(run("due_only", True, driver_first), reference)

    def test_sync_device_brings_one_device_up_to_date(self):
        log = []
        bus = Bus(_FakeProcessor())
        a = _Countdown("a", 100, log)
        b = _Countdown("b", 100, log)
        bus.add_device(a, (0x1001, 0x1001))
        bus.add_device(b, (0x1002, 0x1002))
        bus.set_due_only(True)
        bus.tick(5)
        bus.tick(6)
        bus.sync_device(a)
        self.assertEqual((a.count, b.count), (11, 0))
        bus.sync()
        self.assertEqual(b.count, 11)

    def test_due_only_off_by_default_and_counting_devices_stay_exact(self):
        bus = Bus(_FakeProcessor())
        self.assertFalse(bus._due_only)
        log = []
        mem = MemoryDevice("ram", size=1)
        bus.add_device(mem, (0x2000, 0x2000))
        bus.add_device(_Countdown("x", 5, log), (0x1000, 0x1000))
        bus.set_due_only(True)
        for _ in range(9):
            bus.tick(3)
        self.assertEqual(mem.ticks, 27)

    def test_owed_cycles(self):
        log = []
        bus = Bus(_FakeProcessor())
        bus.add_device(_Countdown("x", 10, log), (0x1000, 0x1000))
        bus.tick(3)
        bus.tick(4)
        self.assertEqual(bus.owed_cycles, 7)
        bus.tick(3)  # due
        self.assertEqual(bus.owed_cycles, 0)
        bus.set_lazy_ticks(False)
        bus.tick(3)
        self.assertEqual(bus.owed_cycles, 0)

    def test_set_sync_on_access_after_add_device(self):
        log = []
        bus = Bus(_FakeProcessor())
        mem = MemoryDevice("ram", size=1)
        bus.add_device(mem, (0x2000, 0x2000))
        dev = _Countdown("x", 100, log)
        bus.add_device(dev, (0x1000, 0x1000))
        bus.set_sync_on_access(mem, True)
        bus.tick(3)
        bus.read(0x2000)
        self.assertEqual(dev.calls, [3])
        bus.set_sync_on_access(mem, False)
        bus.tick(2)
        bus.read(0x2000)
        self.assertEqual(dev.calls, [3])

    def test_device_that_ticks_without_next_due_is_ticked_every_time(self):
        log = []
        bus = Bus(_FakeProcessor())
        dev = _Countdown("x", 5, log, timed=False)
        bus.add_device(dev, (0x1000, 0x1000))
        bus.tick(1)
        bus.tick(1)
        self.assertEqual(dev.calls, [1, 1])

    def test_read_of_lazy_device_sees_current_state(self):
        log = []
        bus = Bus(_FakeProcessor())
        dev = _Countdown("x", 100, log)
        bus.add_device(dev, (0x1000, 0x1000))
        bus.tick(3)
        bus.tick(4)
        self.assertEqual(bus.read(0x1000), 7)

    def test_write_to_lazy_device_reschedules(self):
        log = []
        bus = Bus(_FakeProcessor())
        dev = _Countdown("x", 100, log)
        bus.add_device(dev, (0x1000, 0x1000))
        bus.tick(3)
        bus.write(0x1000, 5)  # now due 2 cycles after the 3 it has seen
        bus.tick(1)
        self.assertEqual(log, [])
        bus.tick(1)
        self.assertEqual(log, ["x"])

    def test_counting_device_ticks_include_owed_cycles(self):
        log = []
        bus = Bus(_FakeProcessor())
        mem = MemoryDevice("ram", size=1)
        bus.add_device(mem, (0x2000, 0x2000))
        bus.add_device(_Countdown("x", 100, log), (0x1000, 0x1000))
        bus.tick(3)
        bus.tick(4)
        self.assertEqual(mem.ticks, 7)
        mem.ticks = 1
        bus.tick(2)
        self.assertEqual(mem.ticks, 3)
        bus.sync()
        self.assertEqual(mem.ticks, 3)

    def test_memory_access_does_not_sync(self):
        log = []
        bus = Bus(_FakeProcessor())
        mem = MemoryDevice("ram", size=1)
        bus.add_device(mem, (0x2000, 0x2000))
        dev = _Countdown("x", 100, log)
        bus.add_device(dev, (0x1000, 0x1000))
        bus.tick(3)
        bus.write(0x2000, 1)
        bus.read(0x2000)
        self.assertEqual(dev.calls, [])

    def test_reset_syncs_lazy_devices_first(self):
        log = []
        bus = Bus(_FakeProcessor())
        dev = _Countdown("x", 100, log)
        bus.add_device(dev, (0x1000, 0x1000))
        bus.tick(3)
        bus.reset()
        self.assertEqual(dev.calls, [3])

    def test_memory_map_returns_device_objects(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem = MemoryDevice("ram", size=4)
        bus.add_device(mem, (0x1000, 0x1003))
        entries = bus.memory_map()
        self.assertIs(entries[1][2], mem)

    # wait cycles

    def test_wait_cycles_unmapped_is_zero(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        self.assertEqual(bus.wait_cycles(0x0000, False), 0)
        self.assertEqual(bus.wait_cycles(0x0000, True), 0)

    def test_wait_cycles_default_device_is_zero(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        mem = MemoryDevice("ram", size=4)
        bus.add_device(mem, (0x1000, 0x1003))
        self.assertEqual(bus.wait_cycles(0x1002, False), 0)
        self.assertEqual(bus.wait_cycles(0x1002, True), 0)

    def test_wait_cycles_routes_to_device_register(self):
        proc = _FakeProcessor()
        bus = Bus(proc)
        dev = _WaitingDevice("waiting", size=3)
        bus.add_device(dev, (0x1000, 0x1000), (0x2000, 0x2001))
        self.assertEqual(bus.wait_cycles(0x2001, False), 5)
        self.assertEqual(bus.wait_cycles(0x2000, True), 3)
        self.assertEqual(dev.calls, [(2, False), (1, True)])

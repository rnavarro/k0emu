"""Native (Rust) backend for Processor.run(), opt-in.

    from k0emu import native
    native.enable(proc, "/path/to/libk0emu_native.so")

or set K0EMU_NATIVE=/path/to/libk0emu_native.so before a Processor is built.

The native core (k0emu-native/) executes instructions on the same memory
Python uses -- every plain MemoryDevice's bytearray, and the bytes of devices
that declare `plain_read` -- and returns to Python whenever Python must act:

* an instruction that touches anything else (a device, a synced or replaced
  address) or that the core has not ported runs in Python, through step();
* an instruction that reaches the bus's next due point is finished in
  Python: the bus is ticked and the halt rewind and interrupt check follow,
  exactly as in Processor.run();
* an interrupt to dispatch is dispatched by Python;
* until_cycle, max_steps and stop_pcs end the run as in Processor.run().

So the run is the same as Processor.run()'s, instruction for instruction;
the native core is only used where it can be.  It is used only with k0emu's
own Bus, no device ticked eagerly, the bus's read/write/tick not replaced, and
the register file (FEE0-FEFF) and SP/PSW (FF1C-FF1E) in plain memory; any
other run() is the Python one.
"""

import os

from k0emu.bus import Bus
from k0emu.devices import BaseDevice, MemoryDevice

EXIT_LIMIT = 0
EXIT_PY = 1
EXIT_DUE = 2
EXIT_DISPATCH = 3
EXIT_DEVICE = 8
EXIT_ERROR = 9
VERSION = 2
NEVER = 1 << 62
NONE = (1 << 64) - 1

KIND_DEVICE = 0
KIND_RAM = 1
KIND_ROM = 2
KIND_READ = 3
KIND_INTC = 4

_CDEF = """
typedef struct {
    uint32_t pc, inst_cycles, run_state, interrupt_delayed,
             halt_rewind_pending, pending, pending_high, exit_reason;
    uint64_t total_cycles, owed, due, until_cycle, max_steps, done,
             last_cycles;
} k0n_state;
typedef struct {
    const uint8_t *kind;
    const uint8_t *buf;
    const uint32_t *off;
    const uint8_t *hs;
    uint8_t *const *bufs;
    const uint64_t *lens;
    uint32_t nbufs;
    uint8_t *trace;
    const uint8_t *stop;
    void *slice;
} k0n_map;
typedef struct {
    void *handle;
    void *tick, *effects, *due;
    uint64_t synced, abs_due;
    uint32_t order;
    int32_t source;
    int64_t ratio_num, ratio_den;
} k0n_entry;
typedef struct {
    uint64_t elapsed, py_due;
    uint8_t *regs;
    uint32_t intc_order, intc_dirty;
    int32_t result;
    uint32_t result_high;
    int32_t pending;
    uint32_t nsources;
    const uint8_t *src_offset;
    const uint8_t *src_bit;
    uint32_t nentries;
    k0n_entry *entries;
    uint64_t passes;
    int32_t failed;
    uint64_t py_horizon;
    uint32_t shadow, shadow_hit;
    uint64_t accesses;
    uint32_t dispatch;
    uint64_t *log;
    uint32_t log_cap, log_len;
    const uint16_t *src_vector;
    uint32_t py_cause;
    int32_t py_addr;
} k0n_slice;
uint32_t k0n_version(void);
uint32_t k0n_run(k0n_state *st, const k0n_map *map);
"""

_LIBS = {}


def _load(path):
    lib = _LIBS.get(path)
    if lib is None:
        from cffi import FFI
        ffi = FFI()
        ffi.cdef(_CDEF)
        lib = (ffi, ffi.dlopen(path))
        _LIBS[path] = lib
    return lib


def declares_plain_read(cls):
    """True if `cls` has plain_read set by a class at or below the one that
    defines its read()."""
    marker = reader = None
    for i, klass in enumerate(cls.__mro__):
        if marker is None and "plain_read" in vars(klass):
            marker = i
        if reader is None and "read" in vars(klass):
            reader = i
    return (marker is not None and reader is not None and marker <= reader
            and bool(vars(cls.__mro__[marker])["plain_read"]))


def enable(proc, path=None):
    """Use the native core for proc.run().  Returns the backend."""
    path = path or os.environ.get("K0EMU_NATIVE")
    if not path:
        raise ValueError("no native library: pass a path or set K0EMU_NATIVE")
    proc.native = Native(path)
    return proc.native


class Native:
    def __init__(self, path):
        self.ffi, self.lib = _load(path)
        self.path = path
        version = self.lib.k0n_version()
        if version != VERSION:
            raise RuntimeError("%s: native core version %d, need %d"
                               % (path, version, VERSION))
        self.state = self.ffi.new("k0n_state *")
        self.cmap = self.ffi.new("k0n_map *")
        self._kind = self.ffi.new("uint8_t[65536]")
        self._buf = self.ffi.new("uint8_t[65536]")
        self._off = self.ffi.new("uint32_t[65536]")
        self._hs = self.ffi.new("uint8_t[65536]")
        self.cmap.kind = self._kind
        self.cmap.buf = self._buf
        self.cmap.off = self._off
        self.cmap.hs = self._hs
        self._signature = None
        self._usable = False
        self._devices = ()          # (device, kind, writable, hs) per buffer
        self.stats = {"native": 0, "python": 0, "due": 0, "dispatch": 0,
                      "calls": 0, "passes": 0, "accesses": 0,
                      "shadow": 0, "dispatched": 0}
        self.cmap.slice = self.ffi.NULL
        self._slice_wanted = os.environ.get("K0EMU_SLICE", "") not in ("", "0")
        self._slice = None          # _SliceSetup while the slice is in use

    def __deepcopy__(self, memo):
        # cffi objects do not copy; a copied machine gets a fresh backend on
        # the same library (its map is rebuilt on the first run()).
        return Native(self.path)

    # -- the address map ------------------------------------------------------

    def _plain_kind(self, device, address, sync_at):
        if sync_at is not None and sync_at[address]:
            return KIND_DEVICE
        fields = vars(device)
        if "read" in fields or "write" in fields or "wait_cycles" in fields:
            return KIND_DEVICE
        cls = type(device)
        if cls is MemoryDevice:
            return KIND_RAM if device._writable else KIND_ROM
        if (declares_plain_read(cls) and "plain_read" not in fields
                and cls.wait_cycles is BaseDevice.wait_cycles):
            return KIND_READ
        return KIND_DEVICE

    def _build(self, bus):
        devices = bus._devices_by_address
        registers = bus._device_registers_by_address
        sync_at = getattr(bus, "_sync_at", None)
        index = {}
        plain = []
        for address, device in enumerate(devices):
            kind = self._plain_kind(device, address, sync_at)
            self._kind[address] = kind
            if kind == KIND_DEVICE:
                continue
            i = index.get(device)
            if i is None:
                if len(plain) >= 255:
                    raise RuntimeError("too many plain devices")
                i = index[device] = len(plain)
                plain.append((device, kind, device._writable
                              if kind != KIND_READ else None,
                              device.high_speed))
            self._buf[address] = i
            self._off[address] = registers[address]
            self._hs[address] = 1 if device.high_speed else 0
        self._devices = tuple(plain)
        self._bufs = self.ffi.new("uint8_t *[]", max(1, len(plain)))
        self._lens = self.ffi.new("uint64_t[]", max(1, len(plain)))
        self.cmap.bufs = self._bufs
        self.cmap.lens = self._lens
        self.cmap.nbufs = len(plain)
        for address in list(range(0xFEE0, 0xFF00)) + [0xFF1C, 0xFF1D, 0xFF1E]:
            if self._kind[address] != KIND_RAM:
                return False
        return True

    def usable(self, proc):
        """True if this run() can use the native core."""
        bus = proc.bus
        if (type(bus) is not Bus or "read" in vars(bus)
                or "write" in vars(bus) or "tick" in vars(bus)
                or getattr(bus, "_eager", None) is None or bus._eager
                or not hasattr(bus, "_due")):
            return False
        signature = (id(bus), len(bus._all_devices),
                     getattr(bus, "_map_version", 0))
        if signature != self._signature:
            self._usable = self._build(bus)
            self._signature = signature
            self._slice = (_SliceSetup.build(self, bus)
                           if self._usable and self._slice_wanted else None)
            if self._slice is not None:
                self._slice.map_intc(self, bus)
        if self._slice is not None and not self._slice.still_valid(bus):
            self._slice = None
            self._signature = None
            return False
        if not self._usable:
            return False
        for device, kind, writable, high_speed in self._devices:
            fields = vars(device)
            if ("read" in fields or "write" in fields
                    or "wait_cycles" in fields or "plain_read" in fields
                    or device.high_speed != high_speed
                    or (writable is not None
                        and device._writable != writable)):
                self._signature = None   # rebuild next time
                return False
        return True

    # -- running ----------------------------------------------------------------

    def run(self, proc, max_steps, until_cycle, stop_pcs, step):
        """Processor.run() through the native core.  `step` is the
        unreplaced Processor.step."""
        ffi, lib, st, cmap = self.ffi, self.lib, self.state, self.cmap
        bus = proc.bus
        # Pointers are taken afresh for every run(): a device may rebind
        # _data (flash erase does), and the cdata objects in `keep` hold the
        # buffers for the duration of the call.
        keep = []
        for i, (device, _, _, _) in enumerate(self._devices):
            data = device._data
            cdata = ffi.from_buffer(data, require_writable=True)
            keep.append(cdata)
            self._bufs[i] = cdata
            self._lens[i] = len(data)
        trace = proc.pc_trace
        if trace is not None and len(trace) >= 0x10000:
            cdata = ffi.from_buffer(trace, require_writable=True)
            keep.append(cdata)
            cmap.trace = cdata
        else:
            cmap.trace = ffi.NULL
        stop = None
        if stop_pcs is not None:
            stop = bytearray(0x10000)
            for pc in stop_pcs:
                if 0 <= pc < 0x10000:
                    stop[pc] = 1
            cdata = ffi.from_buffer(stop)
            keep.append(cdata)
            cmap.stop = cdata
        else:
            cmap.stop = ffi.NULL
        stats = self.stats
        done = 0
        proc._stop = False
        try:
            while done < max_steps:
                if until_cycle is not None and \
                        proc._total_cycles >= until_cycle:
                    break
                st.pc = proc.pc
                st.inst_cycles = proc._inst_cycles
                st.run_state = proc.run_state
                st.interrupt_delayed = 1 if proc._interrupt_delayed else 0
                st.halt_rewind_pending = 1 if proc._halt_rewind_pending else 0
                pending = bus.pending_interrupt
                st.pending = 0 if pending is None else 1
                st.pending_high = 1 if (pending is not None
                                        and pending.high_priority) else 0
                st.total_cycles = proc._total_cycles
                st.owed = bus._owed
                st.due = bus._due
                st.until_cycle = NONE if until_cycle is None else until_cycle
                st.max_steps = max_steps - done
                sl = self._slice
                if sl is not None:
                    sl.enter(bus, keep)
                    cmap.slice = sl.c
                else:
                    cmap.slice = ffi.NULL
                reason = lib.k0n_run(st, cmap)
                stats["calls"] += 1
                proc.pc = st.pc
                proc._inst_cycles = st.inst_cycles
                proc.run_state = st.run_state
                proc._interrupt_delayed = bool(st.interrupt_delayed)
                proc._halt_rewind_pending = bool(st.halt_rewind_pending)
                proc._total_cycles = st.total_cycles
                bus._owed = st.owed
                if sl is not None:
                    # the mirror back before any Python runs (and before
                    # an exception leaves the run)
                    stats["passes"] += sl.leave(bus, st)
                    stats["accesses"] += sl.c.accesses
                    stats["dispatched"] += sl.c.log_len
                    if reason == EXIT_DEVICE:
                        done += st.done
                        raise sl.failure()
                if reason == EXIT_ERROR:
                    # (a panic: the state is unspecified, but what the
                    # native side holds is written back first)
                    raise RuntimeError("native core failed (panic)")
                if sl is not None and sl.c.shadow_hit:
                    stats["shadow"] += 1
                    if sl.shadow_mode != "2":
                        sl.shadow_check(bus)
                done += st.done
                stats["native"] += st.done
                if reason == EXIT_LIMIT:
                    break
                if reason == EXIT_PY:
                    stats["python"] += 1
                    if sl is not None:
                        sl.count_exit(bus, stats)
                    step(proc)
                elif reason == EXIT_DUE:
                    stats["due"] += 1
                    self._finish(proc, bus, st.last_cycles)
                elif reason == EXIT_DISPATCH:
                    stats["dispatch"] += 1
                    proc._dispatch(proc.read_psw(), bus.pending_interrupt)
                else:
                    raise RuntimeError("native core: exit %d" % reason)
                done += 1
                if proc._stop:
                    break
                if stop_pcs is not None and proc.pc in stop_pcs:
                    break
        except BaseException:
            proc.steps_run = done
            raise
        finally:
            del keep
        proc._stop = False
        return done

    @staticmethod
    def _finish(proc, bus, cycles):
        """The rest of an instruction the native core ran up to the bus's
        due point: Processor.run()'s tick, halt rewind and interrupt check."""
        bus.tick(cycles)
        if proc._halt_rewind_pending:
            proc._halt_rewind_pending = False
            if bus.pending_interrupt is None:
                proc.pc -= 2
                proc.run_state = 1   # RunState.HALTED
        if proc._interrupt_delayed:
            proc._interrupt_delayed = False
        else:
            psw = proc.read_psw()
            if psw & 0x80:
                pending = bus.pending_interrupt
                if pending is not None and (
                        (psw & 0x02) or pending.high_priority):
                    proc._dispatch(psw, pending)


class _SliceSetup:
    """The due-path slice for one bus (docs/engine-slice.md): which timed
    devices are native entries, and the mirror of Python's due-only
    bookkeeping passed to the native core at each run entry and written back
    at each exit."""

    @classmethod
    def build(cls, native, bus):
        from k0emu.devices import InterruptControllerDevice
        from k0emu.rustdev import RustDevice
        intc = bus._lazy_intc
        if intc is None or not isinstance(intc, InterruptControllerDevice):
            return None
        for name in ("tick", "interrupt", "_changed", "acknowledge_interrupt",
                     "lazy_next_due"):
            if name in vars(intc):
                return None
        if (type(intc).tick is not InterruptControllerDevice.tick
                or type(intc).interrupt is not InterruptControllerDevice.interrupt
                or type(intc)._changed is not InterruptControllerDevice._changed):
            return None
        entries = []
        for device in bus._timed:
            if not isinstance(device, RustDevice):
                continue
            fields = vars(device)
            if ("tick" in fields or "next_due" in fields
                    or type(device).tick is not RustDevice.tick
                    or type(device).next_due is not RustDevice.next_due
                    or len(device.interrupts) != 1
                    or not hasattr(device, "_ratio")):
                continue
            try:
                device._lib.k0e_dev_due
            except AttributeError:
                continue
            source = intc._connections.get((device, device.interrupts[0]))
            if source is None:
                continue
            entries.append((device, source))
        if not entries:
            return None
        if not bus._due_only:
            # Exact either way (k0board's due contract); the slice mirrors
            # the due-only bookkeeping.
            bus.set_due_only(True)
            if not bus._due_only:
                return None
        return cls(native, bus, intc, entries)

    def __init__(self, native, bus, intc, entries):
        ffi = self.ffi = native.ffi
        self.intc = intc
        self.devices = tuple(d for d, _ in entries)
        native_set = set(self.devices)
        self.python_timed = tuple(d for d in bus._timed if d not in native_set)
        # Lazily ticked Python devices whose tick runs: their interrupt
        # horizon bounds how long an IF access may leave them behind.
        self.python_called = tuple(d for d in bus._called
                                   if d not in native_set)
        self.counted = tuple(bus._counted)
        self._timed_ids = tuple(id(d) for d in bus._timed)
        self.c = ffi.new("k0n_slice *")
        self.shadow_mode = os.environ.get("K0EMU_SLICE_SHADOW", "")
        self.c.shadow = 1 if self.shadow_mode not in ("", "0") else 0
        self._entries = ffi.new("k0n_entry[]", len(entries))
        self.c.entries = self._entries
        self.c.nentries = len(entries)
        sources = intc._SOURCES
        self._offsets = ffi.new("uint8_t[]", [s[0] for s in sources])
        self._bits = ffi.new("uint8_t[]", [s[1] for s in sources])
        self.vectors = tuple(s[2] for s in sources)
        self.c.src_offset = self._offsets
        self.c.src_bit = self._bits
        self.c.nsources = len(sources)
        self.c.intc_order = bus._order[intc]
        self._vectors = ffi.new("uint16_t[]", [s[2] for s in sources])
        self.c.src_vector = self._vectors
        self._log = ffi.new("uint64_t[]", 2 * self.LOG_CAP)
        self.c.log = self._log
        self.c.log_cap = self.LOG_CAP
        self.counts_acks = _counts_acks(intc)
        self.c.dispatch = 1 if (self.counts_acks is not None
                                and _plain_dispatch(native, bus, sources)) else 0
        for i, (device, source) in enumerate(entries):
            e = self._entries[i]
            e.order = bus._order[device]
            e.source = source
        self._pending = {}
        self.dispatched = 0
        self._regs_obj = None
        self._regs_buf = None
        self._handles = [None] * len(entries)

    def map_intc(self, native, bus):
        """Hand the controller's registers to the native core (KIND_INTC),
        when its read and write are InterruptControllerDevice's own."""
        from k0emu.devices import InterruptControllerDevice
        intc = self.intc
        cls = type(intc)
        if ("read" in vars(intc) or "write" in vars(intc)
                or "wait_cycles" in vars(intc)
                or cls.read is not InterruptControllerDevice.read
                or cls.write is not InterruptControllerDevice.write
                or cls.wait_cycles is not BaseDevice.wait_cycles):
            return
        devices = bus._devices_by_address
        registers = bus._device_registers_by_address
        for address in range(len(devices)):
            if devices[address] is intc and registers[address] < 12:
                native._kind[address] = KIND_INTC
                native._off[address] = registers[address]
                native._hs[address] = 1 if intc.high_speed else 0

    LOG_CAP = 1024

    def still_valid(self, bus):
        if self.c.dispatch:
            fields = vars(bus.processor)
            for name in _DISPATCH_METHODS:
                if name in fields:
                    return False
            if "acknowledge_interrupt" in vars(bus) or \
                    "acknowledge_interrupt" in vars(self.intc):
                return False
        return (bus._due_only and bus._lazy_intc is self.intc
                and tuple(id(d) for d in bus._timed) == self._timed_ids)

    def _ptr(self, other_ffi, cdata):
        return self.ffi.cast("void *", int(other_ffi.cast("uintptr_t", cdata)))

    def enter(self, bus, keep):
        c = self.c
        intc = self.intc
        abs_due = bus._abs_due
        synced = bus._synced
        c.elapsed = bus._elapsed
        py_due = NEVER
        for device in self.python_timed:
            d = abs_due[device]
            if d < py_due:
                py_due = d
        c.py_due = py_due
        regs = intc._regs
        if regs is not self._regs_obj:
            # (reset() rebinds _regs)
            self._regs_obj = regs
            self._regs_buf = self.ffi.from_buffer(regs, require_writable=True)
            c.regs = self._regs_buf
        c.intc_dirty = 1 if intc._dirty else 0
        result = intc._result
        c.result = -1 if result is None else result.source_index
        c.result_high = 1 if (result is not None and result.high_priority) else 0
        pending = bus.pending_interrupt
        c.pending = -1 if pending is None else pending.source_index
        c.passes = 0
        c.failed = -1
        c.accesses = 0
        c.shadow_hit = 0
        c.log_len = 0
        horizon = NEVER
        bound = None
        for device in self.python_called:
            fn = getattr(device, "fastforward_horizon", None)
            if fn is None:
                horizon = 0            # cannot bound it: flush every time
                bound = device
                break
            h = fn(_always)
            if h is not None:
                h += synced[device]
                if h < horizon:
                    horizon = h
                    bound = device
        self._bound = bound
        c.py_horizon = horizon
        self._dirty0 = c.intc_dirty
        self._elapsed0 = c.elapsed
        handles = self._handles
        for i, device in enumerate(self.devices):
            e = self._entries[i]
            handle = device._handle
            if handle is not handles[i]:
                dffi, lib = device._ffi, device._lib
                e.handle = self._ptr(dffi, handle)
                e.tick = self._ptr(dffi, lib.k0e_dev_tick)
                e.effects = self._ptr(dffi, lib.k0e_dev_effects)
                e.due = self._ptr(dffi, lib.k0e_dev_due)
                handles[i] = handle
            e.synced = synced[device]
            e.abs_due = abs_due[device]
            p, q = device._ratio()
            e.ratio_num = p
            e.ratio_den = q

    def _interrupt(self, index, high):
        if index < 0:
            return None
        key = (index, bool(high))
        obj = self._pending.get(key)
        if obj is None:
            from k0emu.bus import PendingInterrupt
            obj = self._pending[key] = PendingInterrupt(
                index, bool(high), self.vectors[index])
        return obj

    @staticmethod
    def _same(obj, index, high):
        if obj is None:
            return index < 0
        return obj.source_index == index and bool(obj.high_priority) == bool(high)

    def leave(self, bus, st):
        """Write the mirror back; returns the number of native passes."""
        c = self.c
        passes = c.passes
        if (not passes and c.failed < 0 and not c.accesses
                and not c.log_len
                and c.elapsed == self._elapsed0
                and c.intc_dirty == self._dirty0):
            return 0
        intc = self.intc
        synced = bus._synced
        abs_due = bus._abs_due
        bus._elapsed = c.elapsed
        for i, device in enumerate(self.devices):
            e = self._entries[i]
            synced[device] = e.synced
            abs_due[device] = e.abs_due
        delta = c.elapsed - self._elapsed0
        if delta:
            for device in self.counted:
                device._ticks += delta
        intc._dirty = bool(c.intc_dirty)
        if not self._same(intc._result, c.result, c.result_high):
            intc._result = self._interrupt(c.result, c.result_high)
        if not self._same(bus.pending_interrupt, c.pending, st.pending_high):
            if self._same(intc._result, c.pending, st.pending_high):
                bus.pending_interrupt = intc._result
            else:
                bus.pending_interrupt = self._interrupt(c.pending,
                                                        st.pending_high)
        n = c.log_len
        if n:
            # Processor._dispatch's acknowledge: the controller's count and
            # log, in order (ConfiguredInterruptController).
            if self.counts_acks:
                intc.acknowledged += n
                log = intc.dispatch_log
                if log is not None:
                    raw = self._log
                    for i in range(n):
                        log.append((int(raw[2 * i]), int(raw[2 * i + 1])))
            self.dispatched += n
        bus._update_due()
        return passes

    _CAUSES = ("other", "device", "horizon", "mask", "shadow")

    def count_exit(self, bus, stats):
        """Exit statistics: why this instruction runs in Python."""
        c = self.c
        cause = self._CAUSES[c.py_cause] if c.py_cause < 5 else "?"
        if cause == "device" and c.py_addr >= 0:
            cause += ":" + bus._devices_by_address[c.py_addr].name
        elif cause == "horizon" and self._bound is not None:
            cause += ":" + self._bound.name
        key = "py:" + cause
        stats[key] = stats.get(key, 0) + 1

    def shadow_check(self, bus):
        """K0EMU_SLICE_SHADOW: the native core would have done this IF access
        bringing only the native devices up to date.  Check that bringing
        every device up to date (what Python does) changes neither the
        controller's registers nor any Python device's due point."""
        intc = self.intc
        abs_due = bus._abs_due
        if self.shadow_mode != "3":
            for device in self.devices:
                bus.sync_device(device)
        regs = bytes(intc._regs)
        before = [abs_due[d] for d in self.python_timed]
        bus.sync()
        after = [abs_due[d] for d in self.python_timed]
        if bytes(intc._regs) != regs or after != before:
            changed = [d.name for d, x, y in zip(self.python_timed, before,
                                                  after) if x != y]
            raise AssertionError(
                "slice shadow check failed at cycle %d: registers %s -> %s, "
                "due changed for %s" % (bus.processor.total_cycles, regs.hex(),
                                        bytes(intc._regs).hex(), changed))

    def failure(self):
        from k0emu.rustdev import NativeError
        device = self.devices[self.c.failed]
        try:
            text = device._text(error=1)
        except Exception:
            text = "?"
        return NativeError("%s: native due pass failed: %s"
                           % (device.name, text))


def _always(device, name):
    return True


# Processor methods native dispatch reproduces: replaced on the instance or
# the class, dispatch returns to Python.
_DISPATCH_METHODS = ("_dispatch", "_push", "_push_word", "read_psw",
                     "write_psw", "read_sp", "write_sp", "read_memory_word")


def _counts_acks(intc):
    """How the controller's acknowledge_interrupt behaves, if native
    dispatch reproduces it: False for InterruptControllerDevice's own, True
    for k0board's ConfiguredInterruptController (it also counts and logs),
    None otherwise."""
    from k0emu.devices import InterruptControllerDevice
    method = type(intc).acknowledge_interrupt
    if method is InterruptControllerDevice.acknowledge_interrupt:
        return False
    if (method.__qualname__ == "ConfiguredInterruptController.acknowledge_interrupt"
            and method.__module__ == "k0board.devices.interrupt"):
        return True
    return None


def _plain_dispatch(native, bus, sources):
    """True if native dispatch can reproduce Processor._dispatch on this bus:
    the processor's dispatch path unreplaced, and every vector plain."""
    from k0emu.processor import Processor
    proc = bus.processor
    fields = vars(proc)
    for name in _DISPATCH_METHODS:
        if name in fields or getattr(type(proc), name) is not getattr(
                Processor, name):
            return False
    if "acknowledge_interrupt" in vars(bus):
        return False
    for _offset, _bit, vector in sources:
        for address in (vector, (vector + 1) & 0xFFFF):
            if native._kind[address] not in (KIND_RAM, KIND_ROM, KIND_READ):
                return False
    return True

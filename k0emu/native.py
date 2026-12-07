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
EXIT_ERROR = 9
NONE = (1 << 64) - 1

KIND_DEVICE = 0
KIND_RAM = 1
KIND_ROM = 2
KIND_READ = 3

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
} k0n_map;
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
                      "calls": 0}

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
                reason = lib.k0n_run(st, cmap)
                stats["calls"] += 1
                if reason == EXIT_ERROR:
                    raise RuntimeError("native core failed (panic)")
                proc.pc = st.pc
                proc._inst_cycles = st.inst_cycles
                proc.run_state = st.run_state
                proc._interrupt_delayed = bool(st.interrupt_delayed)
                proc._halt_rewind_pending = bool(st.halt_rewind_pending)
                proc._total_cycles = st.total_cycles
                bus._owed = st.owed
                done += st.done
                stats["native"] += st.done
                if reason == EXIT_LIMIT:
                    break
                if reason == EXIT_PY:
                    stats["python"] += 1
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

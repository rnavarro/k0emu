"""Rust devices under k0emu's Python Bus (see docs/engine-api.md).

A device ported to Rust runs as a `RustDevice`: a `BaseDevice` whose read,
write, tick and next_due call into the Rust device through a cdylib built
with k0emu-engine's `export_device_api!`.  The Rust call never calls back
into Python.  Instead:

* what the device reads from the rest of the machine (the reads k0board's
  `due_contract.ALLOWED` permits: a clock ratio, whether an interrupt is
  dispatchable, ...) is passed in, computed by the subclass's `inputs()`
  just before the call;
* what it does to the rest of the machine (raise an interrupt, ...) comes
  back as an ordered list of effects, applied by `_apply()` after the call,
  in order.

`state_fields()` returns the device's state attributes, with the frozen
Python model's names and exact Python types (int vs Fraction, tuple vs
list), for k0board's machine_state.  `__deepcopy__` clones the native state
into a new handle and honours `memo`, so devices shared by reference stay
shared once in the copy.
"""

import json
from fractions import Fraction

from k0emu.devices import BaseDevice

_CDEF = """
typedef struct { int64_t kind, a, b; } k0e_effect;
typedef struct k0e_handle k0e_handle;
void k0e_dev_free(k0e_handle *h);
k0e_handle *k0e_dev_clone(k0e_handle *h);
int32_t k0e_dev_read(k0e_handle *h, uint32_t reg, const int64_t *inp, size_t ninp,
                     size_t *nfx, int64_t *out);
int32_t k0e_dev_write(k0e_handle *h, uint32_t reg, uint8_t value, const int64_t *inp,
                      size_t ninp, size_t *nfx);
int32_t k0e_dev_tick(k0e_handle *h, int64_t cycles, const int64_t *inp, size_t ninp,
                     size_t *nfx);
int32_t k0e_dev_next_due(k0e_handle *h, const int64_t *inp, size_t ninp);
int32_t k0e_dev_due(k0e_handle *h, const int64_t *inp, size_t ninp, int64_t *out);
int32_t k0e_dev_call(k0e_handle *h, const uint8_t *name, size_t nlen,
                     const int64_t *args, size_t nargs, const int64_t *inp, size_t ninp,
                     size_t *nfx);
const k0e_effect *k0e_dev_effects(k0e_handle *h, size_t *len);
int32_t k0e_dev_fields(k0e_handle *h);
int32_t k0e_dev_set(k0e_handle *h, const uint8_t *name, size_t nlen, int32_t kind,
                    int64_t value, int64_t den);
const uint8_t *k0e_dev_text(k0e_handle *h, int32_t error, size_t *len);
"""

OK, ERROR, PANIC = 0, 1, 2
EFFECT_INTERRUPT = 1
EFFECT_REPORT = 2

_LIBS = {}


def load(path, extra_cdef=""):
    """(ffi, lib) for a device library, cached per path."""
    entry = _LIBS.get(path)
    if entry is None:
        from cffi import FFI
        ffi = FFI()
        ffi.cdef(_CDEF + extra_cdef)
        entry = (ffi, ffi.dlopen(path))
        _LIBS[path] = entry
    return entry


def decode(value):
    """A typed-JSON value from the Rust side as the Python object."""
    kind = value[0]
    if kind == "int":
        return int(value[1])
    if kind == "frac":
        return Fraction(int(value[1]), int(value[2]))
    if kind == "none":
        return None
    if kind == "bool":
        return bool(value[1])
    if kind == "str":
        return value[1]
    if kind == "bytes":
        return bytes.fromhex(value[1])
    if kind == "tuple":
        return tuple(decode(v) for v in value[1:])
    if kind == "list":
        return [decode(v) for v in value[1:]]
    raise ValueError("unknown value kind %r" % (kind,))


class NativeError(RuntimeError):
    """A Rust device reported an error or a caught panic."""


class RustDevice(BaseDevice):
    """Base for a Python proxy of a Rust device.  A subclass sets
    `interrupts` (the names an EFFECT_INTERRUPT index refers to), creates the
    handle in __init__ (`self._attach(path, handle)`), and overrides
    `inputs()` / `due_inputs()` when the device reads other devices."""

    interrupts = ()

    def _attach(self, path, handle_factory):
        self._path = path
        self._ffi, self._lib = load(path, getattr(type(self), "CDEF", ""))
        handle = handle_factory(self._lib)
        if handle == self._ffi.NULL:
            raise NativeError("%s: native constructor failed" % self.name)
        self._handle = self._ffi.gc(handle, self._lib.k0e_dev_free)
        self._nfx = self._ffi.new("size_t *")
        self._out = self._ffi.new("int64_t *")

    # -- inputs and effects ---------------------------------------------------

    def inputs(self):
        """The cross-device reads a read/write/tick/call makes, as ints."""
        return ()

    def due_inputs(self):
        """The cross-device reads next_due makes, as ints."""
        return self.inputs()

    def _text(self, error=0):
        n = self._ffi.new("size_t *")
        p = self._lib.k0e_dev_text(self._handle, error, n)
        return bytes(self._ffi.buffer(p, n[0])).decode("utf-8")

    def _check(self, code):
        if code == OK:
            return
        raise NativeError("%s: %s" % (self.name, self._text(error=1)))

    def _apply(self):
        """Apply the call's effects, in emission order."""
        n = self._nfx[0]
        if not n:
            return
        fx = self._lib.k0e_dev_effects(self._handle, self._nfx)
        for i in range(n):
            effect = fx[i]
            if effect.kind == EFFECT_INTERRUPT:
                self.bus.interrupt(self, self.interrupts[effect.a])
            elif effect.kind == EFFECT_REPORT:
                self.report(effect.a, effect.b)
            else:
                raise NativeError("%s: unknown effect %d"
                                  % (self.name, effect.kind))

    # -- BaseDevice ------------------------------------------------------------

    def report(self, code, arg):
        """An EFFECT_REPORT from the Rust device (a violation, ...)."""
        raise NativeError("%s: unhandled report %d" % (self.name, code))

    def read(self, register):
        self._check_bounds(register)
        inp = self.inputs()
        self._check(self._lib.k0e_dev_read(self._handle, register, inp,
                                           len(inp), self._nfx, self._out))
        self._apply()
        return self._out[0]

    def write(self, register, value):
        self._check_bounds(register)
        inp = self.inputs()
        self._check(self._lib.k0e_dev_write(self._handle, register, value,
                                            inp, len(inp), self._nfx))
        self._apply()

    def tick(self, cycles):
        inp = self.inputs()
        self._check(self._lib.k0e_dev_tick(self._handle, cycles, inp,
                                           len(inp), self._nfx))
        self._apply()

    def next_due(self):
        inp = self.due_inputs()
        lib = self._lib
        due = getattr(lib, "k0e_dev_due", None)
        if due is not None:
            self._check(due(self._handle, inp, len(inp), self._out))
            value = self._out[0]
            if value < 0:
                return None
            if value < 0x7FFFFFFFFFFFFFFF:
                return value
        self._check(lib.k0e_dev_next_due(self._handle, inp, len(inp)))
        text = self._text()
        return int(text) if text else None

    def call(self, method, *args):
        """Any other method of the Rust device."""
        inp = self.inputs()
        name = method.encode("ascii")
        self._check(self._lib.k0e_dev_call(self._handle, name, len(name),
                                           list(args), len(args), inp,
                                           len(inp), self._nfx))
        self._apply()
        return decode(json.loads(self._text()))

    def native_fields(self):
        """The Rust device's state: [(name, value)] in canonical order."""
        self._check(self._lib.k0e_dev_fields(self._handle))
        data = json.loads(self._text())
        return [(name, decode(value)) for name, value in data["fields"]]

    def set_native(self, name, value):
        """Set one Rust state field (int, Fraction or None)."""
        raw = name.encode("ascii")
        if value is None:
            kind, num, den = 2, 0, 1
        elif isinstance(value, Fraction):
            kind, num, den = 1, value.numerator, value.denominator
        else:
            kind, num, den = 0, int(value), 1
        self._check(self._lib.k0e_dev_set(self._handle, raw, len(raw), kind,
                                          num, den))

    def state_fields(self):
        """machine_state's view: the Rust fields plus the subclass's
        Python-side ones (`python_fields()`)."""
        return self.native_fields() + list(self.python_fields())

    def python_fields(self):
        return ()

    # -- copying -----------------------------------------------------------------

    _NATIVE = ("_handle", "_nfx", "_out", "_ffi", "_lib")

    def __deepcopy__(self, memo):
        import copy
        cls = type(self)
        twin = cls.__new__(cls)
        memo[id(self)] = twin          # before anything it references
        for key, value in self.__dict__.items():
            if key in self._NATIVE:
                continue
            setattr(twin, key, copy.deepcopy(value, memo))
        twin._ffi, twin._lib = self._ffi, self._lib
        handle = self._lib.k0e_dev_clone(self._handle)
        if handle == self._ffi.NULL:
            raise NativeError("%s: native clone failed" % self.name)
        twin._handle = self._ffi.gc(handle, self._lib.k0e_dev_free)
        twin._nfx = self._ffi.new("size_t *")
        twin._out = self._ffi.new("int64_t *")
        return twin

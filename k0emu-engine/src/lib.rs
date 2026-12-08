//! k0emu-engine: the mechanism layer of the Rust engine (see
//! docs/engine-api.md).  Family crates (k0board's `kc2`) implement [`Device`]
//! for their peripherals; a cdylib crate exposes them to Python with
//! [`export_device_api!`] plus one constructor per device type.
//!
//! During the transition each Rust device runs under k0emu's Python `Bus`
//! as a `BaseDevice`-shaped proxy (`k0emu/rustdev.py`).  A call into a device
//! never calls back into Python: what a device would do to the rest of the
//! machine (raise an interrupt, ...) is returned as an ordered list of
//! [`Effect`]s that the proxy applies after the call, in order.  What a device
//! would read from the rest of the machine (the clock's ratio, whether an
//! interrupt is dispatchable -- the reads k0board's `due_contract.ALLOWED`
//! permits) is passed in as `inputs`.

pub mod converter;
pub mod rational;

pub use converter::CycleConverter;
pub use rational::{floor_div, Ratio, Remainder};

/// What a device asks of the rest of the machine, in emission order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Effect {
    pub kind: i64,
    pub a: i64,
    pub b: i64,
}

/// `bus.interrupt(device, interrupts[a])`.
pub const EFFECT_INTERRUPT: i64 = 1;
/// A device-specific report for Python (a violation, ...): `a` is the
/// device's report code, `b` its argument.  The proxy subclass formats it.
pub const EFFECT_REPORT: i64 = 2;

#[derive(Default)]
pub struct Effects {
    pub list: Vec<Effect>,
}

impl Effects {
    pub fn interrupt(&mut self, index: i64) {
        self.list.push(Effect { kind: EFFECT_INTERRUPT, a: index, b: 0 });
    }
    pub fn report(&mut self, code: i64, arg: i64) {
        self.list.push(Effect { kind: EFFECT_REPORT, a: code, b: arg });
    }
}

/// A field value with the Python type the frozen model holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    None,
    Bool(bool),
    Int(i128),
    Frac(Ratio),
    Str(String),
    Bytes(Vec<u8>),
    Tuple(Vec<Value>),
    List(Vec<Value>),
}

impl Value {
    pub fn from_remainder(r: &Remainder) -> Value {
        match r {
            Remainder::Int(v) => Value::Int(*v),
            Remainder::Frac(f) => Value::Frac(*f),
        }
    }

    /// Typed JSON: `["int","12"]`, `["frac","1","3"]`, `["none"]`, ... so the
    /// Python side rebuilds the exact type (integers as strings: i128).
    pub fn to_json(&self, out: &mut String) {
        match self {
            Value::None => out.push_str("[\"none\"]"),
            Value::Bool(b) => out.push_str(if *b { "[\"bool\",1]" } else { "[\"bool\",0]" }),
            Value::Int(v) => {
                out.push_str("[\"int\",\"");
                out.push_str(&v.to_string());
                out.push_str("\"]");
            }
            Value::Frac(r) => {
                out.push_str("[\"frac\",\"");
                out.push_str(&r.num.to_string());
                out.push_str("\",\"");
                out.push_str(&r.den.to_string());
                out.push_str("\"]");
            }
            Value::Str(s) => {
                out.push_str("[\"str\",\"");
                for c in s.chars() {
                    match c {
                        '"' => out.push_str("\\\""),
                        '\\' => out.push_str("\\\\"),
                        c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                        c => out.push(c),
                    }
                }
                out.push_str("\"]");
            }
            Value::Bytes(b) => {
                out.push_str("[\"bytes\",\"");
                for x in b {
                    out.push_str(&format!("{:02x}", x));
                }
                out.push_str("\"]");
            }
            Value::Tuple(items) | Value::List(items) => {
                out.push_str(if matches!(self, Value::Tuple(_)) { "[\"tuple\"" } else { "[\"list\"" });
                for item in items {
                    out.push(',');
                    item.to_json(out);
                }
                out.push(']');
            }
        }
    }
}

#[derive(Debug)]
pub struct Error(pub String);

pub type Result<T> = std::result::Result<T, Error>;

pub fn err<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error(msg.into()))
}

/// A peripheral.  Mirrors k0emu's `BaseDevice` and the k0board model it
/// ports, call for call; `inputs` carries the cross-device reads the model
/// makes (its proxy documents their order).
pub trait Device: Send {
    /// The model's read() result.  An i64, not a byte: a model can return
    /// more than 0xFF (the bus then fails as it does for the model).
    fn read(&mut self, register: u32, inputs: &[i64], fx: &mut Effects) -> Result<i64>;
    fn write(&mut self, register: u32, value: u8, inputs: &[i64], fx: &mut Effects) -> Result<()>;
    fn tick(&mut self, cycles: i64, inputs: &[i64], fx: &mut Effects) -> Result<()>;
    fn next_due(&self, inputs: &[i64]) -> Result<Option<i128>>;
    /// Any other method of the model (reset, clock_external, ...): returns
    /// its result, Value::None for none.
    fn call(&mut self, method: &str, args: &[i64], inputs: &[i64], fx: &mut Effects) -> Result<Value>;
    /// The model's state attributes, in canonical (schema) order, with the
    /// model's attribute names: what k0board's machine_state compares.
    fn fields(&self) -> Vec<(&'static str, Value)>;
    fn set_field(&mut self, name: &str, value: &Value) -> Result<()>;
    fn clone_box(&self) -> Box<dyn Device>;
}

/// Snapshot format version: the canonical field encoding of `fields()`.
pub const SNAPSHOT_VERSION: u32 = 1;

/// The device's state as canonical JSON (an object in schema order); the
/// snapshot encoding until the binary format is needed.
pub fn fields_json(device: &dyn Device) -> String {
    let mut out = String::from("{\"version\":");
    out.push_str(&SNAPSHOT_VERSION.to_string());
    out.push_str(",\"fields\":[");
    for (i, (name, value)) in device.fields().iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("[\"");
        out.push_str(name);
        out.push_str("\",");
        value.to_json(&mut out);
        out.push(']');
    }
    out.push_str("]}");
    out
}

/// One device instance as Python holds it.
pub struct Handle {
    pub device: Box<dyn Device>,
    pub buffer: String,
    pub error: String,
    /// The last call's effects, in emission order (read with k0e_dev_effects).
    pub effects: Vec<Effect>,
}

impl Handle {
    pub fn new(device: Box<dyn Device>) -> *mut Handle {
        Box::into_raw(Box::new(Handle {
            device, buffer: String::new(), error: String::new(), effects: Vec::new(),
        }))
    }
}

/// Return codes of the exported functions.
pub const OK: i32 = 0;
pub const ERROR: i32 = 1;
pub const PANIC: i32 = 2;
pub const EFFECTS_FULL: i32 = 3;

/// Exports the generic device-handle C API from the cdylib that invokes it.
/// Every function catches panics; none unwinds into Python.
#[macro_export]
macro_rules! export_device_api {
    () => {
        mod __k0e_device_api {
            use std::panic::{catch_unwind, AssertUnwindSafe};
            use std::slice;
            use $crate::{Effect, Effects, Handle, Value, ERROR, OK, PANIC};

            unsafe fn inputs<'a>(p: *const i64, n: usize) -> &'a [i64] {
                if p.is_null() || n == 0 { &[] } else { slice::from_raw_parts(p, n) }
            }

            /// Keep the call's effects on the handle (no capacity limit: the
            /// device has already changed, so none may be dropped) and report
            /// how many there are.
            unsafe fn emit(handle: &mut Handle, fx: Effects, n: *mut usize) -> i32 {
                if !n.is_null() { *n = fx.list.len(); }
                handle.effects = fx.list;
                OK
            }

            /// The last call's effects (valid until the next call on `h`).
            #[no_mangle]
            pub unsafe extern "C" fn k0e_dev_effects(h: *mut Handle, len: *mut usize) -> *const Effect {
                if h.is_null() { return std::ptr::null(); }
                *len = (*h).effects.len();
                (*h).effects.as_ptr()
            }

            fn guard<F: FnOnce() -> i32>(h: *mut Handle, f: F) -> i32 {
                match catch_unwind(AssertUnwindSafe(f)) {
                    Ok(code) => code,
                    Err(e) => {
                        if !h.is_null() {
                            let msg = e.downcast_ref::<&str>().map(|s| s.to_string())
                                .or_else(|| e.downcast_ref::<String>().cloned())
                                .unwrap_or_else(|| "panic".to_string());
                            unsafe { (*h).error = msg; }
                        }
                        PANIC
                    }
                }
            }

            #[no_mangle]
            pub unsafe extern "C" fn k0e_dev_free(h: *mut Handle) {
                if !h.is_null() { drop(Box::from_raw(h)); }
            }

            #[no_mangle]
            pub unsafe extern "C" fn k0e_dev_clone(h: *mut Handle) -> *mut Handle {
                if h.is_null() { return std::ptr::null_mut(); }
                match catch_unwind(AssertUnwindSafe(|| (*h).device.clone_box())) {
                    Ok(device) => Handle::new(device),
                    Err(_) => std::ptr::null_mut(),
                }
            }

            #[no_mangle]
            pub unsafe extern "C" fn k0e_dev_read(h: *mut Handle, reg: u32, inp: *const i64, ninp: usize,
                                                  nfx: *mut usize, out: *mut i64) -> i32 {
                guard(h, || {
                    let handle = &mut *h;
                    let mut effects = Effects::default();
                    match handle.device.read(reg, inputs(inp, ninp), &mut effects) {
                        Ok(v) => { *out = v; emit(handle, effects, nfx) }
                        Err(e) => { handle.error = e.0; ERROR }
                    }
                })
            }

            #[no_mangle]
            pub unsafe extern "C" fn k0e_dev_write(h: *mut Handle, reg: u32, value: u8, inp: *const i64, ninp: usize,
                                                   nfx: *mut usize) -> i32 {
                guard(h, || {
                    let handle = &mut *h;
                    let mut effects = Effects::default();
                    match handle.device.write(reg, value, inputs(inp, ninp), &mut effects) {
                        Ok(()) => emit(handle, effects, nfx),
                        Err(e) => { handle.error = e.0; ERROR }
                    }
                })
            }

            #[no_mangle]
            pub unsafe extern "C" fn k0e_dev_tick(h: *mut Handle, cycles: i64, inp: *const i64, ninp: usize,
                                                  nfx: *mut usize) -> i32 {
                guard(h, || {
                    let handle = &mut *h;
                    let mut effects = Effects::default();
                    match handle.device.tick(cycles, inputs(inp, ninp), &mut effects) {
                        Ok(()) => emit(handle, effects, nfx),
                        Err(e) => { handle.error = e.0; ERROR }
                    }
                })
            }

            /// next_due as a decimal string in the handle buffer ("" = None),
            /// since it may exceed i64.
            #[no_mangle]
            pub unsafe extern "C" fn k0e_dev_next_due(h: *mut Handle, inp: *const i64, ninp: usize) -> i32 {
                guard(h, || {
                    let handle = &mut *h;
                    match handle.device.next_due(inputs(inp, ninp)) {
                        Ok(v) => { handle.buffer = v.map(|x| x.to_string()).unwrap_or_default(); OK }
                        Err(e) => { handle.error = e.0; ERROR }
                    }
                })
            }

            /// next_due as an i64 in `out`: -1 for None, saturated at
            /// i64::MAX.  For a native caller (the CPU core's due pass).
            #[no_mangle]
            pub unsafe extern "C" fn k0e_dev_due(h: *mut Handle, inp: *const i64, ninp: usize,
                                                 out: *mut i64) -> i32 {
                guard(h, || {
                    let handle = &mut *h;
                    match handle.device.next_due(inputs(inp, ninp)) {
                        Ok(v) => {
                            *out = match v {
                                None => -1,
                                Some(x) if x > i64::MAX as i128 => i64::MAX,
                                Some(x) if x < 0 => 0,
                                Some(x) => x as i64,
                            };
                            OK
                        }
                        Err(e) => { handle.error = e.0; ERROR }
                    }
                })
            }

            /// Any other model method; its result as typed JSON in the buffer.
            #[no_mangle]
            pub unsafe extern "C" fn k0e_dev_call(h: *mut Handle, name: *const u8, nlen: usize,
                                                  args: *const i64, nargs: usize, inp: *const i64, ninp: usize,
                                                  nfx: *mut usize) -> i32 {
                guard(h, || {
                    let handle = &mut *h;
                    let method = match std::str::from_utf8(slice::from_raw_parts(name, nlen)) {
                        Ok(m) => m.to_string(),
                        Err(_) => { handle.error = "method name is not UTF-8".into(); return ERROR; }
                    };
                    let mut effects = Effects::default();
                    match handle.device.call(&method, inputs(args, nargs), inputs(inp, ninp), &mut effects) {
                        Ok(v) => {
                            let mut s = String::new();
                            v.to_json(&mut s);
                            handle.buffer = s;
                            emit(handle, effects, nfx)
                        }
                        Err(e) => { handle.error = e.0; ERROR }
                    }
                })
            }

            /// The device's fields (snapshot encoding) as JSON in the buffer.
            #[no_mangle]
            pub unsafe extern "C" fn k0e_dev_fields(h: *mut Handle) -> i32 {
                guard(h, || {
                    let handle = &mut *h;
                    handle.buffer = $crate::fields_json(handle.device.as_ref());
                    OK
                })
            }

            /// Set an integer field (`kind` 0), a Fraction (1: value/den) or None (2).
            #[no_mangle]
            pub unsafe extern "C" fn k0e_dev_set(h: *mut Handle, name: *const u8, nlen: usize,
                                                 kind: i32, value: i64, den: i64) -> i32 {
                guard(h, || {
                    let handle = &mut *h;
                    let field = match std::str::from_utf8(slice::from_raw_parts(name, nlen)) {
                        Ok(f) => f.to_string(),
                        Err(_) => { handle.error = "field name is not UTF-8".into(); return ERROR; }
                    };
                    let v = match kind {
                        0 => Value::Int(value as i128),
                        1 => Value::Frac($crate::Ratio::new(value as i128, den as i128)),
                        _ => Value::None,
                    };
                    match handle.device.set_field(&field, &v) {
                        Ok(()) => OK,
                        Err(e) => { handle.error = e.0; ERROR }
                    }
                })
            }

            /// The handle's text buffer (results, fields, next_due) or its last error.
            #[no_mangle]
            pub unsafe extern "C" fn k0e_dev_text(h: *mut Handle, error: i32, len: *mut usize) -> *const u8 {
                if h.is_null() { return std::ptr::null(); }
                let s = if error != 0 { &(*h).error } else { &(*h).buffer };
                *len = s.len();
                s.as_ptr()
            }
        }
    };
}

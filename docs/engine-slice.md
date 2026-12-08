# Due-path slice: first Rust devices under one native scheduler

Status: working spec, December 2026, revised after k0board-9c's review.  It is
step (a) of the operator's plan: the scheduler, the interrupt controller and
**TM51** move to Rust as one gated unit.  TM50 follows in v2: its misorder
state crosses the boundary in both directions (see "Later").  TMHn, TM00, the watchdog and the clock follow only if this slice
measures a gain.  Reviewed with k0board-9c.  The k0board reference is main
6a8b8d6: the frozen models plus the TM5n 8-bit fix and the CR5n-rewrite
violation.

## Why a slice, not per-device proxies

A Rust device ticked by the Python bus is slower than the Python model it
replaces.  TM51 measured -16% on MGH077: Python still orchestrates every call
(computing its inputs, the cffi call, reading the effects), and that costs
more than a tick PyPy has compiled.  The gain comes only when a due point is
handled without Python.

Measured on k0board 4568914 with due-only on, boot plus 20M cycles, per
million instructions (MGH077 / MWH089):

| Quantity | MGH077 | MWH089 |
|---|---|---|
| Due points | 8,193 | 6,424 |
| Due points with a Python device due | 54 | 102 |
| tm51 due | 1,775 | 746 |
| IF reads | 3,957 | 4,573 |
| IF writes | 2,321 | 1,587 |
| MK/PR writes | 0 | 0 |
| Python-device register accesses | 1,095 | 2,060 |
| An IF access's flush changed the IF registers | 0 times | 0 times |

Returns to Python per million instructions: about 12.6k / 9.5k today, and
about 1.2k / 2.3k expected with this slice.

## One scheduler of record

The native scheduler owns the lazy-ticking bookkeeping for every lazily ticked
device, Python devices included, with due-only semantics: `Bus.set_due_only`,
`notify` and `sync_device`, as k0board's due contract defines them at
4568914.

- **Entries** are in registration order.  Each has a synced point and an
  absolute due cycle.
  - A **Rust** entry is a device in the engine (`k0emu-engine`'s Device trait),
    mapped to bus addresses.
  - A **Python** entry is a device still in Python.  Its `next_due` and its
    interrupt horizon (`fastforward_horizon(counts=True)`) are handed over by
    Python whenever Python reschedules it.
- **Python's `Bus`**, with the slice on, delegates all lazy bookkeeping to the
  native scheduler: tick, sync, sync_device, notify, reschedule and owed counts.
  Python still ticks the Python devices: whenever the scheduler says one is due,
  or one is synced, Python calls its tick and then hands back its new next_due
  and horizon.

## The instruction loop

- **Fast path:** add the instruction's cycles to owed.  If nothing is due yet,
  continue.
- **Due point, every due entry a Rust device:**
  - the lazy-intc rule holds: an interrupt raised earlier in the same pass is
    posted in that instruction;
  - catch the due Rust devices up to the instruction start;
  - tick them in registration order with the instruction's cycles, together
    with the native intc, which is always in the pass;
  - re-read only their next_due.
  - Effects aimed at the intc are applied natively.  Effects aimed at Python
    (pin drives, violations, reset requests) end the run with `EXIT_EFFECTS`,
    *before* the instruction's halt rewind and interrupt check.  Python applies
    them in order, then finishes the instruction.  Each effect carries the step
    number of the instruction that produced it, so violation stamps
    (`total_steps`, `stamp_step` meaning) are exact.
- **Due point with a Python device due:** `EXIT_CROSS`.  Python performs the
  pass in registration order, ticking Python devices itself and Rust devices
  through the device API.

## CPU accesses to Rust-device registers

- These are handled natively.  A `sync_on_access` register brings the Rust
  devices current natively.
- The Python devices need flushing only when the access observes them:
  - **IF reads and writes:** flush, which means an exit, only if a lazily ticked
    Python device that has a horizon has owed cycles at least as large as that
    horizon.  Synchronous raises (UART0 TXS0 and inject, extint pin callbacks,
    host calls) reach the native intc at once through the effect path, so they
    need no flush.
  - **MK/PR writes:** these change `interrupt_dispatchable`, which Python
    devices' `next_due` reads, so they exit for Python to reschedule.
  - **TM51 registers:** no read observes Python devices, so there is no Python
    flush.  A **write** exits for Python to reschedule, because Python devices
    read TM5n: the MGH077 peer stub reads TM51's interval for its bit length,
    and TMH0 and MWH089's UART0 count from TM50's output.  TM5n register writes
    are under 1 per million instructions.
- Accesses to Python-device registers exit, as today.  Python's bus syncs the
  Rust devices through the native scheduler.

## The intc in Rust

The intc is k0emu's `InterruptControllerDevice` (scan, dirty flag, lazy tick)
plus k0board's `ConfiguredInterruptController`: sources, `dispatchable`,
`dispatch_log`, acknowledge and `has_request`.

- The CPU dispatches natively: acknowledge, push PSW and PC, read the vector.
- `dispatch_log` and the registers are exposed to Python, for `machine_state`
  and the tests.
- `bus.interrupt(device, name)` from a Python device goes into the native intc.
- **Other Python readers and writers of the intc must reach the native one.**
  - The hidden-ROM self-programming service reads the request flags IF0L/IF0H/
    IF1L/IF1H (`KC2_IF_REGISTERS`, FFE0H-FFE3H) when a call starts and while its
    time is charged, for the 1FH stop.  It reads the native IF bytes under the
    same flush rule as any IF access.  `advance(cycles, stop=)` must stop on a
    request flag that a device sets during the charged time.
  - `Machine._internal_reset`'s `intc.reset()`.
  - The fast-forward's `pending_interrupt` setter.

## TM51 in Rust

TM51 is k0board 6a8b8d6's `IntervalTimerDevice`: the port at feat/native-tm5n
e2a6c86, updated with the 8-bit mask and the CR5n-rewrite violation, which is
a Python-bound effect.

- **Clock ratio:** the clock stays Python, and its ratio is held natively.
  Python pushes a new ratio whenever `clock.generation` changes.  That happens
  at run entry, and also in the middle of an exit: the X1 switch happens inside
  the clock's tick (on `EXIT_CROSS`).  The clock first syncs every dependent,
  so a native `sync_device(tm51)` converts at the old ratio, and Python pushes
  the new ratio only after `_changed()`.
- **Attribute writes from Python** (tests assign `_cr`, for example) go through
  the view into the native state.  The interval cache lives on the Python side
  and is keyed on values, so it recomputes.

## Views for Python

Engine-owned devices keep a Python object:
- for `bus.device(name)` and `machine_state`, through `state_fields()`;
- for attribute reads;
- for attribute writes, which sync and reschedule through the scheduler.
Violation stamps use `total_steps`, which the native side reports.

## Copying

Suites boot once and deep-copy per test, and k0board's `test_deepcopy.py` walks
the object graph.

- The native scheduler, its entries, the native intc and native TM51 copy into
  new handles.
- Python entries point at the copied Python devices, through the memo.
- Owed counts and due points stay exact.

## Fallbacks: the slice is off, and the run is today's

- The idle fast-forward is enabled: the skipper swaps `proc.bus` for a
  recording proxy.
- A device has its read, write or tick replaced (hp wrappers, fi hooks).  That
  device drops back to Python, as with the CPU core.
- The `LinkPair` alternates machines about every 1.3 instructions, so it gains
  little.  It is timed separately and falls back if the slice is slower there.

## Gates

1. Per-device differentials against the frozen models: TM51, the intc, and the
   scheduler's event logs against Python due-only, including Python entries.
   k0board's due-contract checks (`k0board/tests/due_contract.py`,
   `tests/test_due_contract_boards.py`) run with the slice on, so a missing
   notify or sync fails there and not only as a hash miss.
2. Board identity: boot plus 20M cycles, with state, dispatch-log and violation
   hashes identical to the Python engine on both boards, plus the pair anchor
   21,985,660.
3. `test_deepcopy`, and a copied machine run against a fresh one.
4. Timing on k0work6: interleaved, at least 5 pairs, under the flock, against
   the shipped native CPU core.  The pair is timed separately.
5. With hvac's facade: the hp-suite gate.

## Later (v2)

TM50, through a spelled-out path for its misorder state.
`_Tm50OutputClock.peek` / `use_pending` and `Tm50Device.output_report_pending`
read the misorder flags from Python, and the first use writes them, because the
report is made once.  Through the view, a Python write must reach the native
state.  Gate: the TM50-misorder violation at step 5 in the identity check.
Then TMHn, TM00, the watchdog and the clock.

## Branches

- The slice is built on `perf/rust-core`.
- `perf/native-cpu` (the shipped CPU core) is not touched.
- The CPU core moves into `k0emu-engine` only on the slice branch, so one
  library can hold the CPU, scheduler and devices; it is built in k0board.

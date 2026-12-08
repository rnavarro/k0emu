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

## One scheduler of record: Python's, mirrored during a run

Python's `Bus`, in due-only mode, stays the scheduler of record.  Python never
runs while `k0n_run` runs, so during a run the native side is the only actor.
It mirrors what it needs at entry and writes it back at every exit (LIMIT, PY
including a rolled-back intc access, DUE, DISPATCH, and the error path) before
any Python runs.

- **At run entry, Python passes:**
  - `elapsed`, `owed`;
  - for each native entry (TM51): its synced point and absolute due, its order
    in the pass, the handle, and the function pointers of its library's device
    API;
  - `py_due`: the earliest absolute due of the Python entries;
  - `py_horizon`: the earliest absolute interrupt horizon of the lazily ticked
    Python devices (synced + `fastforward_horizon(counts=True)`).  A lazily
    ticked Python device with a real tick and no horizon makes it "now", so
    every IF access exits;
  - the intc mirror: the `_regs` buffer (re-taken every entry, because
    `reset()` rebinds it), `_dirty`, `_result`, `bus.pending_interrupt`;
  - the clock ratio, `prs_per_cpu()`.
- **Build order**, with exit counts checked against the prediction after each
  step: (1) the due pass, (2) IF access, (3) dispatch.
- **At exit, Python writes back:**
  - the native entries' synced and due;
  - `elapsed`, `owed`;
  - the intc mirror;
  - `_ticks` on the counting devices (by elapsed after minus before);
  - and then `_update_due()`.
- **Between runs everything is ordinary Python state.** So deepcopy is the
  existing handle clone, and the hidden-ROM IF reads, `_internal_reset` and the
  fast-forward's `pending_interrupt` setter need nothing new.
- **TM51 stays a k0board library.**  The CPU core calls it through C function
  pointers, so the CPU is not merged into `k0emu-engine`.  `k0n_version` is
  bumped, and `native.py` rejects a library with another version.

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
    them in order, then finishes the instruction.  (Not needed in v1: TM51's tick
    raises only interrupts, and its CR5n violation comes from a register write,
    which exits.  Any other effect kind from a native pass is an error.)  Each effect carries the step
    number of the instruction that produced it, so violation stamps
    (`total_steps`, `stamp_step` meaning) are exact.
- **Due point with a Python device due:** `EXIT_DUE`, as today.  Python performs the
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
- **Other Python readers and writers of the intc** need nothing new: between
  runs the intc is Python's.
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

- **Clock ratio:** the clock stays Python.  Its ratio is passed in at every run
  entry.  It changes only in Python (a clock-register write, which exits, or
  the clock's own due tick, which is a Python due point), and there the clock
  syncs TM51 through the Python proxy at the old ratio before `_changed()`.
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
the object graph.  Between runs the slice holds no state outside Python objects
and the TM51 handle, which `RustDevice.__deepcopy__` already clones.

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
   - A shadow-check mode: on every IF access the native side would take
     without flushing Python devices, it exits anyway, and Python asserts that
     the full flush plus reschedule changed neither the intc registers nor any
     due point.  This runs over boot plus 20M cycles on both boards.
   - The exit counts measured after each step match the prediction.
4. Timing on k0work6: interleaved, at least 5 pairs, under the flock, against
   the shipped native CPU core.  The pair is timed separately.  Timing waits
   until all three steps are native (due pass, IF access, dispatch).
5. A hook-forced fallback (coverage, fault injection), timed with the slice on
   and off.  The slice stays opt-in by environment variable until hp's hook use
   is known.
6. With hvac's facade: the hp-suite gate.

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
- The CPU core stays in `k0emu-native`.  Native devices stay in their board's
  library, reached through function pointers.

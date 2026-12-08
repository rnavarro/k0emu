# Engine API

Status: agreed design, December 2026.  Operator decision: the whole simulated
machine runs in one Rust engine, and Python is the test bench.  The Python
emulator (k0emu `Processor`/`Bus` and k0board's device models) is frozen as the
differential reference.

## Layers and crates

Dependencies point one way, from mechanism to family to board, as in k0board's
Python layers.  k0board's `test_layering.py` checks the Cargo manifests too.

| Crate | Repo | Holds |
|---|---|---|
| `k0emu-engine` | k0emu | CPU (78K/0 instruction set); scheduler (lazy, due-only, with the notify contract); interrupt controller; device trait and schema; memory map; snapshot format; the C ABI |
| `kc2` | k0board | KC2 family peripherals and clock decode, each citing the manual |
| `boards` | k0board | MGH077 and MWH089 wiring, RS-485 transceiver, pair link |

The library Python loads is built where all three meet (k0board).  k0emu also
builds an engine-only library for its own tests.

Devices are Rust trait objects inside the engine, so there is no C between crates.
The C ABI exists only at the Python boundary, called through cffi in ABI mode.
No panic crosses it: every export catches panics and returns an error code.

## The boundary rule

Every call returns to Python.  The engine never calls into Python while it runs.
Anything Python must see or do inside a run is an exit, a watch or an event.
Python handles it and resumes.

## Calls

- **Build.**
  - `Engine.build(spec, images)` builds a board from **data**: part, memory map,
    peripherals and their options, pin wiring, and peers with their parameters.
  - The data must express any memory map and any subset of peripherals, not
    only the two boards.  k0board's unit tests and conformance probes build
    bare KC2 specs with custom MemoryRegion lists and hand-assembled programs
    (test_watchdog, test_extint, families/kc2/probes.py).
  - Image preparation stays Python and runs on the bytes before build: block-0
    synthesis, image checks, fingerprints.
  - Today's spec builders become generators of the data.
- **Run.** `run(limit, until_cycle=, until_time=, stop=StopSet)` returns an `Exit`.
  - `limit` is a required instruction bound.  Every run is bounded, as with
    `Machine` today.
  - `Exit` carries `reason`, `pc`, `cycle`, `steps` and a payload.
  - Reasons:
    - `LIMIT`, `STOP_PC`;
    - `PREDICATE`: a boot condition, i.e. a stop pc plus a register predicate such
      as MWH089 checking IE at 1010H;
    - `WATCH`, `EVENT`, `RESET`;
    - `HIDDEN_ROM`: a flash self-programming call.  Python services it, with
      Table 25-13 timing and the watchdog running through it, until the library
      is ported.  To service it Python has:
      - `advance(cycles, stop=)`: adds CPU cycles and ticks devices without
        executing, which is today's `add_cycles` plus `bus.tick`.  It stops
        early when a stop condition fires: the request flag 1FH is evaluated
        while the time is charged.
      - `flash_write(addr, data)`: writes the flash array without the
        CPU-write violation;
    - `ERROR`, with a payload naming the device and register: a device
      bounds check, a budget overrun or an internal inconsistency.  Nothing is
      clamped silently.
  - `step()` runs one instruction.
- **State.**
  - `peek(addr, n)` / `poke(addr, data)`: raw, no side effects.
  - `bus_read(addr)` / `bus_write(addr, v)`: as the CPU would, with the device
    side effects.
  - Registers, PC, PSW and SP.
  - `device(name).get(field)` / `.set(field, v)`: over a schema each device
    publishes.  A Python proxy, generated from the schema, keeps attribute
    spelling (`dev._result`) working for existing tests.
  - The schema's field names and types map one-to-one onto the Python
    attributes that k0board's `tests/machine_state.py` compares, with the same
    exclusions (`_lazy`, scan caches, `on_change`, clock memos).  So the
    snapshot hash and `machine_state` can be checked against each other
    through the transition.
- **Inject** (now, or scheduled at a cycle):
  - `set_pin(port, bit, level)`;
  - `adc_input(channel, value)`;
  - `uart_rx(unit, bytes, pacing)`;
  - `raise_interrupt(source)`;
  - `link(a.pin, b.pin, delay)` for pairs.  The pair is stepped in Rust.
- **Observe.**  These are registered before a run, run in Rust, and are drained by
  Python.
  - `watch(range, rw, value_mask=, action=EXIT|LOG)` replaces every
    `ram.write`/`bus.write`/`device.write` wrapper in the test harnesses.
    A WATCH exit reports whether the access has already been applied, since
    the hp wrappers see writes after they land.
  - `trace_pc(bitmap)` writes coverage into a shared bitmap.
  - `events(kinds)`: typed, cycle-stamped logs.  Kinds: UART TX bytes, port
    edges, interrupt dispatches, ADC conversions, internal resets, and violations
    with today's exact step and cycle stamps.  Events of one cycle come in
    emission order within the instruction.
- **Snapshot.**
  - `snapshot()` / `restore()` / `clone()` replace `deepcopy`.  `clone()` is a
    memory copy and stays cheap: suites boot once and clone per test, about
    0.02 s today.
  - The format is versioned, with a canonical, documented field order.  Its hash
    is the machine-state identity used in every gate.
- **Time.** `seconds(cycle)` / `cycles(seconds)` under the current clock setup.

## Engine rules

- **The device trait:**
  - `read` / `write` (with side effects), `wait_cycles(reg, write)`,
    `high_speed`, `sync_on_access`;
  - `tick(cycles, ctx)` and `next_due()`;
  - `schema` / `get` / `set`, and `snapshot` / `restore`.
- **Context for a device** (`ctx`):
  - `raise_interrupt`, `notify(device)`, `sync_device(device)`, pins, and event
    emission;
  - a read of another device's state always syncs that device first.  The
    accessor does it, so a port cannot forget.
- **Determinism:**
  - no `HashMap` or `HashSet` iteration on any path that affects state or
    event order (use `BTreeMap` or `Vec`);
  - no host clock, no randomness and no threads inside a run.
- **Scheduler contract** (k0board's due-only contract work, `k0board/tests/due_contract.py`):
  - only the due devices are ticked at a due point;
  - `notify(device)` after a change to another device's `next_due`;
  - per-device `sync_device` before any direct read or change of another device's
    state.  A whole-bus sync inside a tick double-ticks, so the device context
    offers only the per-device form;
  - the X1 clock switch syncs every lazy device before the ratio change, then
    reschedules;
  - `next_due` is pure: it uses peeks, with no reporting side effects;
  - the permitted cross-device reads are the `ALLOWED` list there, with
    reasons;
  - UART0 to RS-485 goes through tx listeners (sync before, notify after).
  - In Python this mode costs more than it saves (k0board measured 0.86-0.92x),
    so it lives in Rust; k0emu's Python bus keeps it as the executable
    definition (`Bus.set_due_only`).
- **Pair stepping:** it reproduces `LinkPair.run_for` exactly.  The machine that
  is behind on emulated time steps, with the same tie rule, and segments change
  on fCPU writes.  The gate is the 21,985,660 pair anchor.
- **Build pinning:** the `kc2` and `boards` crates depend on `k0emu-engine` by an
  exact git rev, matching the Python pin.  While k0emu's branches are local
  only, the dependency is a local path, with the same caveat as the Python pin:
  push before anyone else builds.

## What the engine models

- **Pins:** driven masks, pull-ups, floating values and `floating_reads`
  counters, and INTP edge detection, exactly as k0board's pin model.
- **Resets:** `request_reset` and internal resets (RAM kept, driven pins kept)
  are `RESET` exits or events.
- **Idle fast-forward:** re-specified as an engine feature, not ported as is.
  - k0board's IdleSkipper (#35) now runs per test in six hp families:
    guard_watchdog, alarm_latch, fault_ntc, sensor_fault_matrix, defrost and
    derate.  It gives them 2-2.5x with outcomes proven identical (hvac L6).
  - The native CPU alone gives about 1.4-1.8x in instr/s, so dropping skipping
    would lose on those files.
  - The engine gets idle-loop skipping in Rust.  The skipper's per-loop probe
    and state compare, too costly in Python (k0emu perf/loop-skip measured
    -7% to -22%), are cheap in Rust.
  - It keeps the IdleSkipper's observable rules: what the firmware sees and
    every cycle count are unchanged.  It counts skipped instructions in
    `steps`, so step counts stay exact as well.
  - **Gate:** outcomes identical on those six families.  Their wall time on the
    engine must beat the Python reference with IdleSkipper, measured on k0work6.
  - **Until then:** those six families stay on the Python reference engine with
    IdleSkipper.

## Peers

| Where | Peers |
|---|---|
| Rust | RS-485 transceiver and pair link: tight per-byte and per-edge couplings |
| Python first, ported only if a profile says so | MWH089 water stand-in, inverter stand-in, MGH077's mwh089 peer stub: rare events (100 bps bits, UART frames), handled by scheduled injection plus EXIT watches |

Their ASSUMPTIONS lists stay Python data.

## The reference and the gates

- **Freeze point:** k0board main 4568914 (k0emu pin 622093f, due-only off),
  the commit that carries the due-only contract work.  The reference for the
  scheduler contract is `k0board/tests/due_contract.py` at 4568914.  In-flight model changes land before the freeze, or
  go straight into Rust afterwards.
- **Port gate.** Every Rust device needs:
  - a differential test against its frozen Python model: random register writes,
    ticks across due points, and state plus `next_due` compared after every step;
  - board-level snapshot-hash identity on both boards (boot plus 20M cycles) and
    the pair anchor.
- **After the freeze:** a model fix goes into Rust, with its manual citation and a
  conformance test in the engine suite.  The affected differential test is
  re-baselined or retired in the same change, with the reason given.
- **The reference engine:** today's Python `Machine` behind the same API.  It
  stays runnable for bisecting a disputed behaviour, but not in daily runs.

## Test-bench contract

From hvac-control-0b's review of every hp reach-in: 15 families, with file:line
census counts.  These pin the semantics the bench depends on.

- **Watch payload:**
  - `insn_pc` (the instruction-start pc) and `pc_at_access` (mid-instruction, as
    `proc.pc` reads inside today's hooks);
  - `cycle` is the instruction-start CPU count;
  - optional SP and PSW capture;
  - optional "capture N bytes at address" (the pair's PC probes).
- **What a watch sees:** CPU data accesses and interrupt-dispatch pushes by
  default.  Per-watch flags add instruction fetches (`fetch=`) and host
  `bus_read` / `bus_write` / `poke` (`host=`).  Register-file, SP and PSW
  accesses by instructions are included, since today's wrapped runs see them.
- **Exec watch:** a PC set with LOG or EXIT, hit counts and register capture.
  This replaces the step wrappers that count or capture at PCs.
- **Sync granularity:** a CPU access to a synced register sees devices current to
  the start of the current instruction; that instruction's cycles reach devices
  at its end, as today.  `device.get` and every Exit present synced state.
- **In-instruction reactions** become named Rust components.  EXIT-and-resume
  would move each of them by one instruction.
  - a per-read input sequence on a pin or port: read-value substitution;
  - an intra-engine wire, with `invert` and release on input mode: the port
    loopback;
  - a UART RX queue with back-pressure: the next byte when RXB0 is read, or when
    the receiver is neither full nor busy;
  - frame templates taking bytes from RAM cells, or an EXIT at the frame
    boundary only.
- **Scheduled injection:**
  - `uart_rx`, `set_pin` and `adc_input` with `at=` apply at the first
    instruction boundary where the CPU cycle count is at or past `at`.  Several
    items due at one boundary all apply, in order.  That equals today's in-tick
    peers.
  - Without `at=`, the request lands between instructions.
  - A Rust pacer keeps the peers' anchoring: the nominal due cycle within a
    frame, the actual cycle after a frame.
  - `uart_rx` returns accepted, overrun or dropped synchronously, and takes
    parity and framing error flags.
  - `set_pin` has a release (tri-state).
- **Counters:**
  - `until_cycle` and `Exit.cycle` use the CPU cycle count, which restarts at every
    internal or watchdog reset, as today.
  - `until_time` uses monotonic emulated time, as an exact rational, segmented
    on fCPU changes.
  - `steps` counts executed instructions (today's `total_steps`, with the
    `stamp_step` meaning).  Events carry the same step stamp.
  - The bench gets `set_cycle` (tests that zero the counter) and a settable
    budget (`_top_up_budget`).
- **Missing calls, now in the API:**
  - `reset()`, with `Machine.reset` semantics;
  - `memory_map()`;
  - fast-forward control: enable or disable per engine or per run (the bench
    enables it per test or file fixture, never in shared constructors).  An
    external peer can declare its horizon, as `fastforward_horizon` and
    `next_due` do today.  Guarantee: identical full state at the same cycle,
    skipped or not, as the derate check proves today.
- **State identity:** `state_hash()` (and a canonical `state_dump()`) covering
  RAM, flash, SFRs, device fields, the CPU, and pending events and injections.
  It has a documented exclusion list (bookkeeping such as `total_steps`, the
  interrupt controller's scan cache and `_lazy`), so byte-identity stays
  checkable between the Python and Rust engines.  The emulator-change gates
  compare it and the dispatch log at checkpoints.
- **Device fields:** besides scalars, arrays (`eeprom.mem`), append-only logs
  (`tx_bytes`, `rs485.bus_bytes`, peer request/reply logs, with clear()), test
  knobs (`wdte.counting`, `tm00._tm`, `_latch`, `_mode`), and peer commands
  (`send`, `send_raw`, `send_periodic`, `script`, `stop`).
- **Pair:** `Pair.run(until_time=, max_steps=)` returns an Exit naming the
  engine.  Contract: the board that is behind in emulated time steps, one
  instruction at a time, with ties going to MWH089, and the scale is recomputed
  when either clock's generation changes.  `link()` has `invert=`, release on
  input mode and an edge log.  `delay=0` is exactly today's `LinkPair`.
- **Traces:**
  - caller-owned shared buffers, shareable across engines (one bitmap per image
    kind, as the coverage tools use today);
  - at least two per engine (a global trace and a scoped one);
  - excluded from `snapshot()` and kept by reference on `clone()`.
- **Snapshots** include pending scheduled injections and the watch and trace
  registrations.  Python peers that stay Python are deep-copied beside the
  engine bytes.
- **Class-level patches** (coverage tools patching `Processor`, `Machine`,
  `Bus`) move into the bench facade: one engine factory with a creation-hook
  list.
- **Build identity (blocking):**
  - The engine exposes `build_digest()`: the content hash of the loaded native
    library plus the reference engine's source tree hash.  Today this is
    `k0emu.identity.build_digest(native_library=None)`, in the k0board pin.
  - Every bench cache key includes it: pccov_filecache, the OEM cache, the
    harness cache, the mutant cache and affected-tests.  Then a Rust change can
    never replay a stale verdict.

## Order

1. This document; frozen once the test-bench contract above is agreed.
2. `build_digest()`, and its use in every bench cache key (blocking).
3. A bench-side `Machine` facade (hp repo; hvac-control-0b's lanes own it, with
   k0emu reviewing against this contract) over **today's Python engine**, implementing
   this API: watches, exec watch, the in-instruction components, injection,
   events, reset and snapshot.  The hp tests move onto it with outcomes
   identical, while the engine underneath is unchanged.  Swapping the Rust
   engine in later is then one switch, provable test by test.
4. Engine skeleton and snapshot format in Rust, behind the same facade.
5. Scheduler (due-only plus the notify contract) and interrupt controller in Rust.
6. The always-mounted peers in Rust early: MWH089Peer, RS-485 and EEPROM.  That
   makes the post-boot point cloneable, so the ~1,000 water tests stop paying
   the 649,547-step boot each.
7. Peripherals into `kc2`, ranked by measured Python time: timers, clock and
   converters, watchdog, ADC, then UART, flash and hidden ROM.  The last three
   come last because their models are still moving.  Engine idle skipping
   comes with the families that use IdleSkipper today.
8. Rust becomes the default.  The Python engine is reference-only.

## Today's native core

`k0emu-native/` is the first piece: the CPU, plus a Python-side bus and devices.
It shows the boundary works: cffi calls cost about 15 ns, the engine is
byte-identical to the Python core, and it runs +83% (MGH077) and +38% (MWH089)
in instr/s.  It becomes `k0emu-engine` as steps 2 and 3 move the scheduler and
devices across.

## Facade phase 1 deltas (hp 099efd5, reviewed 2026-12-07)

hp's bench facade (`tools/engine/`, docs/engine-facade.md) implements this
API over the Python engine.  These differences are accepted into the contract:

- **Boundary order:** at the boundary a run stops at, due injections and pacers
  act first, then the stop reasons are checked, and the host's code runs after
  the run returns.  This is the in-tick peer order.
- **State hash:** observers (watch hooks, component hooks, instance attributes
  shadowing callable class attributes) and trace slots are not hashed, and an
  idle injection queue is omitted.  Clone and snapshot carry the observers,
  and keep trace buffers by reference.
- **Comparison profiles:** `CROSS_ARM` is a named comparison profile whose
  name is part of the dump.  The identity profile stays the default.
- **Exit:** `Exit.ran` is the number of instructions the call ran.  For a pair,
  `Exit.steps` is the stopping engine's, and a pair can stop with `WATCH`.
- **Watches:** a `service` watch kind covers accesses made between
  instructions.  A foreign hook on an unwatched device counts as data.
- **Pair and state:** `link(delay>0)` is refused.  `restore` returns a new
  machine that the engine adopts, and `clone` refuses closure hooks.
- **Deferred to a later phase:** `events(kinds)`, the `HIDDEN_ROM` exit,
  `advance` and `flash_write`, and data (non-callable) predicates.
  `PREDICATE` steps one instruction per batch, so the native core gains
  nothing there.
- **Fast-forward:** `steps` leaves out instructions the fast-forward skipped.
  Compare with `steps=False` across a skipped run and a stepped one.
- **Emulated time:** it comes from an eagerly ticked device, which turns the
  native core off for any run with it mounted (`track_time`, Pair,
  LinkPair).  The restructure's scheduler is to derive time from cycle
  segments without an eager device.

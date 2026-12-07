from k0emu.devices import BaseDevice, InterruptControllerDevice

# Owed-cycle count at which no lazily ticked device is due.
_NEVER = 1 << 62


class Bus:
    ADDRESS_SPACE_SIZE = 2**16  # 64K address space

    def __init__(self, processor):
        self.processor = processor
        self._unmapped = BaseDevice("unmapped")
        self._devices_by_address = [self._unmapped] * self.ADDRESS_SPACE_SIZE
        self._device_registers_by_address = [0] * self.ADDRESS_SPACE_SIZE
        self._all_devices = []
        self._intc = None
        self.pending_interrupt = None

        # Lazy ticking: see tick().
        self._lazy_ticks = True
        self._sync_at = [False] * self.ADDRESS_SPACE_SIZE
        self._eager = []     # devices ticked on every call to tick()
        self._lazy = []      # devices whose cycles are held back, of which
        self._called = []    #   those whose own tick() is called, and
        self._counted = []   #   those that keep BaseDevice.tick (only count)
        self._timed = []     # lazy devices that define next_due()
        self._owed = 0       # cycles the lazy devices have not seen yet
        self._due = _NEVER   # owed count at which something is due
        self._due_devices = _NEVER  # the same, for the lazy devices only

        # Bumped whenever the mapping or the synced addresses change, for
        # anything that caches per-address facts (Processor.run's operand
        # table).
        self._map_version = 0

        # Lazy interrupt controller: see set_lazy_interrupts().
        self._lazy_interrupts = False  # asked for
        self._lazy_intc = None         # the controller, while it is lazy
        self._boundary = []  # eager devices and the lazy controller, in order

    def __getitem__(self, address):
        return self.read(address)

    def __setitem__(self, address, value):
        self.write(address, value)

    # device registration

    def add_device(self, device, *address_ranges):
        """Register a device for one or more address ranges.

        address_ranges: (start, end) tuples of bus addresses, inclusive.
                The device's registers are mapped sequentially across
                the given ranges, allowing a single device model to
                be mapped to non-contigous addresses in the memory map.
        """
        register = 0
        for start, end in address_ranges:
            if (start < 0) or (end >= self.ADDRESS_SPACE_SIZE) or (start > end):
                raise ValueError("address range 0x%04X-0x%04X out of bounds" %
                                 (start, end))

            for address in range(start, end + 1):
                existing_device = self._devices_by_address[address]
                if existing_device is not self._unmapped:
                    raise ValueError("address 0x%04X already mapped to %s" %
                                     (address, existing_device.name))

                self._devices_by_address[address] = device
                self._device_registers_by_address[address] = register
                register += 1

        if register != device.size:
            raise ValueError("%s: ranges cover %d bytes but device size is %d" %
                             (device.name, register, device.size))

        self._map_version += 1
        if self._syncs_on_access(device):
            for start, end in address_ranges:
                for address in range(start, end + 1):
                    self._sync_at[address] = True

        self.sync()
        device.bus = self
        self._all_devices.append(device)
        self._build_schedule()

    def device(self, name):
        """Get a device by name."""
        for dev in self._all_devices:
            if dev.name == name:
                return dev
        raise KeyError("No device named %r" % name)

    def memory_map(self):
        """Return a list of (start, end, device) tuples describing the
        memory map.  Contiguous addresses mapped to the same device
        are collapsed into a single entry."""
        entries = []
        start = 0
        current = self._devices_by_address[0]
        for address in range(self.ADDRESS_SPACE_SIZE):
            device = self._devices_by_address[address]
            if device is not current:
                entries.append((start, address - 1, current))
                start = address
                current = device
        entries.append((start, self.ADDRESS_SPACE_SIZE - 1, current))
        return entries

    def reset(self):
        self.sync()
        self.pending_interrupt = None
        for device in self._all_devices:
            device.reset()
        self.processor.reset()
        self.reschedule()

    def tick(self, cycles):
        """Inform all devices that cycles have elapsed.

        Devices that tick on every instruction are ticked now.  The others
        (see BaseDevice.next_due) are owed the cycles until the first of
        them is due.  On that instruction the owed devices are first ticked
        with the cycles of the earlier instructions, and then every device
        is ticked with this instruction's cycles in registration order, so
        every device sees the same state at each tick as if all of them had
        been ticked every time."""
        owed = self._owed + cycles
        if owed < self._due:
            self._owed = owed
            for device in self._eager:
                device.tick(cycles)
            return

        if owed < self._due_devices:
            # Only the lazy interrupt controller is due.  Every lazy device
            # is still short of its due point, so ticking the eager devices
            # and the controller, in order, is the whole instruction.
            self._owed = owed
            for device in self._boundary:
                device.tick(cycles)
            due = self._due_devices
            intc_due = self._lazy_intc.lazy_next_due()
            if intc_due is not None and owed + intc_due < due:
                due = owed + intc_due
            self._due = due
            return

        prior = self._owed
        if prior:
            self._flush(prior)
        for device in self._all_devices:
            device.tick(cycles)
        self.reschedule()

    def sync(self):
        """Tick the lazily ticked devices with the cycles they are owed, so
        that their state is current.

        The bus does this itself around CPU accesses to sync_on_access
        registers and in reset().  Anything else that reads or changes a
        device's state without going through the bus must call sync() first
        and reschedule() after a change: host-side pin and input callbacks,
        direct calls to a device's reset(), code or tests that read device
        attributes directly, and devices that call each other."""
        owed = self._owed
        if owed:
            self._flush(owed)
            self.reschedule()

    def _flush(self, owed):
        """Tick the lazily ticked devices with `owed` cycles.  A device that
        keeps BaseDevice.tick only counts, so its count is added directly."""
        self._owed = 0
        for device in self._called:
            device.tick(owed)
        for device in self._counted:
            device._ticks += owed

    def _sync_for_access(self):
        """sync() before a CPU access, which reschedules after it: flush the
        owed cycles without re-reading next_due() twice.  The due point is
        left at 0 so that the next tick() re-reads it if nothing else
        does."""
        owed = self._owed
        if owed:
            self._flush(owed)
            self._due = 0
            self._due_devices = 0

    def reschedule(self):
        """Re-read every lazily ticked device's next_due()."""
        due = _NEVER
        for device in self._timed:
            device_due = device.next_due()
            if device_due is not None and device_due < due:
                due = device_due
        self._due_devices = due
        intc = self._lazy_intc
        if intc is not None:
            intc_due = intc.lazy_next_due()
            if intc_due is not None and self._owed + intc_due < due:
                due = self._owed + intc_due
        self._due = due

    def _intc_changed(self):
        # The lazy controller's registers changed: tick it at the end of
        # this instruction (or the next, between instructions).
        self._due = 0

    @property
    def owed_cycles(self):
        """Cycles that have elapsed but that the lazily ticked devices have
        not been ticked with yet.  A device that only counts time can keep
        its own count lazily by adding this when it is read.  0 while no
        device is ticked lazily."""
        if self._lazy:
            return self._owed
        return 0

    def set_sync_on_access(self, device, enabled):
        """Set a mounted device's sync_on_access (see BaseDevice) after
        add_device(), for a device that later parts come to depend on."""
        self.sync()
        device.sync_on_access = enabled
        sync = self._syncs_on_access(device)
        for address in range(self.ADDRESS_SPACE_SIZE):
            if self._devices_by_address[address] is device:
                self._sync_at[address] = sync
        self._map_version += 1
        self.reschedule()

    def set_lazy_interrupts(self, enabled):
        """Tick the interrupt controller lazily (off by default).  Returns
        whether it is now lazy (see lazy_interrupts).

        The controller is then ticked only on instructions that changed its
        registers, or after which a tick would post an interrupt: in the
        due instruction's pass, in registration order, and never by sync()
        in the middle of an instruction.  That gives the same interrupts on
        the same instructions as ticking it every time, provided that:

        - the controller is k0emu's InterruptControllerDevice or a subclass
          that keeps its tick() (otherwise it stays eager);
        - no device ticked on every instruction that is connected to one of
          its sources is registered before it (otherwise it stays eager);
        - anything that changes the controller's registers other than
          through its methods (_regs), or assigns bus.pending_interrupt,
          calls reschedule() after.

        Whether it can be lazy is decided here and whenever a device is
        added; after connecting a source to it, call this again."""
        self.sync()
        self._lazy_interrupts = bool(enabled)
        self._build_schedule()
        return self.lazy_interrupts

    @property
    def lazy_interrupts(self):
        """True while the interrupt controller is ticked lazily."""
        return self._lazy_intc is not None

    def set_interrupt_controller(self, intc_device):
        self.sync()
        self._intc = intc_device
        self._build_schedule()

    def set_lazy_ticks(self, enabled):
        """Turn lazy ticking on (the default) or off.  With it off, every
        device is ticked on every instruction."""
        self.sync()
        self._lazy_ticks = enabled
        self._build_schedule()

    @staticmethod
    def _syncs_on_access(device):
        # Devices need not derive from BaseDevice; one without these
        # attributes is ticked on every instruction, as before.
        sync = getattr(device, "sync_on_access", None)
        if sync is None:
            sync = getattr(device, "next_due", None) is not None
        return bool(sync)

    def _is_eager(self, device):
        timed = getattr(device, "next_due", None) is not None
        return not self._lazy_ticks or (
            not timed and type(device).tick is not BaseDevice.tick)

    def _lazy_intc_allowed(self):
        intc = self._intc
        if not (self._lazy_interrupts and self._lazy_ticks
                and intc is not None and intc in self._all_devices
                and isinstance(intc, InterruptControllerDevice)
                and type(intc).tick is InterruptControllerDevice.tick
                and getattr(intc, "lazy_next_due", None) is not None
                and getattr(intc, "next_due", None) is None):
            return False
        for device in self._all_devices:
            if device is intc:
                return True
            if self._is_eager(device) and intc.is_source(device):
                return False
        return False

    def _build_schedule(self):
        old = self._lazy_intc
        intc = self._intc if self._lazy_intc_allowed() else None
        if old is not None and old is not intc:
            old.on_change = None
        self._lazy_intc = intc
        if intc is not None:
            intc.on_change = self._intc_changed

        schedule = []  # (device, eager) for every lazy or eager device
        boundary = []
        for device in self._all_devices:
            if device is intc:
                boundary.append(device)
                continue
            eager = self._is_eager(device)
            if isinstance(device, BaseDevice):
                device._lazy = not eager
            schedule.append((device, eager))
            if eager:
                boundary.append(device)
        self._boundary = boundary
        self._eager = [d for d, eager in schedule if eager]
        self._lazy = [d for d, eager in schedule if not eager]
        self._counted = [d for d in self._lazy
                         if getattr(d, "next_due", None) is None
                         and type(d).tick is BaseDevice.tick
                         and "tick" not in vars(d)]
        self._called = [d for d in self._lazy if d not in self._counted]
        self._timed = [d for d in self._lazy
                       if getattr(d, "next_due", None) is not None]
        self.reschedule()

    # data operations

    def is_high_speed(self, address):
        return self._devices_by_address[address].high_speed

    def wait_cycles(self, address, write):
        """Return the extra clocks the device at the address inserts
        when it is read (write=False) or written (write=True)."""
        device = self._devices_by_address[address]
        register = self._device_registers_by_address[address]
        if self._sync_at[address]:
            self._sync_for_access()
        return device.wait_cycles(register, write)

    def read(self, address):
        device = self._devices_by_address[address]
        register = self._device_registers_by_address[address]
        if self._sync_at[address]:
            self._sync_for_access()
            value = device.read(register)
            self.reschedule()
            return value
        return device.read(register)

    def write(self, address, value):
        device = self._devices_by_address[address]
        register = self._device_registers_by_address[address]
        if self._sync_at[address]:
            self._sync_for_access()
            device.write(register, value)
            self.reschedule()
            return
        device.write(register, value)

    # interrupts

    def interrupt(self, device, device_int):
        """Request an interrupt.  Called by peripheral devices."""
        self._intc.interrupt(device, device_int)

    def acknowledge_interrupt(self, pending):
        """Clear the IF flag for the given pending interrupt."""
        self._intc.acknowledge_interrupt(pending.source_index)
        self.pending_interrupt = None


class PendingInterrupt:
    """Interrupt waiting to be serviced.

    Created by the interrupt controller during tick() and placed
    on the bus for the processor to consume.
    """
    def __init__(self, source_index, high_priority, vector_address):
        self.source_index = source_index
        self.high_priority = high_priority
        self.vector_address = vector_address

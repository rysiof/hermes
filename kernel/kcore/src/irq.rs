//! Which handlers are connected to which interrupt lines.
//!
//! A line is either exclusive, with one handler, or shared, where one pin serves several
//! sources. All clients of a shared line run on each interrupt, since several sources may
//! have asserted the pin at once, and each reports whether the interrupt was its own.
//!
//! Handlers live in slots, and a dispatch asks for the next slot after the last one it
//! ran. So a handler that's disconnected mid-dispatch, even from a nested interrupt, is
//! simply never returned again, which matters when its code is about to be unloaded.

/// What a shared handler found when it looked at its device.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IrqClaim {
    /// The device was asserting the line, and has been serviced.
    Handled,
    /// The device wasn't asserting the line.
    NotMine,
}

/// Why a line couldn't be connected.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConnectError {
    OutOfRange,
    /// The line is exclusive, or an exclusive connection found it in use.
    AlreadyConnected,
    /// All clients of a shared line must use one priority, as the pin has only one.
    PriorityMismatch,
    /// No free handler slots: see `CONFIG_IRQ_MAX_HANDLERS`.
    NoSlots,
}

/// Names one connection, for disconnecting it again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct IrqHandle {
    pub line: u32,
    slot: u16,
}

impl IrqHandle {
    /// A handle as one number, for passing to loaded code.
    pub const fn to_raw(self) -> u64 {
        (self.line as u64) << 16 | self.slot as u64
    }

    pub const fn from_raw(raw: u64) -> Self {
        Self {
            line: (raw >> 16) as u32,
            slot: raw as u16,
        }
    }
}

/// What the caller must do to the controller after a table change.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LineChange {
    /// Program and unmask the line: this was its first client.
    Enable,
    /// Mask the line: that was its last client.
    Disable,
    Unchanged,
}

/// What the caller must do after reporting a dispatch's outcome.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DispatchVerdict {
    Ok,
    /// Nobody has claimed this line for too long, so it's stuck asserted, or its device
    /// has no driver. It would otherwise take the CPU forever, so the caller masks it.
    Storm,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Free,
    Exclusive,
    Shared,
}

#[derive(Clone, Copy)]
struct Line {
    mode: Mode,
    priority: u8,
    clients: u16,
    first_slot: u16,
    unclaimed: u32,
    total_unclaimed: u32,
}

impl Line {
    const fn new() -> Self {
        Self {
            mode: Mode::Free,
            priority: 0,
            clients: 0,
            first_slot: 0,
            unclaimed: 0,
            total_unclaimed: 0,
        }
    }
}

#[derive(Clone, Copy)]
struct Slot<H> {
    line: u32,
    handler: H,
}

/// The connection table for `LINES` lines and at most `SLOTS` handlers overall.
pub struct IrqTable<H: Copy, const LINES: usize, const SLOTS: usize> {
    lines: [Line; LINES],
    slots: [Option<Slot<H>>; SLOTS],
    storm_limit: u32,
}

impl<H: Copy, const LINES: usize, const SLOTS: usize> IrqTable<H, LINES, SLOTS> {
    /// `storm_limit` is how many interrupts in a row may go unclaimed; 0 means any number.
    pub const fn new(storm_limit: u32) -> Self {
        Self {
            lines: [Line::new(); LINES],
            slots: [None; SLOTS],
            storm_limit,
        }
    }

    fn occupy(&mut self, line: u32, handler: H) -> Result<IrqHandle, ConnectError> {
        let slot = self
            .slots
            .iter()
            .position(Option::is_none)
            .ok_or(ConnectError::NoSlots)?;
        self.slots[slot] = Some(Slot { line, handler });
        let entry = &mut self.lines[line as usize];
        entry.first_slot = if entry.clients == 0 {
            slot as u16
        } else {
            entry.first_slot.min(slot as u16)
        };
        entry.clients += 1;
        Ok(IrqHandle {
            line,
            slot: slot as u16,
        })
    }

    /// Connects the only handler a line will have.
    pub fn connect_exclusive(
        &mut self,
        line: u32,
        priority: u8,
        handler: H,
    ) -> Result<(IrqHandle, LineChange), ConnectError> {
        let entry = self.lines.get(line as usize).ok_or(ConnectError::OutOfRange)?;
        if entry.mode != Mode::Free {
            return Err(ConnectError::AlreadyConnected);
        }
        let handle = self.occupy(line, handler)?;
        let entry = &mut self.lines[line as usize];
        entry.mode = Mode::Exclusive;
        entry.priority = priority;
        Ok((handle, LineChange::Enable))
    }

    /// Adds a client to a shared line. Clients run in slot order.
    pub fn connect_shared(
        &mut self,
        line: u32,
        priority: u8,
        handler: H,
    ) -> Result<(IrqHandle, LineChange), ConnectError> {
        let entry = self.lines.get(line as usize).ok_or(ConnectError::OutOfRange)?;
        let change = match entry.mode {
            Mode::Exclusive => return Err(ConnectError::AlreadyConnected),
            Mode::Shared if entry.priority != priority => return Err(ConnectError::PriorityMismatch),
            Mode::Shared => LineChange::Unchanged,
            Mode::Free => LineChange::Enable,
        };
        let handle = self.occupy(line, handler)?;
        let entry = &mut self.lines[line as usize];
        entry.mode = Mode::Shared;
        entry.priority = priority;
        Ok((handle, change))
    }

    /// Removes one connection. A stale handle does nothing.
    pub fn disconnect(&mut self, handle: IrqHandle) -> LineChange {
        match self.slots.get(handle.slot as usize).copied().flatten() {
            Some(slot) if slot.line == handle.line => {}
            _ => return LineChange::Unchanged,
        }
        self.slots[handle.slot as usize] = None;
        self.retire_slot(handle.line)
    }

    /// Removes every connection on a line.
    pub fn disconnect_line(&mut self, line: u32) -> LineChange {
        if self.lines.get(line as usize).is_none_or(|l| l.clients == 0) {
            return LineChange::Unchanged;
        }
        for slot in &mut self.slots {
            if slot.is_some_and(|s| s.line == line) {
                *slot = None;
            }
        }
        self.lines[line as usize].clients = 1;
        self.retire_slot(line)
    }

    fn retire_slot(&mut self, line: u32) -> LineChange {
        let first = self
            .slots
            .iter()
            .position(|s| s.is_some_and(|s| s.line == line))
            .unwrap_or(0) as u16;
        let entry = &mut self.lines[line as usize];
        entry.clients -= 1;
        entry.first_slot = first;
        if entry.clients == 0 {
            *entry = Line {
                total_unclaimed: entry.total_unclaimed,
                ..Line::new()
            };
            LineChange::Disable
        } else {
            LineChange::Unchanged
        }
    }

    /// The first handler of `line` at or after `cursor`, and the cursor to continue from.
    pub fn next(&self, line: u32, cursor: usize) -> Option<(usize, H)> {
        let entry = self.lines.get(line as usize)?;
        if entry.clients == 0 {
            return None;
        }
        let start = cursor.max(entry.first_slot as usize);
        self.slots.get(start..)?.iter().enumerate().find_map(|(offset, slot)| {
            let slot = (*slot)?;
            (slot.line == line).then_some((start + offset + 1, slot.handler))
        })
    }

    /// True if a dispatch that found no handler at all is a bug rather than a race.
    pub fn is_connected(&self, line: u32) -> bool {
        self.lines.get(line as usize).is_some_and(|l| l.clients > 0)
    }

    /// Records whether any client claimed the interrupt just dispatched on `line`.
    pub fn report(&mut self, line: u32, claimed: bool) -> DispatchVerdict {
        let limit = self.storm_limit;
        let Some(entry) = self.lines.get_mut(line as usize) else {
            return DispatchVerdict::Ok;
        };
        if claimed {
            entry.unclaimed = 0;
            return DispatchVerdict::Ok;
        }
        entry.unclaimed = entry.unclaimed.saturating_add(1);
        entry.total_unclaimed = entry.total_unclaimed.saturating_add(1);
        if limit != 0 && entry.unclaimed >= limit {
            entry.unclaimed = 0;
            DispatchVerdict::Storm
        } else {
            DispatchVerdict::Ok
        }
    }

    /// How many interrupts on `line` nobody has claimed, ever.
    pub fn total_unclaimed(&self, line: u32) -> u32 {
        self.lines.get(line as usize).map_or(0, |l| l.total_unclaimed)
    }

    /// How many handlers `line` has.
    pub fn clients(&self, line: u32) -> usize {
        self.lines.get(line as usize).map_or(0, |l| l.clients as usize)
    }

    /// Calls `f` with each connected handler, so unloading code can check nothing's left.
    pub fn any(&self, mut f: impl FnMut(H) -> bool) -> bool {
        self.slots.iter().flatten().any(|slot| f(slot.handler))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    type Table = IrqTable<u32, 8, 4>;

    fn run(table: &Table, line: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut cursor = 0;
        while let Some((next, handler)) = table.next(line, cursor) {
            out.push(handler);
            cursor = next;
        }
        out
    }

    // verifies: HRM-IRQ-002
    #[test]
    fn exclusive_line_refuses_a_second_client_of_either_kind() {
        let mut t = Table::new(0);
        assert_eq!(t.connect_exclusive(1, 0, 10).unwrap().1, LineChange::Enable);
        assert_eq!(t.connect_exclusive(1, 0, 11), Err(ConnectError::AlreadyConnected));
        assert_eq!(t.connect_shared(1, 0, 11), Err(ConnectError::AlreadyConnected));
        assert_eq!(run(&t, 1), [10]);
    }

    // verifies: HRM-IRQ-005
    #[test]
    fn shared_line_refuses_an_exclusive_client() {
        let mut t = Table::new(0);
        t.connect_shared(1, 0, 10).unwrap();
        assert_eq!(t.connect_exclusive(1, 0, 11), Err(ConnectError::AlreadyConnected));
    }

    // verifies: HRM-IRQ-005
    #[test]
    fn only_the_first_client_enables_and_only_the_last_disables() {
        let mut t = Table::new(0);
        let (a, change) = t.connect_shared(2, 1, 10).unwrap();
        assert_eq!(change, LineChange::Enable);
        let (b, change) = t.connect_shared(2, 1, 11).unwrap();
        assert_eq!(change, LineChange::Unchanged);
        assert_eq!(t.disconnect(a), LineChange::Unchanged);
        assert_eq!(run(&t, 2), [11]);
        assert_eq!(t.disconnect(b), LineChange::Disable);
        assert!(!t.is_connected(2));
    }

    #[test]
    fn a_line_can_change_mode_once_free() {
        let mut t = Table::new(0);
        let (a, _) = t.connect_shared(2, 1, 10).unwrap();
        t.disconnect(a);
        t.connect_exclusive(2, 3, 11).unwrap();
        assert_eq!(run(&t, 2), [11]);
    }

    #[test]
    fn clients_must_agree_on_priority() {
        let mut t = Table::new(0);
        t.connect_shared(2, 1, 10).unwrap();
        assert_eq!(t.connect_shared(2, 2, 11), Err(ConnectError::PriorityMismatch));
        assert_eq!(t.clients(2), 1);
    }

    // verifies: HRM-IRQ-005
    #[test]
    fn every_client_runs_and_other_lines_are_untouched() {
        let mut t = Table::new(0);
        t.connect_shared(2, 1, 10).unwrap();
        t.connect_exclusive(3, 1, 30).unwrap();
        t.connect_shared(2, 1, 11).unwrap();
        t.connect_shared(2, 1, 12).unwrap();
        assert_eq!(run(&t, 2), [10, 11, 12]);
        assert_eq!(run(&t, 3), [30]);
        assert_eq!(run(&t, 4), []);
    }

    #[test]
    fn slots_run_out_cleanly_and_can_be_reused() {
        let mut t = Table::new(0);
        let (a, _) = t.connect_shared(1, 0, 1).unwrap();
        for i in 2..=4 {
            t.connect_shared(1, 0, i).unwrap();
        }
        assert_eq!(t.connect_shared(1, 0, 5), Err(ConnectError::NoSlots));
        assert_eq!(t.connect_exclusive(2, 0, 6), Err(ConnectError::NoSlots));
        // A failed connection must not have marked the line as taken.
        assert!(!t.is_connected(2));
        t.disconnect(a);
        t.connect_exclusive(2, 0, 6).unwrap();
        assert_eq!(run(&t, 1), [2, 3, 4]);
    }

    // verifies: HRM-IRQ-002
    #[test]
    fn out_of_range_lines_are_refused_everywhere() {
        let mut t = Table::new(1);
        assert_eq!(t.connect_exclusive(8, 0, 1), Err(ConnectError::OutOfRange));
        assert_eq!(t.connect_shared(8, 0, 1), Err(ConnectError::OutOfRange));
        assert_eq!(t.next(8, 0), None);
        assert_eq!(t.report(8, false), DispatchVerdict::Ok);
        assert_eq!(t.disconnect_line(8), LineChange::Unchanged);
    }

    // verifies: HRM-IRQ-005
    #[test]
    fn a_client_removed_mid_dispatch_never_runs_and_later_ones_still_do() {
        let mut t = Table::new(0);
        let (_, _) = t.connect_shared(1, 0, 10).unwrap();
        let (b, _) = t.connect_shared(1, 0, 11).unwrap();
        t.connect_shared(1, 0, 12).unwrap();
        let (cursor, first) = t.next(1, 0).unwrap();
        assert_eq!(first, 10);
        t.disconnect(b);
        assert_eq!(t.next(1, cursor).map(|n| n.1), Some(12));
    }

    // verifies: HRM-IRQ-002
    #[test]
    fn a_stale_handle_cannot_remove_a_new_connection() {
        let mut t = Table::new(0);
        let (a, _) = t.connect_shared(1, 0, 10).unwrap();
        t.disconnect(a);
        assert_eq!(t.disconnect(a), LineChange::Unchanged);
        t.connect_shared(2, 0, 20).unwrap();
        assert_eq!(t.disconnect(a), LineChange::Unchanged);
        assert_eq!(run(&t, 2), [20]);
    }

    #[test]
    fn disconnecting_a_line_removes_all_of_its_clients() {
        let mut t = Table::new(0);
        t.connect_shared(1, 0, 10).unwrap();
        t.connect_shared(1, 0, 11).unwrap();
        t.connect_shared(2, 0, 20).unwrap();
        assert_eq!(t.disconnect_line(1), LineChange::Disable);
        assert_eq!(run(&t, 1), []);
        assert_eq!(run(&t, 2), [20]);
        assert_eq!(t.disconnect_line(1), LineChange::Unchanged);
    }

    // verifies: HRM-IRQ-006
    #[test]
    fn storm_needs_consecutive_unclaimed_interrupts() {
        let mut t = Table::new(3);
        t.connect_shared(1, 0, 10).unwrap();
        assert_eq!(t.report(1, false), DispatchVerdict::Ok);
        assert_eq!(t.report(1, false), DispatchVerdict::Ok);
        assert_eq!(t.report(1, true), DispatchVerdict::Ok);
        assert_eq!(t.report(1, false), DispatchVerdict::Ok);
        assert_eq!(t.report(1, false), DispatchVerdict::Ok);
        assert_eq!(t.report(1, false), DispatchVerdict::Storm);
        assert_eq!(t.total_unclaimed(1), 5);
    }

    // verifies: HRM-IRQ-006
    #[test]
    fn a_limit_of_zero_never_declares_a_storm() {
        let mut t = Table::new(0);
        t.connect_shared(1, 0, 10).unwrap();
        for _ in 0..10_000 {
            assert_eq!(t.report(1, false), DispatchVerdict::Ok);
        }
    }

    // verifies: HRM-IRQ-005
    #[test]
    fn random_operations_match_a_naive_model() {
        let mut seed = 0x1234_5678_9abc_def0_u64;
        let mut rand = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let mut t: IrqTable<u32, 4, 8> = IrqTable::new(0);
        let mut model: Vec<(IrqHandle, u32)> = Vec::new();
        let mut tag = 0;
        for _ in 0..20_000 {
            if rand(2) == 0 && !model.is_empty() {
                let (handle, _) = model.remove(rand(model.len() as u64) as usize);
                t.disconnect(handle);
            } else {
                tag += 1;
                if let Ok((handle, _)) = t.connect_shared(rand(4) as u32, 0, tag) {
                    model.push((handle, tag));
                }
            }
            for line in 0..4 {
                let mut seen = Vec::new();
                let mut cursor = 0;
                while let Some((next, handler)) = t.next(line, cursor) {
                    seen.push(handler);
                    cursor = next;
                }
                seen.sort();
                let mut want: Vec<u32> = model.iter().filter(|(h, _)| h.line == line).map(|m| m.1).collect();
                want.sort();
                assert_eq!(seen, want);
                assert_eq!(t.clients(line), want.len());
            }
        }
    }
}

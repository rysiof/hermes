//! Device power operations, over a forest of devices joined by `power-domains`.
//!
//! A domain is just a device with children. These hold between every operation:
//!
//! - An `Active` device's parent is `Active`.
//! - A device that isn't `Off` has a parent that isn't `Off`.
//! - A device with a usage count is `Active`.
//! - A device's usage count is what's been asked of it directly, plus one per child with a
//!   usage count, which is how a hold on a device keeps its whole chain of domains on.
//!
//! The kernel supplies the devices through [`Tree`]. Nothing here takes a lock: the caller makes
//! sure operations happen one at a time.

use super::{PmAction, PmError, PowerState, Restore, transition};

/// What an operation can see and change about a device.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Node {
    pub state: PowerState,
    pub restore: Restore,
    /// Includes the hold an asynchronous put hasn't released yet.
    pub usage: u32,
    /// An asynchronous put is waiting to release the last hold.
    pub pending_put: bool,
    /// When that happens, as an absolute tick.
    pub deadline: u64,
    /// Suspended on the way into a system sleep state, to be resumed on the way out.
    pub system_suspended: bool,
}

impl Node {
    pub const fn new() -> Self {
        Self {
            state: PowerState::Active,
            restore: Restore::Keep,
            usage: 0,
            pending_put: false,
            deadline: 0,
            system_suspended: false,
        }
    }
}

impl Default for Node {
    fn default() -> Self {
        Self::new()
    }
}

/// The devices, numbered `0..len`. Takes `&self`, as an action can call back into the kernel.
pub trait Tree {
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn parent(&self, device: usize) -> Option<usize>;
    fn node(&self, device: usize) -> Node;
    fn set_node(&self, device: usize, node: Node);
    /// True if the driver has a power callback. A device without one still has its state tracked
    /// when a domain takes its power, but it can't be suspended or resumed on its own.
    fn has_action(&self, device: usize) -> bool;
    /// Runs the driver's callback. A device without one succeeds without doing anything.
    fn act(&self, device: usize, action: PmAction) -> Result<(), i32>;
}

fn update<T: Tree>(tree: &T, device: usize, change: impl FnOnce(&mut Node)) {
    let mut node = tree.node(device);
    change(&mut node);
    tree.set_node(device, node);
}

/// Runs one action, through the state machine. On failure the device is as it was.
fn step<T: Tree>(tree: &T, device: usize, action: PmAction) -> Result<(), PmError> {
    let before = tree.node(device).state;
    let (during, after) = transition(before, action).ok_or(PmError::InvalidState)?;
    update(tree, device, |n| n.state = during);
    match tree.act(device, action) {
        Ok(()) => {
            update(tree, device, |n| n.state = after);
            Ok(())
        }
        Err(code) => {
            update(tree, device, |n| n.state = before);
            Err(PmError::Driver(code))
        }
    }
}

fn children<T: Tree>(tree: &T, device: usize) -> impl Iterator<Item = usize> + '_ {
    (0..tree.len()).filter(move |&c| tree.parent(c) == Some(device))
}

fn any_child_awake<T: Tree>(tree: &T, device: usize) -> bool {
    children(tree, device).any(|c| !matches!(tree.node(c).state, PowerState::Suspended | PowerState::Off))
}

fn parent_is_active<T: Tree>(tree: &T, device: usize) -> bool {
    tree.parent(device)
        .is_none_or(|p| tree.node(p).state == PowerState::Active)
}

fn is_within<T: Tree>(tree: &T, mut device: usize, root: usize) -> bool {
    loop {
        if device == root {
            return true;
        }
        match tree.parent(device) {
            Some(parent) => device = parent,
            None => return false,
        }
    }
}

/// `pm::device::suspend`: `Active` to `Suspended`. Refused while it's held or anything below it
/// is awake. Doing it twice is fine.
pub fn suspend<T: Tree>(tree: &T, device: usize) -> Result<(), PmError> {
    if !tree.has_action(device) {
        return Err(PmError::NotSupported);
    }
    let node = tree.node(device);
    match node.state {
        PowerState::Suspended => return Ok(()),
        PowerState::Active => {}
        _ => return Err(PmError::InvalidState),
    }
    if node.usage > 0 || any_child_awake(tree, device) {
        return Err(PmError::Busy);
    }
    step(tree, device, PmAction::Suspend)
}

/// `pm::device::resume`: `Suspended` to `Active`. Its domain has to be active already. Doing it
/// twice is fine.
pub fn resume<T: Tree>(tree: &T, device: usize) -> Result<(), PmError> {
    if !tree.has_action(device) {
        return Err(PmError::NotSupported);
    }
    match tree.node(device).state {
        PowerState::Active => return Ok(()),
        PowerState::Suspended => {}
        _ => return Err(PmError::InvalidState),
    }
    if !parent_is_active(tree, device) {
        return Err(PmError::DomainNotActive);
    }
    step(tree, device, PmAction::Resume)
}

/// Takes the power from `device` and everything below it, deepest first.
fn take_power<T: Tree>(tree: &T, device: usize, root: usize) -> Result<(), PmError> {
    for child in children(tree, device) {
        if tree.node(child).state != PowerState::Off {
            take_power(tree, child, root)?;
        }
    }
    let was = tree.node(device).state;
    if was == PowerState::Active {
        step(tree, device, PmAction::Suspend)?;
    }
    if let Err(error) = step(tree, device, PmAction::TurnOff) {
        if was == PowerState::Active {
            // Nothing can be done if this fails as well, and the original error says more.
            let _ = step(tree, device, PmAction::Resume);
        }
        return Err(error);
    }
    let restore = match (device == root, was) {
        (true, _) => Restore::Keep,
        (false, PowerState::Active) => Restore::ToActive,
        (false, _) => Restore::ToSuspended,
    };
    update(tree, device, |n| n.restore = restore);
    Ok(())
}

/// Gives back what a domain's power going away took from what's below it, top down. Anything that
/// was already off in its own right stays off, along with whatever is below it. Carries on past
/// failures, which keep their place to be tried again, and returns the first.
fn restore_below<T: Tree>(tree: &T, device: usize) -> Result<(), PmError> {
    let mut result = Ok(());
    for child in children(tree, device) {
        let node = tree.node(child);
        if node.state == PowerState::Off {
            if node.restore == Restore::Keep {
                continue;
            }
            if let Err(error) = step(tree, child, PmAction::TurnOn) {
                result = result.and(Err(error));
                continue;
            }
            update(tree, child, |n| n.restore = Restore::Keep);
            if node.restore == Restore::ToActive
                && parent_is_active(tree, child)
                && let Err(error) = step(tree, child, PmAction::Resume)
            {
                result = result.and(Err(error));
            }
        }
        result = result.and(restore_below(tree, child));
    }
    result
}

/// `pm::domain::turn_off`: takes the power from a device and everything below it. Refused, with
/// nothing changed, if anything there has a usage count. If a driver refuses, whatever had already
/// gone off comes back, so it's all or nothing. A device that's off already stays that way, and
/// on `turn_on` isn't brought back.
pub fn turn_off<T: Tree>(tree: &T, root: usize) -> Result<(), PmError> {
    if tree.node(root).state == PowerState::Off {
        return Ok(());
    }
    if (0..tree.len()).any(|d| is_within(tree, d, root) && tree.node(d).usage > 0) {
        return Err(PmError::Busy);
    }
    let result = take_power(tree, root, root);
    if result.is_err() {
        // Nothing can be done if a device won't come back, and the original error says more.
        let _ = restore_below(tree, root);
    }
    result
}

/// `pm::domain::turn_on`: makes a device `Active`, along with the domains above it. What losing
/// power took from below it is given back as it was.
pub fn turn_on<T: Tree>(tree: &T, device: usize) -> Result<(), PmError> {
    if let Some(parent) = tree.parent(device) {
        turn_on(tree, parent)?;
    }
    if tree.node(device).state == PowerState::Off {
        step(tree, device, PmAction::TurnOn)?;
        update(tree, device, |n| n.restore = Restore::Keep);
    }
    if tree.node(device).state == PowerState::Suspended {
        step(tree, device, PmAction::Resume)?;
    }
    restore_below(tree, device)
}

/// `pm::device::runtime_get`: takes a hold on a device, which makes it `Active` along with its
/// chain of domains and stays that way until the matching put.
pub fn get<T: Tree>(tree: &T, device: usize) -> Result<(), PmError> {
    let node = tree.node(device);
    if node.pending_put {
        // A put that hadn't happened yet: its hold is this one now.
        update(tree, device, |n| n.pending_put = false);
        return Ok(());
    }
    if node.usage > 0 {
        update(tree, device, |n| {
            n.usage = n.usage.checked_add(1).expect("too many gets on a device");
        });
        return Ok(());
    }
    let parent = tree.parent(device);
    if let Some(parent) = parent {
        get(tree, parent)?;
    }
    let was_off = tree.node(device).state == PowerState::Off;
    let woken = wake(tree, device);
    if let Err(error) = woken {
        if let Some(parent) = parent {
            // The get is failing anyway, so a failure to suspend adds nothing.
            let _ = put(tree, parent);
        }
        return Err(error);
    }
    update(tree, device, |n| n.usage = 1);
    if was_off {
        // The hold succeeded. A device below that didn't come back says so when it's next used.
        let _ = restore_below(tree, device);
    }
    Ok(())
}

fn wake<T: Tree>(tree: &T, device: usize) -> Result<(), PmError> {
    if tree.node(device).state == PowerState::Off {
        step(tree, device, PmAction::TurnOn)?;
        update(tree, device, |n| n.restore = Restore::Keep);
    }
    if tree.node(device).state == PowerState::Suspended {
        step(tree, device, PmAction::Resume)?;
    }
    if tree.node(device).state == PowerState::Active {
        Ok(())
    } else {
        Err(PmError::InvalidState)
    }
}

/// `pm::device::runtime_put`: gives up a hold. The last one suspends the device, if it has a power
/// callback and everything below it is asleep, and then gives up its hold on its domain.
pub fn put<T: Tree>(tree: &T, device: usize) -> Result<(), PmError> {
    let node = tree.node(device);
    if node.usage == 0 || node.pending_put {
        return Err(PmError::NotHeld);
    }
    release(tree, device)
}

fn release<T: Tree>(tree: &T, device: usize) -> Result<(), PmError> {
    let usage = tree.node(device).usage - 1;
    update(tree, device, |n| n.usage = usage);
    if usage > 0 {
        return Ok(());
    }
    let mut result = Ok(());
    if tree.has_action(device) && !any_child_awake(tree, device) {
        result = step(tree, device, PmAction::Suspend);
    }
    if let Some(parent) = tree.parent(device) {
        result = result.and(put(tree, parent));
    }
    result
}

/// `pm::device::runtime_put_async`: as [`put`], but the last hold is only given up at `deadline`,
/// by [`run_due_puts`], and a get before then cancels it. Saves suspending and resuming a device
/// that's used in bursts.
pub fn put_async<T: Tree>(tree: &T, device: usize, deadline: u64) -> Result<(), PmError> {
    let node = tree.node(device);
    if node.usage == 0 || node.pending_put {
        return Err(PmError::NotHeld);
    }
    if node.usage > 1 {
        update(tree, device, |n| n.usage -= 1);
    } else {
        update(tree, device, |n| {
            n.pending_put = true;
            n.deadline = deadline;
        });
    }
    Ok(())
}

/// Finishes each asynchronous put that's due at `now`. Returns when the next is due, and the first
/// error from a driver.
pub fn run_due_puts<T: Tree>(tree: &T, now: u64) -> (Option<u64>, Result<(), PmError>) {
    let mut result = Ok(());
    for device in 0..tree.len() {
        let node = tree.node(device);
        if node.pending_put && node.deadline <= now {
            update(tree, device, |n| n.pending_put = false);
            result = result.and(release(tree, device));
        }
    }
    let next = (0..tree.len())
        .map(|d| tree.node(d))
        .filter(|n| n.pending_put)
        .map(|n| n.deadline)
        .min();
    (next, result)
}

/// Suspends a device on the way into a system sleep state, if it's awake with nothing depending on
/// it. A device someone is holding on to, or a domain with something awake below it, stays awake.
/// Its state afterwards says which happened.
pub fn system_suspend<T: Tree>(tree: &T, device: usize) -> Result<(), PmError> {
    let node = tree.node(device);
    if node.state != PowerState::Active
        || node.usage > 0
        || !tree.has_action(device)
        || any_child_awake(tree, device)
    {
        return Ok(());
    }
    step(tree, device, PmAction::Suspend)?;
    update(tree, device, |n| n.system_suspended = true);
    Ok(())
}

/// Resumes a device, if [`system_suspend`] suspended it.
pub fn system_resume<T: Tree>(tree: &T, device: usize) -> Result<(), PmError> {
    if !tree.node(device).system_suspended {
        return Ok(());
    }
    update(tree, device, |n| n.system_suspended = false);
    step(tree, device, PmAction::Resume)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeSet;
    use std::vec;
    use std::vec::Vec;

    /// A forest in plain memory, which checks the rules from inside each action, and can be told to
    /// fail one.
    struct TestTree {
        parents: Vec<Option<usize>>,
        nodes: RefCell<Vec<Node>>,
        actionless: Vec<bool>,
        log: RefCell<Vec<(usize, PmAction)>>,
        fail: Cell<Option<(usize, PmAction, i32)>>,
    }

    impl TestTree {
        fn new(parents: &[Option<usize>]) -> Self {
            Self {
                parents: parents.to_vec(),
                nodes: RefCell::new(vec![Node::new(); parents.len()]),
                actionless: vec![false; parents.len()],
                log: RefCell::new(Vec::new()),
                fail: Cell::new(None),
            }
        }

        fn state(&self, device: usize) -> PowerState {
            self.node(device).state
        }

        fn states(&self) -> Vec<PowerState> {
            self.nodes.borrow().iter().map(|n| n.state).collect()
        }

        fn take_log(&self) -> Vec<(usize, PmAction)> {
            self.log.take()
        }

        fn fail_once(&self, device: usize, action: PmAction, code: i32) {
            self.fail.set(Some((device, action, code)));
        }

        /// The rules that must hold throughout, including while an action runs.
        fn check_order(&self, device: usize, action: PmAction) {
            let parent = self.parents[device].map(|p| self.state(p));
            match action {
                PmAction::Resume => assert_eq!(parent.unwrap_or(PowerState::Active), PowerState::Active),
                PmAction::TurnOn => assert_ne!(parent, Some(PowerState::Off), "{device}: on before its domain"),
                PmAction::Suspend | PmAction::TurnOff => {
                    for child in children(self, device) {
                        let state = self.state(child);
                        assert!(
                            matches!(state, PowerState::Suspended | PowerState::Off),
                            "{device}: {action:?} with child {child} {state:?}"
                        );
                    }
                }
            }
            if action == PmAction::TurnOff {
                for child in children(self, device) {
                    assert_eq!(self.state(child), PowerState::Off, "{device}: off before child {child}");
                }
            }
        }
    }

    impl Tree for TestTree {
        fn len(&self) -> usize {
            self.parents.len()
        }

        fn parent(&self, device: usize) -> Option<usize> {
            self.parents[device]
        }

        fn node(&self, device: usize) -> Node {
            self.nodes.borrow()[device]
        }

        fn set_node(&self, device: usize, node: Node) {
            self.nodes.borrow_mut()[device] = node;
        }

        fn has_action(&self, device: usize) -> bool {
            !self.actionless[device]
        }

        fn act(&self, device: usize, action: PmAction) -> Result<(), i32> {
            self.check_order(device, action);
            let during = self.state(device);
            assert!(
                matches!(during, PowerState::Suspending | PowerState::Resuming),
                "action during {during:?}"
            );
            self.log.borrow_mut().push((device, action));
            if let Some((d, a, code)) = self.fail.get()
                && d == device
                && a == action
            {
                self.fail.set(None);
                return Err(code);
            }
            Ok(())
        }
    }

    use PmAction::{Resume, Suspend, TurnOff, TurnOn};
    use PowerState::{Active, Off, Suspended};

    // 0 is a domain with children 1 and 2, and 2 is a domain with child 3. 4 is on its own.
    const NESTED: [Option<usize>; 5] = [None, Some(0), Some(0), Some(2), None];

    #[test]
    fn suspend_and_resume_call_the_driver_once_each() {
        let tree = TestTree::new(&[None]);
        suspend(&tree, 0).unwrap();
        suspend(&tree, 0).unwrap();
        assert_eq!(tree.state(0), Suspended);
        resume(&tree, 0).unwrap();
        resume(&tree, 0).unwrap();
        assert_eq!(tree.state(0), Active);
        assert_eq!(tree.take_log(), [(0, Suspend), (0, Resume)]);
    }

    #[test]
    fn a_failed_action_leaves_the_state_alone() {
        let tree = TestTree::new(&[None]);
        tree.fail_once(0, Suspend, -5);
        assert_eq!(suspend(&tree, 0), Err(PmError::Driver(-5)));
        assert_eq!(tree.state(0), Active);
        suspend(&tree, 0).unwrap();
        tree.fail_once(0, Resume, -6);
        assert_eq!(resume(&tree, 0), Err(PmError::Driver(-6)));
        assert_eq!(tree.state(0), Suspended);
    }

    #[test]
    fn no_callback_means_no_suspend_or_resume() {
        let mut tree = TestTree::new(&[None]);
        tree.actionless[0] = true;
        assert_eq!(suspend(&tree, 0), Err(PmError::NotSupported));
        assert_eq!(resume(&tree, 0), Err(PmError::NotSupported));
        assert_eq!(tree.state(0), Active);
    }

    #[test]
    fn suspend_refuses_while_held() {
        let tree = TestTree::new(&[None]);
        get(&tree, 0).unwrap();
        assert_eq!(suspend(&tree, 0), Err(PmError::Busy));
        put(&tree, 0).unwrap();
        assert_eq!(tree.state(0), Suspended);
    }

    #[test]
    fn a_domain_cant_be_suspended_under_an_awake_child() {
        let tree = TestTree::new(&NESTED);
        assert_eq!(suspend(&tree, 0), Err(PmError::Busy));
        suspend(&tree, 1).unwrap();
        suspend(&tree, 3).unwrap();
        suspend(&tree, 2).unwrap();
        suspend(&tree, 0).unwrap();
    }

    #[test]
    fn a_child_cant_resume_under_a_sleeping_domain() {
        let tree = TestTree::new(&[None, Some(0)]);
        suspend(&tree, 1).unwrap();
        suspend(&tree, 0).unwrap();
        assert_eq!(resume(&tree, 1), Err(PmError::DomainNotActive));
    }

    #[test]
    fn turning_off_goes_deepest_first_and_on_comes_back_as_it_was() {
        let tree = TestTree::new(&NESTED);
        suspend(&tree, 1).unwrap();
        tree.take_log();
        turn_off(&tree, 0).unwrap();
        assert_eq!(
            tree.take_log(),
            [
                (1, TurnOff),
                (3, Suspend),
                (3, TurnOff),
                (2, Suspend),
                (2, TurnOff),
                (0, Suspend),
                (0, TurnOff)
            ]
        );
        assert_eq!(tree.states(), [Off, Off, Off, Off, Active]);
        turn_on(&tree, 0).unwrap();
        assert_eq!(
            tree.take_log(),
            [
                (0, TurnOn),
                (0, Resume),
                (1, TurnOn),
                (2, TurnOn),
                (2, Resume),
                (3, TurnOn),
                (3, Resume)
            ]
        );
        // 1 was suspended, so it stays suspended. The rest were active.
        assert_eq!(tree.states(), [Active, Suspended, Active, Active, Active]);
    }

    #[test]
    fn turning_off_refuses_while_anything_below_is_held() {
        let tree = TestTree::new(&NESTED);
        get(&tree, 3).unwrap();
        tree.take_log();
        assert_eq!(turn_off(&tree, 0), Err(PmError::Busy));
        assert_eq!(turn_off(&tree, 2), Err(PmError::Busy));
        assert_eq!(turn_off(&tree, 3), Err(PmError::Busy));
        assert_eq!(tree.take_log(), []);
        assert_eq!(tree.states(), [Active; 5]);
        put(&tree, 3).unwrap();
        turn_off(&tree, 0).unwrap();
        assert_eq!(tree.state(3), Off);
    }

    #[test]
    fn a_domain_with_a_hold_of_its_own_stays_on() {
        let tree = TestTree::new(&NESTED);
        get(&tree, 0).unwrap();
        assert_eq!(turn_off(&tree, 0), Err(PmError::Busy));
        // Its children aren't what's held, so they can go.
        turn_off(&tree, 2).unwrap();
        assert_eq!(tree.states(), [Active, Active, Off, Off, Active]);
    }

    #[test]
    fn a_refusing_driver_undoes_the_whole_turn_off() {
        let tree = TestTree::new(&NESTED);
        suspend(&tree, 1).unwrap();
        let before = tree.states();
        for (device, action) in [(3, TurnOff), (3, Suspend), (2, TurnOff), (0, TurnOff), (1, TurnOff)] {
            tree.fail_once(device, action, -7);
            assert_eq!(turn_off(&tree, 0), Err(PmError::Driver(-7)), "{device} {action:?}");
            assert_eq!(tree.states(), before, "{device} {action:?}");
        }
    }

    #[test]
    fn something_turned_off_on_its_own_stays_off() {
        let tree = TestTree::new(&NESTED);
        turn_off(&tree, 2).unwrap();
        assert_eq!(tree.states(), [Active, Active, Off, Off, Active]);
        turn_off(&tree, 0).unwrap();
        turn_on(&tree, 0).unwrap();
        // 2 was off in its own right, and 3 under it because of that.
        assert_eq!(tree.states(), [Active, Active, Off, Off, Active]);
        turn_on(&tree, 2).unwrap();
        assert_eq!(tree.states(), [Active; 5]);
    }

    #[test]
    fn turning_on_a_child_brings_up_the_domains_above_it() {
        let tree = TestTree::new(&NESTED);
        turn_off(&tree, 0).unwrap();
        tree.take_log();
        turn_on(&tree, 3).unwrap();
        assert_eq!(tree.states(), [Active; 5]);
    }

    #[test]
    fn a_get_powers_the_chain_and_the_put_lets_it_go() {
        let tree = TestTree::new(&[None, Some(0), Some(1)]);
        // All asleep, but on.
        suspend(&tree, 2).unwrap();
        suspend(&tree, 1).unwrap();
        suspend(&tree, 0).unwrap();
        tree.take_log();
        get(&tree, 2).unwrap();
        assert_eq!(tree.take_log(), [(0, Resume), (1, Resume), (2, Resume)]);
        assert_eq!(tree.node(0).usage, 1);
        assert_eq!(tree.node(1).usage, 1);
        assert_eq!(tree.node(2).usage, 1);
        get(&tree, 2).unwrap();
        assert_eq!(tree.node(2).usage, 2);
        assert_eq!(tree.node(1).usage, 1, "a child counts once, however many holds it has");
        put(&tree, 2).unwrap();
        assert_eq!(tree.take_log(), []);
        put(&tree, 2).unwrap();
        assert_eq!(tree.take_log(), [(2, Suspend), (1, Suspend), (0, Suspend)]);
        assert_eq!(put(&tree, 2), Err(PmError::NotHeld));
    }

    #[test]
    fn a_get_under_an_off_domain_turns_it_on() {
        let tree = TestTree::new(&[None, Some(0), Some(0)]);
        turn_off(&tree, 0).unwrap();
        tree.take_log();
        get(&tree, 1).unwrap();
        assert_eq!(tree.states(), [Active, Active, Active]);
        assert_eq!(tree.node(2).restore, Restore::Keep);
    }

    #[test]
    fn a_failed_get_gives_back_the_domains_hold() {
        let tree = TestTree::new(&[None, Some(0)]);
        suspend(&tree, 1).unwrap();
        tree.fail_once(1, Resume, -3);
        assert_eq!(get(&tree, 1), Err(PmError::Driver(-3)));
        assert_eq!(tree.node(1).usage, 0);
        assert_eq!(tree.node(0).usage, 0);
        assert_eq!(tree.state(1), Suspended);
        assert_eq!(tree.state(0), Suspended, "nothing needed it any more");
    }

    #[test]
    fn a_failed_put_keeps_the_device_up_and_still_lets_go_of_the_domain() {
        let tree = TestTree::new(&[None, Some(0)]);
        get(&tree, 1).unwrap();
        tree.fail_once(1, Suspend, -4);
        assert_eq!(put(&tree, 1), Err(PmError::Driver(-4)));
        assert_eq!(tree.node(1).usage, 0);
        assert_eq!(tree.node(0).usage, 0);
        assert_eq!(tree.state(1), Active);
        assert_eq!(tree.state(0), Active, "it can't suspend under an active child");
    }

    #[test]
    fn async_puts_wait_for_their_time() {
        let tree = TestTree::new(&[None, Some(0)]);
        get(&tree, 1).unwrap();
        put_async(&tree, 1, 50).unwrap();
        assert_eq!(put_async(&tree, 1, 50), Err(PmError::NotHeld));
        assert_eq!(put(&tree, 1), Err(PmError::NotHeld));
        assert_eq!(run_due_puts(&tree, 49), (Some(50), Ok(())));
        assert_eq!(tree.state(1), Active);
        assert_eq!(turn_off(&tree, 0), Err(PmError::Busy), "still held until it finishes");
        assert_eq!(run_due_puts(&tree, 50), (None, Ok(())));
        assert_eq!(tree.state(1), Suspended);
        assert_eq!(tree.node(0).usage, 0);
    }

    #[test]
    fn a_get_cancels_an_async_put() {
        let tree = TestTree::new(&[None]);
        get(&tree, 0).unwrap();
        put_async(&tree, 0, 50).unwrap();
        tree.take_log();
        get(&tree, 0).unwrap();
        assert_eq!(tree.node(0).usage, 1);
        assert_eq!(run_due_puts(&tree, 100), (None, Ok(())));
        assert_eq!(tree.take_log(), []);
        assert_eq!(tree.state(0), Active);
        put(&tree, 0).unwrap();
        assert_eq!(tree.state(0), Suspended);
    }

    #[test]
    fn an_async_put_that_isnt_the_last_just_counts_down() {
        let tree = TestTree::new(&[None]);
        get(&tree, 0).unwrap();
        get(&tree, 0).unwrap();
        put_async(&tree, 0, 50).unwrap();
        assert_eq!(tree.node(0).usage, 1);
        assert!(!tree.node(0).pending_put);
    }

    #[test]
    fn system_suspend_leaves_what_someone_needs() {
        let tree = TestTree::new(&[None, Some(0), None]);
        get(&tree, 1).unwrap();
        for device in [2, 1, 0] {
            system_suspend(&tree, device).unwrap();
        }
        assert_eq!(tree.states(), [Active, Active, Suspended]);
        for device in [0, 1, 2] {
            system_resume(&tree, device).unwrap();
        }
        assert_eq!(tree.states(), [Active, Active, Active]);
    }

    #[test]
    fn system_resume_doesnt_wake_what_was_already_asleep() {
        let tree = TestTree::new(&[None]);
        suspend(&tree, 0).unwrap();
        tree.take_log();
        system_suspend(&tree, 0).unwrap();
        system_resume(&tree, 0).unwrap();
        assert_eq!(tree.take_log(), []);
        assert_eq!(tree.state(0), Suspended);
    }

    #[test]
    fn a_callback_that_reenters_on_itself_is_refused() {
        struct Reentrant(TestTree, Cell<Option<Result<(), PmError>>>);
        impl Tree for Reentrant {
            fn len(&self) -> usize {
                self.0.len()
            }
            fn parent(&self, device: usize) -> Option<usize> {
                self.0.parent(device)
            }
            fn node(&self, device: usize) -> Node {
                self.0.node(device)
            }
            fn set_node(&self, device: usize, node: Node) {
                self.0.set_node(device, node)
            }
            fn has_action(&self, device: usize) -> bool {
                self.0.has_action(device)
            }
            fn act(&self, device: usize, _action: PmAction) -> Result<(), i32> {
                self.1.set(Some(suspend(self, device)));
                Ok(())
            }
        }
        let tree = Reentrant(TestTree::new(&[None]), Cell::new(None));
        suspend(&tree, 0).unwrap();
        assert_eq!(tree.1.get(), Some(Err(PmError::InvalidState)));
    }

    /// A deliberately naive idea of what should happen: every rule written out over whole-tree
    /// snapshots, with none of the code above.
    #[derive(Clone, Debug, PartialEq)]
    struct Model {
        parents: Vec<Option<usize>>,
        states: Vec<PowerState>,
        // Holds from the application, not from children.
        own: Vec<u32>,
        // Devices off only because a domain above them went off, and what they were then.
        collateral: Vec<Option<PowerState>>,
    }

    impl Model {
        fn new(parents: &[Option<usize>]) -> Self {
            Self {
                parents: parents.to_vec(),
                states: vec![Active; parents.len()],
                own: vec![0; parents.len()],
                collateral: vec![None; parents.len()],
            }
        }

        fn kids(&self, d: usize) -> Vec<usize> {
            (0..self.parents.len()).filter(|&c| self.parents[c] == Some(d)).collect()
        }

        fn descendants(&self, d: usize) -> Vec<usize> {
            let mut all = vec![];
            for k in self.kids(d) {
                all.push(k);
                all.extend(self.descendants(k));
            }
            all
        }

        fn chain(&self, d: usize) -> Vec<usize> {
            let mut all = vec![d];
            while let Some(p) = self.parents[*all.last().unwrap()] {
                all.push(p);
            }
            all.reverse();
            all
        }

        fn total_usage(&self, d: usize) -> u32 {
            self.own[d] + self.kids(d).iter().filter(|&&k| self.total_usage(k) > 0).count() as u32
        }

        fn held(&self, d: usize) -> bool {
            self.total_usage(d) > 0
        }

        fn kids_asleep(&self, d: usize) -> bool {
            self.kids(d).iter().all(|&k| self.states[k] != Active)
        }

        fn suspend(&mut self, d: usize) -> Result<(), PmError> {
            match self.states[d] {
                Suspended => Ok(()),
                Off => Err(PmError::InvalidState),
                _ if self.held(d) || !self.kids_asleep(d) => Err(PmError::Busy),
                _ => {
                    self.states[d] = Suspended;
                    Ok(())
                }
            }
        }

        fn resume(&mut self, d: usize) -> Result<(), PmError> {
            match self.states[d] {
                Active => Ok(()),
                Off => Err(PmError::InvalidState),
                _ if self.parents[d].is_some_and(|p| self.states[p] != Active) => Err(PmError::DomainNotActive),
                _ => {
                    self.states[d] = Active;
                    Ok(())
                }
            }
        }

        fn turn_off(&mut self, d: usize) -> Result<(), PmError> {
            if self.states[d] == Off {
                return Ok(());
            }
            let below = self.descendants(d);
            if self.held(d) || below.iter().any(|&k| self.held(k)) {
                return Err(PmError::Busy);
            }
            for k in below {
                // Off already means it's not this operation's doing.
                if self.states[k] != Off {
                    self.collateral[k] = Some(self.states[k]);
                    self.states[k] = Off;
                }
            }
            self.states[d] = Off;
            self.collateral[d] = None;
            Ok(())
        }

        fn give_back(&mut self, d: usize) {
            for k in self.kids(d) {
                if self.states[k] == Off {
                    match self.collateral[k].take() {
                        None => continue,
                        Some(was) => self.states[k] = was,
                    }
                }
                self.give_back(k);
            }
        }

        fn turn_on(&mut self, d: usize) -> Result<(), PmError> {
            for link in self.chain(d) {
                if self.states[link] != Active {
                    self.states[link] = Active;
                    self.collateral[link] = None;
                }
                self.give_back(link);
            }
            Ok(())
        }

        fn get(&mut self, d: usize) -> Result<(), PmError> {
            let was_off: Vec<usize> = self.chain(d).into_iter().filter(|&l| self.states[l] == Off).collect();
            self.own[d] += 1;
            for link in self.chain(d) {
                self.states[link] = Active;
                self.collateral[link] = None;
            }
            for link in was_off {
                self.give_back(link);
            }
            Ok(())
        }

        fn put(&mut self, d: usize) -> Result<(), PmError> {
            if self.own[d] == 0 {
                return Err(PmError::NotHeld);
            }
            let held_before: Vec<bool> = (0..self.own.len()).map(|i| self.held(i)).collect();
            self.own[d] -= 1;
            // Whatever stopped being held suspends, deepest first, if nothing below is awake.
            let mut chain = self.chain(d);
            chain.reverse();
            for link in chain {
                if held_before[link] && !self.held(link) && self.kids_asleep(link) {
                    self.states[link] = Suspended;
                }
            }
            Ok(())
        }
    }

    fn random_forest(rng: &mut Rng) -> Vec<Option<usize>> {
        let len = 1 + rng.below(9) as usize;
        (0..len)
            .map(|i| (i > 0 && rng.below(4) != 0).then(|| rng.below(i as u64) as usize))
            .collect()
    }

    fn assert_invariants(tree: &TestTree, model: &Model, seed: u64) {
        let nodes: Vec<Node> = (0..tree.len()).map(|d| tree.node(d)).collect();
        for d in 0..tree.len() {
            let n = nodes[d];
            if let Some(p) = tree.parent(d) {
                if n.state == Active {
                    assert_eq!(nodes[p].state, Active, "seed {seed}: {d} active under {p}");
                }
                if n.state != Off {
                    assert_ne!(nodes[p].state, Off, "seed {seed}: {d} on under {p}");
                }
            }
            if n.usage > 0 {
                assert_eq!(n.state, Active, "seed {seed}: {d} held but not active");
            }
            let from_children = children(tree, d).filter(|&c| nodes[c].usage > 0).count() as u32;
            assert_eq!(n.usage, model.own[d] + from_children, "seed {seed}: {d}'s usage");
        }
    }

    #[test]
    fn agrees_with_a_naive_model() {
        for seed in 0..300 {
            let mut rng = Rng::new(seed);
            let parents = random_forest(&mut rng);
            let tree = TestTree::new(&parents);
            let mut model = Model::new(&parents);
            for _ in 0..300 {
                let d = rng.below(parents.len() as u64) as usize;
                let (expected, actual) = match rng.below(6) {
                    0 => (model.suspend(d), suspend(&tree, d)),
                    1 => (model.resume(d), resume(&tree, d)),
                    2 => (model.turn_off(d), turn_off(&tree, d)),
                    3 => (model.turn_on(d), turn_on(&tree, d)),
                    4 => (model.get(d), get(&tree, d)),
                    _ => (
                        model.put(d),
                        // A device's own holds are what the model counts, and only they can be put.
                        if model_own_is_zero_before(&tree, &parents, d) {
                            Err(PmError::NotHeld)
                        } else {
                            put(&tree, d)
                        },
                    ),
                };
                assert_eq!(actual, expected, "seed {seed}: device {d}");
                assert_eq!(tree.states(), model.states, "seed {seed}: device {d}");
                assert_invariants(&tree, &model, seed);
            }
        }
    }

    /// The kernel can't tell a child's hold from an application's, so a put more than the application
    /// did would eat into a child's. That's a bug in the caller, which the model has no way to mimic.
    fn model_own_is_zero_before(tree: &TestTree, parents: &[Option<usize>], d: usize) -> bool {
        let from_children = (0..parents.len())
            .filter(|&c| parents[c] == Some(d) && tree.node(c).usage > 0)
            .count() as u32;
        tree.node(d).usage <= from_children
    }

    /// With one driver failing somewhere: `turn_off` must undo everything, and the rest must keep
    /// the invariants, as what they leave behind is less clear cut.
    #[test]
    fn failing_drivers_never_break_the_rules() {
        for seed in 0..300 {
            let mut rng = Rng::new(seed);
            let parents = random_forest(&mut rng);
            let tree = TestTree::new(&parents);
            let mut own = vec![0; parents.len()];
            for _ in 0..300 {
                let d = rng.below(parents.len() as u64) as usize;
                let victim = rng.below(parents.len() as u64) as usize;
                let action = [Suspend, Resume, TurnOn, TurnOff][rng.below(4) as usize];
                let before = tree.states();
                if rng.below(3) == 0 {
                    tree.fail_once(victim, action, -9);
                }
                match rng.below(6) {
                    0 => drop(suspend(&tree, d)),
                    1 => drop(resume(&tree, d)),
                    2 => {
                        if turn_off(&tree, d).is_err() {
                            assert_eq!(tree.states(), before, "seed {seed}: turn_off wasn't undone");
                        }
                    }
                    3 => drop(turn_on(&tree, d)),
                    4 => {
                        if get(&tree, d).is_ok() {
                            own[d] += 1;
                        }
                    }
                    _ => {
                        if own[d] > 0 {
                            own[d] -= 1;
                            // Fails only because of the driver, and the hold is given up all the same.
                            let _ = put(&tree, d);
                        }
                    }
                }
                tree.fail.set(None);
                let model = Model {
                    parents: parents.clone(),
                    states: tree.states(),
                    own: own.clone(),
                    collateral: vec![None; parents.len()],
                };
                assert_invariants(&tree, &model, seed);
            }
        }
    }

    /// Running the system path doesn't disturb anything once it has come back, whatever it found.
    #[test]
    fn a_system_sleep_leaves_everything_as_it_was() {
        for seed in 0..200 {
            let mut rng = Rng::new(seed);
            let parents = random_forest(&mut rng);
            let tree = TestTree::new(&parents);
            for _ in 0..30 {
                let d = rng.below(parents.len() as u64) as usize;
                let _ = match rng.below(4) {
                    0 => suspend(&tree, d),
                    1 => turn_off(&tree, d),
                    2 => get(&tree, d),
                    _ => turn_on(&tree, d),
                };
            }
            let before: Vec<Node> = (0..tree.len()).map(|d| tree.node(d)).collect();
            tree.take_log();
            for d in (0..tree.len()).rev() {
                system_suspend(&tree, d).unwrap();
            }
            let suspended: BTreeSet<usize> = tree
                .take_log()
                .iter()
                .map(|&(d, action)| {
                    assert_eq!(action, Suspend);
                    d
                })
                .collect();
            for d in 0..tree.len() {
                if before[d].state == Active && before[d].usage > 0 {
                    assert!(!suspended.contains(&d), "seed {seed}: suspended a held device");
                }
            }
            for d in 0..tree.len() {
                system_resume(&tree, d).unwrap();
            }
            let after: Vec<Node> = (0..tree.len()).map(|d| tree.node(d)).collect();
            assert_eq!(after, before, "seed {seed}");
        }
    }
}

//! A state machine framework, after Zephyr's `lib/smf`: flat and hierarchical states, with entry, run
//! and exit actions, as plain functions in statics.
//!
//! ```ignore
//! static IDLE: State<Motor> = State::new().entry(stop_motor).run(check_start);
//! static MOVING: State<Motor> = State::new().entry(start_motor).exit(stop_motor).run(check_stop);
//!
//! fn check_start(sm: &mut Smf<Motor>) -> Flow {
//!     if sm.data.start_wanted {
//!         sm.set_state(&MOVING);
//!     }
//!     Flow::Propagate
//! }
//!
//! let mut sm = Smf::new(Motor::default());
//! sm.set_initial(&IDLE);
//! while sm.run_state() == 0 { /* wait for something to happen */ }
//! ```
//!
//! The order of everything, the same as Zephyr's with its ancestor and initial transition options on:
//!
//! - **Starting**: entry actions from the outermost state down to the initial one, and if that names
//!   an `initial` child, on down through those to the innermost.
//! - **Running**: the run action of the current state, then those of its parents, innermost first,
//!   until one returns [`Flow::Handled`] or changes state.
//! - **Changing state**: from `set_state`, within the action calling it, so what comes after that call
//!   runs after the change. Exit actions of the current state and up, innermost first, as far as but
//!   not including the nearest state that contains both ends, then entry actions going back down, the
//!   target's last. A state that goes to a parent of its own doesn't leave or re-enter that parent.
//! - **A state going to itself** runs its own exit and entry as well, with those of any children it's
//!   running through first and last. That's the only way an ancestor's actions run in a change that
//!   stays inside it.
//! - Changing state is ignored from an exit action, as a change is already under way, and is
//!   counted by [`Smf::refused_changes`], where Zephyr logs it.
//! - **Terminating** stops things at once: nothing else runs, in this action's chain or afterwards,
//!   and `run_state` returns the value from then on. It's the caller's job to stop asking.
//!
//! Where this differs from Zephyr is an entry action that changes state part way down a chain. Zephyr
//! goes on to enter what's left of the first target, though the machine is no longer heading there.
//! Here that chain stops, since the second change has already entered everything that's now current.

/// An entry or exit action.
pub type Action<C> = fn(&mut Smf<C>);

/// A run action's answer: whether its parent should run too.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Flow {
    /// Go on to the parent's run action.
    Propagate,
    /// This state dealt with it. Stop here.
    Handled,
}

/// One state. Declare it in a static, as it's by address that states are told apart.
pub struct State<C: 'static> {
    entry: Option<Action<C>>,
    run: Option<fn(&mut Smf<C>) -> Flow>,
    exit: Option<Action<C>>,
    parent: Option<&'static State<C>>,
    initial: Option<&'static State<C>>,
}

impl<C: 'static> State<C> {
    /// A state that does nothing, at the top level.
    pub const fn new() -> Self {
        Self {
            entry: None,
            run: None,
            exit: None,
            parent: None,
            initial: None,
        }
    }

    pub const fn entry(mut self, action: Action<C>) -> Self {
        self.entry = Some(action);
        self
    }

    pub const fn run(mut self, action: fn(&mut Smf<C>) -> Flow) -> Self {
        self.run = Some(action);
        self
    }

    pub const fn exit(mut self, action: Action<C>) -> Self {
        self.exit = Some(action);
        self
    }

    /// Makes this a child of `parent`.
    pub const fn parent(mut self, parent: &'static State<C>) -> Self {
        self.parent = Some(parent);
        self
    }

    /// Going to this state really goes on to `child`, which is one of its descendants.
    pub const fn initial(mut self, child: &'static State<C>) -> Self {
        self.initial = Some(child);
        self
    }

    pub const fn parent_state(&self) -> Option<&'static State<C>> {
        self.parent
    }
}

impl<C: 'static> Default for State<C> {
    fn default() -> Self {
        Self::new()
    }
}

type StateRef<C> = &'static State<C>;

fn same<C>(a: Option<StateRef<C>>, b: Option<StateRef<C>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => core::ptr::eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

/// True if `state` is `ancestor`, or inside it.
fn is_within<C>(state: StateRef<C>, ancestor: StateRef<C>) -> bool {
    let mut cursor = Some(state);
    while let Some(at) = cursor {
        if core::ptr::eq(at, ancestor) {
            return true;
        }
        cursor = at.parent;
    }
    false
}

/// The ancestor of `state`, or `state`, whose parent is `parent`.
fn child_of<C>(state: StateRef<C>, parent: Option<StateRef<C>>) -> Option<StateRef<C>> {
    let mut cursor = Some(state);
    while let Some(at) = cursor {
        if same(at.parent, parent) {
            return Some(at);
        }
        cursor = at.parent;
    }
    None
}

/// The nearest state both are inside of.
fn common_ancestor<C>(a: StateRef<C>, b: StateRef<C>) -> Option<StateRef<C>> {
    let mut cursor = a.parent;
    while let Some(at) = cursor {
        if is_within(b, at) {
            return Some(at);
        }
        cursor = at.parent;
    }
    None
}

fn innermost<C>(mut state: StateRef<C>) -> StateRef<C> {
    while let Some(child) = state.initial {
        state = child;
    }
    state
}

/// A running machine, and `data`, which its actions get at through it.
pub struct Smf<C: 'static> {
    pub data: C,
    current: Option<StateRef<C>>,
    previous: Option<StateRef<C>>,
    /// Whose action is running, which a change of state is relative to.
    executing: Option<StateRef<C>>,
    terminated: Option<i32>,
    in_exit: bool,
    handled: bool,
    /// Changes of state since the machine began, so that a chain can see one's overtaken it.
    changes: u32,
    refused: u32,
}

impl<C: 'static> Smf<C> {
    /// A machine in no state yet. Start it with [`Smf::set_initial`].
    pub const fn new(data: C) -> Self {
        Self {
            data,
            current: None,
            previous: None,
            executing: None,
            terminated: None,
            in_exit: false,
            handled: false,
            changes: 0,
            refused: 0,
        }
    }

    /// The innermost state the machine is in.
    pub fn current(&self) -> Option<StateRef<C>> {
        self.current
    }

    /// The innermost state it was in before the last change.
    pub fn previous(&self) -> Option<StateRef<C>> {
        self.previous
    }

    /// The state whose action is running.
    pub fn executing(&self) -> Option<StateRef<C>> {
        self.executing
    }

    /// True if it's in `state`, or one of its descendants.
    pub fn is_in(&self, state: StateRef<C>) -> bool {
        self.current.is_some_and(|current| is_within(current, state))
    }

    /// How many changes of state have been ignored for being asked for from an exit action.
    pub fn refused_changes(&self) -> u32 {
        self.refused
    }

    /// The value it terminated with, if it has.
    pub fn terminated(&self) -> Option<i32> {
        self.terminated
    }

    /// Starts the machine, or starts it over from scratch: nothing's exited.
    pub fn set_initial(&mut self, state: StateRef<C>) {
        let target = innermost(state);
        self.current = Some(target);
        self.previous = None;
        self.terminated = None;
        self.in_exit = false;
        self.handled = false;
        self.enter_down_to(target, None);
        self.executing = self.current;
    }

    /// Runs entry actions from the child of `above` down to `target`, the target's last. Stops early
    /// for a terminate, or if an action has changed state, as then this isn't where it's going.
    fn enter_down_to(&mut self, target: StateRef<C>, above: Option<StateRef<C>>) {
        if above.is_some_and(|above| core::ptr::eq(above, target)) {
            return;
        }
        let changes = self.changes;
        let mut cursor = child_of(target, above);
        while let Some(state) = cursor {
            self.executing = Some(state);
            if let Some(entry) = state.entry {
                entry(self);
                if self.terminated.is_some() || self.changes != changes {
                    return;
                }
            }
            if core::ptr::eq(state, target) {
                return;
            }
            cursor = child_of(target, Some(state));
        }
    }

    /// Changes state, from within an action, or from outside one. See the module's description.
    pub fn set_state(&mut self, new_state: StateRef<C>) {
        if self.in_exit {
            self.refused += 1;
            return;
        }
        self.changes = self.changes.wrapping_add(1);
        let was_executing = self.executing;
        let Some(executing) = self.executing.or(self.current) else {
            // Before the machine has started there's nothing to leave.
            self.set_initial(new_state);
            return;
        };
        let myself = core::ptr::eq(executing, new_state);
        let topmost = if !myself && same(executing.parent, new_state.parent) {
            executing.parent
        } else if is_within(executing, new_state) {
            Some(new_state)
        } else if is_within(new_state, executing) {
            Some(executing)
        } else {
            common_ancestor(executing, new_state)
        };

        self.in_exit = true;
        let mut cursor = self.current;
        while let Some(state) = cursor {
            if same(Some(state), topmost) {
                break;
            }
            if let Some(exit) = state.exit {
                self.executing = Some(state);
                exit(self);
                if self.terminated.is_some() {
                    return;
                }
            }
            cursor = state.parent;
        }
        if myself && let Some(exit) = new_state.exit {
            self.executing = Some(new_state);
            exit(self);
            if self.terminated.is_some() {
                return;
            }
        }
        self.in_exit = false;
        self.executing = was_executing;

        let target = innermost(new_state);
        self.previous = self.current;
        self.current = Some(target);
        let changes = self.changes;
        if myself && let Some(entry) = new_state.entry {
            self.executing = Some(new_state);
            entry(self);
            if self.terminated.is_some() || self.changes != changes {
                return;
            }
        }
        self.enter_down_to(target, topmost);
        if self.terminated.is_none() {
            self.executing = self.current;
        }
    }

    /// Stops the machine, as soon as the action calling this has returned. `run_state` returns
    /// `value` from now on.
    pub fn set_terminate(&mut self, value: i32) {
        self.terminated = Some(value);
    }

    /// Runs the current state, as far up its parents as it goes. Returns the value it terminated
    /// with, if it has, or else zero.
    pub fn run_state(&mut self) -> i32 {
        if let Some(value) = self.terminated {
            return value;
        }
        let Some(start) = self.current else {
            return 0;
        };
        let changes = self.changes;
        self.handled = false;
        let mut cursor = Some(start);
        while let Some(state) = cursor {
            self.executing = Some(state);
            if let Some(run) = state.run {
                let flow = run(self);
                if let Some(value) = self.terminated {
                    return value;
                }
                if flow == Flow::Handled || self.changes != changes {
                    break;
                }
            }
            cursor = state.parent;
        }
        self.executing = self.current;
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::boxed::Box;
    use std::vec;
    use std::vec::Vec;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Step {
        Entry(usize),
        Run(usize),
        Exit(usize),
    }
    use Step::{Entry, Exit, Run};

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Script {
        Propagate,
        Handled,
        Go(usize),
        GoThenHandled(usize),
        Terminate(i32),
    }

    /// A machine's context here: what its actions did, and what the next run action is to do. An
    /// action doesn't know which state it's for, so it looks at `executing`, which tests that too.
    struct Log {
        states: Vec<StateRef<Log>>,
        steps: Vec<Step>,
        scripts: Vec<Script>,
        /// When set, this entry or exit action changes state or terminates. By state.
        entry_goes: Vec<Option<usize>>,
        exit_goes: Vec<Option<usize>>,
        entry_terminates: Option<usize>,
        exit_terminates: Option<usize>,
    }

    fn who(sm: &Smf<Log>) -> usize {
        let at = sm.executing().expect("an action is running");
        sm.data.states.iter().position(|s| core::ptr::eq(*s, at)).unwrap()
    }

    fn entry(sm: &mut Smf<Log>) {
        let me = who(sm);
        sm.data.steps.push(Entry(me));
        if sm.data.entry_terminates == Some(me) {
            sm.set_terminate(99);
        }
        if let Some(to) = sm.data.entry_goes[me].take() {
            sm.set_state(sm.data.states[to]);
        }
    }

    fn exit(sm: &mut Smf<Log>) {
        let me = who(sm);
        sm.data.steps.push(Exit(me));
        if sm.data.exit_terminates == Some(me) {
            sm.set_terminate(98);
        }
        if let Some(to) = sm.data.exit_goes[me].take() {
            sm.set_state(sm.data.states[to]);
        }
    }

    fn run(sm: &mut Smf<Log>) -> Flow {
        let me = who(sm);
        sm.data.steps.push(Run(me));
        let script = if sm.data.scripts.is_empty() {
            Script::Propagate
        } else {
            sm.data.scripts.remove(0)
        };
        match script {
            Script::Propagate => Flow::Propagate,
            Script::Handled => Flow::Handled,
            Script::Go(to) => {
                sm.set_state(sm.data.states[to]);
                Flow::Propagate
            }
            Script::GoThenHandled(to) => {
                sm.set_state(sm.data.states[to]);
                Flow::Handled
            }
            Script::Terminate(value) => {
                sm.set_terminate(value);
                Flow::Propagate
            }
        }
    }

    /// Makes states, each named by its parent's index, which has to come before it. Leaked, as this
    /// is a test, and states want to be 'static.
    fn build(shape: &[Option<usize>]) -> Smf<Log> {
        let mut states: Vec<StateRef<Log>> = Vec::new();
        for parent in shape {
            let mut state = State::new().entry(entry).run(run).exit(exit);
            if let Some(parent) = parent {
                state = state.parent(states[*parent]);
            }
            states.push(Box::leak(Box::new(state)));
        }
        Smf::new(Log {
            states,
            steps: Vec::new(),
            scripts: Vec::new(),
            entry_goes: vec![None; shape.len()],
            exit_goes: vec![None; shape.len()],
            entry_terminates: None,
            exit_terminates: None,
        })
    }

    fn take(sm: &mut Smf<Log>) -> Vec<Step> {
        core::mem::take(&mut sm.data.steps)
    }

    #[test]
    fn a_flat_machine_goes_entry_run_exit_entry() {
        let mut sm = build(&[None, None]);
        let (a, b) = (sm.data.states[0], sm.data.states[1]);
        sm.set_initial(a);
        assert_eq!(take(&mut sm), [Entry(0)]);
        assert_eq!(sm.run_state(), 0);
        assert_eq!(take(&mut sm), [Run(0)]);
        sm.data.scripts.push(Script::Go(1));
        assert_eq!(sm.run_state(), 0);
        assert_eq!(take(&mut sm), [Run(0), Exit(0), Entry(1)]);
        assert!(core::ptr::eq(sm.current().unwrap(), b));
        assert!(core::ptr::eq(sm.previous().unwrap(), a));
        assert_eq!(sm.run_state(), 0);
        assert_eq!(take(&mut sm), [Run(1)]);
    }

    #[test]
    fn a_state_going_to_itself_exits_and_reenters() {
        let mut sm = build(&[None]);
        sm.set_initial(sm.data.states[0]);
        take(&mut sm);
        sm.data.scripts.push(Script::Go(0));
        sm.run_state();
        assert_eq!(take(&mut sm), [Run(0), Exit(0), Entry(0)]);
    }

    #[test]
    fn terminating_stops_everything_and_keeps_saying_so() {
        let mut sm = build(&[None, Some(0)]);
        sm.set_initial(sm.data.states[1]);
        take(&mut sm);
        sm.data.scripts.push(Script::Terminate(7));
        assert_eq!(sm.run_state(), 7);
        // Not the parent's run.
        assert_eq!(take(&mut sm), [Run(1)]);
        assert_eq!(sm.run_state(), 7);
        assert_eq!(sm.terminated(), Some(7));
        assert_eq!(take(&mut sm), []);
    }

    /// The tree used by the tests of hierarchy, as Zephyr's documentation draws it:
    ///
    /// ```text
    /// 0 ── 1 ── 2
    ///  │    └── 3
    ///  └── 4 ── 5
    /// 6
    /// ```
    const TREE: &[Option<usize>] = &[None, Some(0), Some(1), Some(1), Some(0), Some(4), None];

    fn at(state: usize) -> Smf<Log> {
        let mut sm = build(TREE);
        sm.set_initial(sm.data.states[state]);
        sm
    }

    #[test]
    fn starting_enters_from_the_outside_in() {
        let mut sm = at(2);
        assert_eq!(take(&mut sm), [Entry(0), Entry(1), Entry(2)]);
    }

    #[test]
    fn running_goes_from_the_inside_out_until_handled() {
        let mut sm = at(2);
        take(&mut sm);
        sm.run_state();
        assert_eq!(take(&mut sm), [Run(2), Run(1), Run(0)]);
        sm.data.scripts.extend([Script::Propagate, Script::Handled]);
        sm.run_state();
        assert_eq!(take(&mut sm), [Run(2), Run(1)]);
        sm.data.scripts.push(Script::Handled);
        sm.run_state();
        assert_eq!(take(&mut sm), [Run(2)]);
    }

    #[test]
    fn a_change_stops_the_parents_running() {
        let mut sm = at(2);
        take(&mut sm);
        sm.data.scripts.push(Script::Go(3));
        sm.run_state();
        assert_eq!(take(&mut sm), [Run(2), Exit(2), Entry(3)]);
    }

    #[test]
    fn going_to_a_sibling_leaves_only_what_it_has_to() {
        let mut sm = at(2);
        take(&mut sm);
        sm.set_state(sm.data.states[3]);
        assert_eq!(take(&mut sm), [Exit(2), Entry(3)]);
    }

    #[test]
    fn going_to_a_cousin_goes_through_the_common_parent() {
        let mut sm = at(2);
        take(&mut sm);
        sm.set_state(sm.data.states[5]);
        assert_eq!(take(&mut sm), [Exit(2), Exit(1), Entry(4), Entry(5)]);
    }

    #[test]
    fn going_to_another_tree_leaves_everything() {
        let mut sm = at(2);
        take(&mut sm);
        sm.set_state(sm.data.states[6]);
        assert_eq!(take(&mut sm), [Exit(2), Exit(1), Exit(0), Entry(6)]);
    }

    #[test]
    fn going_to_a_parent_doesnt_reenter_it() {
        let mut sm = at(2);
        take(&mut sm);
        sm.set_state(sm.data.states[1]);
        assert_eq!(take(&mut sm), [Exit(2)]);
        assert!(core::ptr::eq(sm.current().unwrap(), sm.data.states[1]));
    }

    #[test]
    fn going_to_a_child_doesnt_reenter_the_parent() {
        let mut sm = at(1);
        take(&mut sm);
        sm.set_state(sm.data.states[2]);
        assert_eq!(take(&mut sm), [Entry(2)]);
    }

    #[test]
    fn a_parents_run_action_changes_state_from_where_it_is() {
        let mut sm = at(2);
        take(&mut sm);
        // State 1's run, a level up, goes to its own child 3: it stays in 1, and 2 is left.
        sm.data.scripts.extend([Script::Propagate, Script::Go(3)]);
        sm.run_state();
        assert_eq!(take(&mut sm), [Run(2), Run(1), Exit(2), Entry(3)]);
        // State 1 going to itself, from a child, leaves through it and comes back.
        sm.data.scripts.extend([Script::Propagate, Script::Go(1)]);
        sm.run_state();
        assert_eq!(take(&mut sm), [Run(3), Run(1), Exit(3), Exit(1), Entry(1)]);
        assert!(core::ptr::eq(sm.current().unwrap(), sm.data.states[1]));
    }

    #[test]
    fn a_change_from_an_exit_action_is_refused() {
        let mut sm = at(2);
        take(&mut sm);
        sm.data.exit_goes[2] = Some(6);
        sm.set_state(sm.data.states[3]);
        assert_eq!(take(&mut sm), [Exit(2), Entry(3)]);
        assert!(core::ptr::eq(sm.current().unwrap(), sm.data.states[3]));
        assert_eq!(sm.refused_changes(), 1);
    }

    #[test]
    fn a_change_from_an_entry_action_goes_ahead_and_stops_the_chain() {
        let mut sm = at(0);
        take(&mut sm);
        // Going 0 to 2, entering 1 sends it on to 4 instead.
        sm.data.entry_goes[1] = Some(4);
        sm.set_state(sm.data.states[2]);
        assert_eq!(take(&mut sm), [Entry(1), Exit(2), Exit(1), Entry(4)]);
        assert!(core::ptr::eq(sm.current().unwrap(), sm.data.states[4]));
    }

    #[test]
    fn terminating_from_an_entry_or_exit_action_stops_the_change() {
        let mut sm = at(2);
        take(&mut sm);
        sm.data.exit_terminates = Some(2);
        sm.set_state(sm.data.states[5]);
        assert_eq!(take(&mut sm), [Exit(2)]);
        assert_eq!(sm.run_state(), 98);

        let mut sm = at(2);
        take(&mut sm);
        sm.data.entry_terminates = Some(4);
        sm.set_state(sm.data.states[5]);
        assert_eq!(take(&mut sm), [Exit(2), Exit(1), Entry(4)]);
        assert_eq!(sm.run_state(), 99);
    }

    #[test]
    fn starting_over_clears_a_termination() {
        let mut sm = at(2);
        sm.set_terminate(1);
        assert_eq!(sm.run_state(), 1);
        take(&mut sm);
        sm.set_initial(sm.data.states[6]);
        assert_eq!(take(&mut sm), [Entry(6)]);
        assert_eq!(sm.run_state(), 0);
        assert!(sm.previous().is_none());
    }

    #[test]
    fn a_machine_not_started_does_nothing_until_it_is() {
        let mut sm = build(TREE);
        assert_eq!(sm.run_state(), 0);
        assert_eq!(take(&mut sm), []);
        sm.set_state(sm.data.states[1]);
        assert_eq!(take(&mut sm), [Entry(0), Entry(1)]);
    }

    // Initial transitions need statics, with their children able to name their parents and the other
    // way round, which is how they'd be written for real.
    mod nested {
        use super::*;
        pub static OUTER: State<Log> = State::new().entry(entry).run(run).exit(exit).initial(&MIDDLE);
        pub static MIDDLE: State<Log> = State::new()
            .entry(entry)
            .run(run)
            .exit(exit)
            .parent(&OUTER)
            .initial(&INNER);
        pub static INNER: State<Log> = State::new().entry(entry).run(run).exit(exit).parent(&MIDDLE);
        pub static OTHER_INNER: State<Log> = State::new().entry(entry).run(run).exit(exit).parent(&MIDDLE);
        pub static ELSEWHERE: State<Log> = State::new().entry(entry).run(run).exit(exit);

        pub fn machine() -> Smf<Log> {
            Smf::new(Log {
                states: vec![&OUTER, &MIDDLE, &INNER, &OTHER_INNER, &ELSEWHERE],
                steps: Vec::new(),
                scripts: Vec::new(),
                entry_goes: vec![None; 5],
                exit_goes: vec![None; 5],
                entry_terminates: None,
                exit_terminates: None,
            })
        }
    }

    #[test]
    fn starting_at_a_state_with_an_initial_child_goes_on_down() {
        let mut sm = nested::machine();
        sm.set_initial(&nested::OUTER);
        assert_eq!(take(&mut sm), [Entry(0), Entry(1), Entry(2)]);
        assert!(core::ptr::eq(sm.current().unwrap(), &nested::INNER));
    }

    #[test]
    fn going_to_a_state_with_an_initial_child_goes_on_down() {
        let mut sm = nested::machine();
        sm.set_initial(&nested::ELSEWHERE);
        take(&mut sm);
        sm.set_state(&nested::OUTER);
        assert_eq!(take(&mut sm), [Exit(4), Entry(0), Entry(1), Entry(2)]);
        // To its own parent, which then says where to go next. The parent isn't re-entered.
        sm.set_state(&nested::OTHER_INNER);
        assert_eq!(take(&mut sm), [Exit(2), Entry(3)]);
        sm.set_state(&nested::MIDDLE);
        assert_eq!(take(&mut sm), [Exit(3), Entry(2)]);
    }

    #[test]
    fn a_parent_going_to_itself_comes_back_through_its_initial_child() {
        let mut sm = nested::machine();
        sm.set_initial(&nested::OUTER);
        take(&mut sm);
        sm.data.scripts.extend([Script::Propagate, Script::GoThenHandled(1)]);
        sm.run_state();
        assert_eq!(take(&mut sm), [Run(2), Run(1), Exit(2), Exit(1), Entry(1), Entry(2)]);
    }

    /// What should happen, worked out a different way from the code: by comparing whole paths from
    /// the root, rather than walking links. `parents` gives each state's parent.
    struct Model {
        parents: Vec<Option<usize>>,
        current: usize,
    }

    impl Model {
        fn path(&self, state: usize) -> Vec<usize> {
            let mut path = vec![state];
            while let Some(parent) = self.parents[*path.last().unwrap()] {
                path.push(parent);
            }
            path.reverse();
            path
        }

        /// Changing state from an action of `from`.
        fn change(&mut self, from: usize, to: usize, out: &mut Vec<Step>) {
            let (from_path, to_path, current_path) = (self.path(from), self.path(to), self.path(self.current));
            // How many outer levels stay put.
            let shared = from_path.iter().zip(&to_path).take_while(|(a, b)| a == b).count();
            let keep = if from == to { from_path.len() } else { shared };
            for state in current_path[keep.min(current_path.len())..].iter().rev() {
                out.push(Exit(*state));
            }
            if from == to {
                out.push(Exit(to));
                out.push(Entry(to));
            }
            for state in &to_path[keep.min(to_path.len())..] {
                out.push(Entry(*state));
            }
            self.current = to;
        }
    }

    #[test]
    fn matches_a_model_over_random_trees_and_scripts() {
        for seed in 0..200 {
            let mut rng = Rng::new(seed);
            let count = 2 + rng.below(9) as usize;
            let mut parents: Vec<Option<usize>> = Vec::new();
            for i in 0..count {
                parents.push(if i == 0 || rng.below(4) == 0 {
                    None
                } else {
                    Some(rng.below(i as u64) as usize)
                });
            }
            let mut sm = build(&parents);
            let mut model = Model {
                parents,
                current: rng.below(count as u64) as usize,
            };
            sm.set_initial(sm.data.states[model.current]);
            let mut wanted: Vec<Step> = model.path(model.current).into_iter().map(Entry).collect();
            assert_eq!(take(&mut sm), wanted, "seed {}", seed);
            for _ in 0..200 {
                wanted.clear();
                // Each state on the way up has its own part to play.
                let path = model.path(model.current);
                let mut going = None;
                for state in path.iter().rev() {
                    wanted.push(Run(*state));
                    let script = match rng.below(5) {
                        0 => Script::Handled,
                        1 => Script::Go(rng.below(count as u64) as usize),
                        2 => Script::GoThenHandled(rng.below(count as u64) as usize),
                        _ => Script::Propagate,
                    };
                    sm.data.scripts.push(script);
                    match script {
                        Script::Handled => break,
                        Script::Go(to) | Script::GoThenHandled(to) => {
                            going = Some((*state, to));
                            break;
                        }
                        _ => {}
                    }
                }
                if let Some((from, to)) = going {
                    model.change(from, to, &mut wanted);
                }
                assert_eq!(sm.run_state(), 0);
                assert_eq!(take(&mut sm), wanted, "seed {}", seed);
                assert!(sm.data.scripts.is_empty());
                assert!(core::ptr::eq(sm.current().unwrap(), sm.data.states[model.current]));
            }
        }
    }
}

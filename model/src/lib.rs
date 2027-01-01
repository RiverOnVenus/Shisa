//! Bounded model of the policy core's launch, ticket, instance, autostart,
//! lock, window, and policy-reload rules.
//!
//! This model mirrors the rules in docs/invariants.md, not the Rust `State`
//! implementation. It explores every interleaving of the actions below up to
//! `MAX_STEPS` and looks for a state that breaks a documented postcondition.
//! Scope, assumptions, and the invariant mapping live in
//! docs/model-checking.md.

use stateright::*;

pub mod grace_unlock;

pub const USERS: usize = 2;
pub const APPS: usize = 2;
pub const PROCS: usize = 6;
pub const MAX_NOW: u8 = 4;
pub const MAX_STEPS: u8 = 6;
/// One model tick. The refinement maps it to this many real seconds.
pub const TICK_SECS: u64 = 15;
pub const PROMPT_TIMEOUT: u8 = 1;
/// App 0 has a positive grace period, app 1 has zero grace.
pub const GRACE: [u8; APPS] = [2, 0];
/// User 0 clears tickets on a screen lock, user 1 keeps them.
pub const CLEAR_ON_LOCK: [bool; USERS] = [true, false];
/// Only app 0 is allowed to start through its systemd unit.
pub const AUTOSTART: [bool; APPS] = [true, false];
/// The autostart exemption ends at 30 seconds, two model ticks.
pub const AUTOSTART_WINDOW: u8 = 2;
/// User 1 has no recorded session start, so it never gets the exemption.
pub const SESSION_START: [Option<u8>; USERS] = [Some(0), None];
/// The user each process belongs to.
pub const PROC_UID: [usize; PROCS] = [0, 0, 0, 1, 0, 1];
/// The process's parent. `None` means the parent is PID 1.
pub const PARENT: [Option<usize>; PROCS] = [None, Some(0), Some(1), None, None, None];
/// Two identities that share a PID. The second starts after the first exits.
pub const REUSED: [(usize, usize); 2] = [(0, 4), (3, 5)];
/// The processes alive at the initial state. The reused identities are not.
pub const INITIAL_ALIVE: u8 = 0b00_1111;
/// The numeric PID of each process identity. Reused identities share one.
pub const PROC_PIDS: [i32; PROCS] = [100, 101, 102, 200, 100, 200];

/// The PID and start time of a model process. The refinement uses these for
/// the real process table.
pub fn proc_identity(proc: usize) -> (i32, u64) {
    (
        PROC_PIDS[proc],
        PROC_PIDS[proc] as u64 * 7 + proc as u64 * 1000,
    )
}

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq)]
pub struct Ticket {
    pub expires: u8,
    pub one_shot: bool,
}

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq)]
pub struct Pending {
    pub user: usize,
    pub app: usize,
    pub proc: usize,
    pub user_gen: u8,
    pub app_gen: u8,
}

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq)]
pub enum Action {
    Launch {
        user: usize,
        app: usize,
        proc: usize,
        /// The autostart unit whose cgroup the caller matches, if any.
        unit: Option<usize>,
    },
    Unlock {
        user: usize,
        app: usize,
    },
    Resolve {
        user: usize,
        app: usize,
        allow: bool,
    },
    LockAll {
        user: usize,
    },
    LockApp {
        user: usize,
        app: usize,
    },
    ScreenLock {
        user: usize,
    },
    Hide {
        user: usize,
        app: usize,
    },
    Unhide {
        user: usize,
        app: usize,
    },
    SetApp {
        user: usize,
        app: usize,
        present: bool,
    },
    SetUser {
        user: usize,
        present: bool,
    },
    Exit {
        proc: usize,
    },
    Reuse {
        old: usize,
        new: usize,
    },
    Prune,
    Advance,
}

#[derive(Clone, Debug, Hash, Eq, PartialEq)]
pub struct State {
    pub now: u8,
    pub steps: u8,
    pub tickets: [[Option<Ticket>; APPS]; USERS],
    pub windows: [u8; USERS],
    pub user_gen: [u8; USERS],
    pub app_gen: [[u8; APPS]; USERS],
    pub pending: Option<Pending>,
    /// Which process identities are alive.
    pub alive: u8,
    /// Instances per user and app, as a bitmask over process identities.
    pub instances: [[u8; APPS]; USERS],
    /// Whether each app is in the policy for its user.
    pub present: [[bool; APPS]; USERS],
    /// Whether each user has a policy at all.
    pub users_present: [bool; USERS],
    pub violation: Option<&'static str>,
}

impl State {
    pub fn initial() -> Self {
        Self {
            now: 0,
            steps: 0,
            tickets: [[None; APPS]; USERS],
            windows: [0; USERS],
            user_gen: [0; USERS],
            app_gen: [[0; APPS]; USERS],
            pending: None,
            alive: INITIAL_ALIVE,
            instances: [[0; APPS]; USERS],
            present: [[true; APPS]; USERS],
            users_present: [true; USERS],
            violation: None,
        }
    }

    fn grant_for_later(&mut self, user: usize, app: usize) {
        let (expires, one_shot) = if GRACE[app] == 0 {
            (self.now + PROMPT_TIMEOUT, true)
        } else {
            (self.now + GRACE[app], false)
        };
        self.tickets[user][app] = Some(Ticket { expires, one_shot });
    }

    pub fn window(&self, user: usize, app: usize) -> bool {
        self.windows[user] & (1 << app) != 0
    }

    fn set_window(&mut self, user: usize, app: usize) {
        self.windows[user] |= 1 << app;
    }

    fn clear_window(&mut self, user: usize, app: usize) {
        self.windows[user] &= !(1 << app);
    }

    pub fn alive(&self, proc: usize) -> bool {
        self.alive & (1 << proc) != 0
    }

    pub fn is_present(&self, user: usize, app: usize) -> bool {
        self.users_present[user] && self.present[user][app]
    }

    /// The caller followed by its live ancestors, nearest first. A dead
    /// ancestor ends the chain, as `/proc` does.
    pub fn chain(&self, proc: usize) -> Vec<usize> {
        let mut chain = Vec::new();
        let mut current = Some(proc);
        while let Some(proc) = current {
            if !self.alive(proc) {
                break;
            }
            chain.push(proc);
            current = PARENT[proc];
        }
        chain
    }

    fn has_live_instance(&self, user: usize, app: usize, proc: usize) -> bool {
        self.chain(proc)
            .into_iter()
            .any(|proc| self.instances[user][app] & (1 << proc) != 0)
    }

    fn retain_alive_instances(&mut self, user: usize, app: usize) {
        self.instances[user][app] &= self.alive;
    }

    fn remember_instance(&mut self, user: usize, app: usize, proc: usize) {
        if self.alive(proc) {
            self.instances[user][app] |= 1 << proc;
        }
    }

    fn autostart_allows(&self, user: usize, app: usize, unit: Option<usize>) -> bool {
        self.is_present(user, app)
            && AUTOSTART[app]
            && SESSION_START[user]
                .is_some_and(|start| self.now.saturating_sub(start) < AUTOSTART_WINDOW)
            && unit == Some(app)
    }

    /// A user without a policy clears on a screen lock, because the check for
    /// `clear_on_screen_lock = false` needs a policy entry.
    fn clears_on_lock(&self, user: usize) -> bool {
        !self.users_present[user] || CLEAR_ON_LOCK[user]
    }

    fn clear_user_state(&mut self, user: usize) {
        self.tickets[user] = [None; APPS];
        self.instances[user] = [0; APPS];
        self.windows[user] = 0;
    }

    fn clear_app_state(&mut self, user: usize, app: usize) {
        self.tickets[user][app] = None;
        self.instances[user][app] = 0;
        self.clear_window(user, app);
    }
}

pub struct PolicyModel;

impl Model for PolicyModel {
    type State = State;
    type Action = Action;

    fn init_states(&self) -> Vec<Self::State> {
        vec![State::initial()]
    }

    fn actions(&self, state: &Self::State, actions: &mut Vec<Self::Action>) {
        if state.steps >= MAX_STEPS || state.violation.is_some() {
            return;
        }
        for user in 0..USERS {
            for app in 0..APPS {
                if state.pending.is_none() {
                    for proc in 0..PROCS {
                        if !state.alive(proc) || PROC_UID[proc] != user {
                            continue;
                        }
                        // Every present app gets a matching and a mismatched
                        // unit, even when its autostart flag is off. That is
                        // how the flag and the session window are exercised:
                        // removing either check has to change the decision.
                        let units: &[Option<usize>] = if state.is_present(user, app) {
                            &[None, Some(app), Some((app + 1) % APPS)]
                        } else {
                            &[None]
                        };
                        for &unit in units {
                            actions.push(Action::Launch {
                                user,
                                app,
                                proc,
                                unit,
                            });
                        }
                    }
                }
                actions.push(Action::Unlock { user, app });
                actions.push(Action::LockApp { user, app });
                actions.push(Action::Hide { user, app });
                actions.push(Action::Unhide { user, app });
                actions.push(Action::SetApp {
                    user,
                    app,
                    present: !state.present[user][app],
                });
            }
            actions.push(Action::LockAll { user });
            actions.push(Action::ScreenLock { user });
            actions.push(Action::SetUser {
                user,
                present: !state.users_present[user],
            });
        }
        if let Some(pending) = state.pending {
            actions.push(Action::Resolve {
                user: pending.user,
                app: pending.app,
                allow: true,
            });
            actions.push(Action::Resolve {
                user: pending.user,
                app: pending.app,
                allow: false,
            });
        }
        for proc in 0..PROCS {
            if state.alive(proc) {
                actions.push(Action::Exit { proc });
            }
        }
        // A PID is reused only after its whole process subtree is gone. The
        // model does not track reparenting, so a live child of the old
        // identity would make its chain disagree with the real one.
        if state.pending.is_none() {
            for &(old, new) in &REUSED {
                if !state.alive(new) && !subtree_alive(state, old) {
                    actions.push(Action::Reuse { old, new });
                }
            }
        }
        actions.push(Action::Prune);
        if state.now < MAX_NOW {
            actions.push(Action::Advance);
        }
    }

    fn next_state(&self, last: &Self::State, action: Self::Action) -> Option<Self::State> {
        if last.steps >= MAX_STEPS || last.violation.is_some() {
            return None;
        }
        let mut next = last.clone();
        match action {
            Action::Launch {
                user,
                app,
                proc,
                unit,
            } => {
                if next.pending.is_some() || !next.alive(proc) || PROC_UID[proc] != user {
                    return None;
                }
                // The file of an app that left the policy is not covered, so
                // the real decision is Unprotected and changes nothing.
                if next.is_present(user, app) {
                    next.retain_alive_instances(user, app);
                    if next.has_live_instance(user, app, proc) {
                        // An instance launch is allowed, but WA-1 does not
                        // list it as a reason to allow the window. A lock can
                        // clear the window while the instance lives.
                    } else if next.tickets[user][app]
                        .is_some_and(|ticket| ticket.expires > next.now)
                    {
                        if next.tickets[user][app].is_some_and(|ticket| ticket.one_shot) {
                            next.tickets[user][app] = None;
                        }
                        next.remember_instance(user, app, proc);
                        next.set_window(user, app);
                    } else {
                        // The decision removes an expired ticket it found.
                        next.tickets[user][app] = None;
                        if next.autostart_allows(user, app, unit) {
                            next.remember_instance(user, app, proc);
                            next.set_window(user, app);
                        } else {
                            next.pending = Some(Pending {
                                user,
                                app,
                                proc,
                                user_gen: next.user_gen[user],
                                app_gen: next.app_gen[user][app],
                            });
                        }
                    }
                }
            }
            Action::Unlock { user, app } => {
                // `grant` needs the app in the policy. A removed app leaves
                // no ticket or window behind.
                if next.is_present(user, app) {
                    next.grant_for_later(user, app);
                    next.set_window(user, app);
                }
            }
            Action::Resolve { user, app, allow } => {
                let pending = next.pending?;
                if pending.user != user || pending.app != app {
                    return None;
                }
                if allow
                    && pending.user_gen == next.user_gen[user]
                    && pending.app_gen == next.app_gen[user][app]
                    && next.is_present(user, app)
                {
                    // A held exec is allowed directly. Only a positive grace
                    // period also leaves a ticket for the next launch.
                    if GRACE[app] > 0 {
                        next.grant_for_later(user, app);
                    }
                    next.set_window(user, app);
                    // The event loop registers the caller as an instance. A
                    // removed app gets no instance, even after an answer.
                    next.remember_instance(user, app, pending.proc);
                }
                next.pending = None;
            }
            Action::LockAll { user } => {
                next.user_gen[user] += 1;
                next.tickets[user] = [None; APPS];
                next.windows[user] = 0;
            }
            Action::LockApp { user, app } => {
                if next.is_present(user, app) {
                    next.app_gen[user][app] += 1;
                }
                next.tickets[user][app] = None;
                next.clear_window(user, app);
            }
            Action::ScreenLock { user } => {
                if next.clears_on_lock(user) {
                    next.user_gen[user] += 1;
                    next.tickets[user] = [None; APPS];
                    next.windows[user] = 0;
                }
            }
            Action::Hide { user, app } => {
                next.clear_window(user, app);
            }
            Action::Unhide { user, app } => {
                if next.is_present(user, app)
                    && next.tickets[user][app].is_some_and(|ticket| ticket.expires > next.now)
                {
                    next.set_window(user, app);
                }
            }
            Action::SetApp { user, app, present } => {
                if next.present[user][app] == present {
                    return None;
                }
                next.present[user][app] = present;
                if !present {
                    next.clear_app_state(user, app);
                }
            }
            Action::SetUser { user, present } => {
                if next.users_present[user] == present {
                    return None;
                }
                next.users_present[user] = present;
                if !present {
                    next.clear_user_state(user);
                }
            }
            Action::Exit { proc } => {
                if !next.alive(proc) {
                    return None;
                }
                next.alive &= !(1 << proc);
            }
            Action::Reuse { old, new } => {
                if next.alive(new) || subtree_alive(&next, old) {
                    return None;
                }
                next.alive &= !(1 << old);
                next.alive |= 1 << new;
            }
            Action::Prune => {
                for user in 0..USERS {
                    for app in 0..APPS {
                        if next.tickets[user][app].is_some_and(|ticket| ticket.expires <= next.now)
                        {
                            next.tickets[user][app] = None;
                        }
                        next.instances[user][app] &= next.alive;
                    }
                }
            }
            Action::Advance => {
                if next.now >= MAX_NOW {
                    return None;
                }
                next.now += 1;
            }
        }
        next.steps += 1;
        next.violation = check(last, action, &next);
        Some(next)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![Property::always(
            "no policy invariant violation",
            no_violation,
        )]
    }
}

fn no_violation(_: &PolicyModel, state: &State) -> bool {
    state.violation.is_none()
}

fn subtree_alive(state: &State, root: usize) -> bool {
    (0..PROCS).any(|proc| {
        if proc == root || !state.alive(proc) {
            return false;
        }
        let mut current = PARENT[proc];
        while let Some(parent) = current {
            if parent == root {
                return true;
            }
            current = PARENT[parent];
        }
        false
    })
}

/// Actions that only change launch state must leave process liveness and
/// policy presence alone.
fn liveness_and_presence_unchanged(before: &State, after: &State) -> Result<(), &'static str> {
    if after.alive != before.alive
        || after.present != before.present
        || after.users_present != before.users_present
    {
        return Err("an action changed process liveness or policy presence");
    }
    Ok(())
}

fn target_user(action: Action) -> Option<usize> {
    match action {
        Action::Launch { user, .. }
        | Action::Unlock { user, .. }
        | Action::Resolve { user, .. }
        | Action::LockAll { user }
        | Action::LockApp { user, .. }
        | Action::ScreenLock { user }
        | Action::Hide { user, .. }
        | Action::Unhide { user, .. }
        | Action::SetApp { user, .. }
        | Action::SetUser { user, .. } => Some(user),
        Action::Exit { .. } | Action::Reuse { .. } | Action::Prune | Action::Advance => None,
    }
}

fn check(before: &State, action: Action, after: &State) -> Option<&'static str> {
    // LK-9: generations never decrease.
    for user in 0..USERS {
        if after.user_gen[user] < before.user_gen[user] {
            return Some("LK-9 user generation decreased");
        }
        for app in 0..APPS {
            if after.app_gen[user][app] < before.app_gen[user][app] {
                return Some("LK-9 app generation decreased");
            }
        }
    }

    if let Some(user) = target_user(action) {
        let other = (user + 1) % USERS;
        if after.tickets[other] != before.tickets[other]
            || after.windows[other] != before.windows[other]
            || after.user_gen[other] != before.user_gen[other]
            || after.app_gen[other] != before.app_gen[other]
            || after.instances[other] != before.instances[other]
            || after.present[other] != before.present[other]
            || after.users_present[other] != before.users_present[other]
        {
            return Some("cross-user state changed");
        }
        if !matches!(action, Action::Launch { .. } | Action::Resolve { .. })
            && after.pending != before.pending
        {
            return Some("a non-auth action changed the pending request");
        }
    }

    match action {
        Action::Launch {
            user,
            app,
            proc,
            unit,
        } => {
            if !before.is_present(user, app) {
                if after.tickets != before.tickets
                    || after.windows != before.windows
                    || after.user_gen != before.user_gen
                    || after.app_gen != before.app_gen
                    || after.pending != before.pending
                    || after.alive != before.alive
                    || after.instances != before.instances
                    || after.present != before.present
                    || after.users_present != before.users_present
                {
                    return Some("an unprotected launch changed policy state");
                }
                return None;
            }
            let retained = {
                let mut instances = before.instances[user][app];
                instances &= before.alive;
                instances
            };
            let instance = before.has_live_instance(user, app, proc);
            let ticket = before.tickets[user][app].filter(|ticket| ticket.expires > before.now);
            let autostart = before.autostart_allows(user, app, unit);
            // WA-1 lists a ticket or autostart launch as reasons to allow the
            // window. An instance launch is not one of them, and Instance is
            // checked before Autostart.
            let allowed = !instance && (ticket.is_some() || autostart);
            let expected_windows = if allowed {
                before.windows[user] | (1 << app)
            } else {
                before.windows[user]
            };
            if after.windows[user] != expected_windows {
                return Some("a launch changed a window it did not allow");
            }
            if instance {
                if after.pending.is_some() {
                    return Some("an instance launch set a pending request");
                }
                if after.tickets[user][app] != before.tickets[user][app] {
                    return Some("an instance launch changed the ticket");
                }
                if after.instances[user][app] != retained {
                    return Some("an instance launch changed the instance set");
                }
            } else if let Some(ticket) = ticket {
                if !after.window(user, app) {
                    return Some("WA-1 a ticket launch did not allow the window");
                }
                if after.pending.is_some() {
                    return Some("a valid launch set a pending request");
                }
                if ticket.one_shot {
                    if after.tickets[user][app].is_some() {
                        return Some("TK-4 a one-shot ticket was not consumed");
                    }
                } else if after.tickets[user][app] != Some(ticket) {
                    return Some("TK-2 a positive ticket changed on use");
                }
                if after.instances[user][app] != retained | (1 << proc) {
                    return Some("IN-2 a ticket launch did not register the caller");
                }
            } else if autostart {
                if !after.window(user, app) {
                    return Some("AS-6 an autostart launched no window");
                }
                if after.pending.is_some() {
                    return Some("an autostart launch set a pending request");
                }
                if after.tickets[user][app].is_some() {
                    return Some("AS-6 an autostart launch left a ticket");
                }
                if after.instances[user][app] != retained | (1 << proc) {
                    return Some("AS-6 an autostart launch did not register the caller");
                }
            } else {
                let recorded = Pending {
                    user,
                    app,
                    proc,
                    user_gen: before.user_gen[user],
                    app_gen: before.app_gen[user][app],
                };
                if after.pending != Some(recorded) {
                    return Some("LG-8 a launch did not record the generations");
                }
                if after.window(user, app) != before.window(user, app) {
                    return Some("a launch without a ticket changed the window");
                }
                if after.tickets[user][app].is_some() {
                    return Some("TK-3 an expired ticket survived the launch");
                }
                if after.instances[user][app] != retained {
                    return Some("a refused launch changed the instance set");
                }
            }
            for other_app in 0..APPS {
                if other_app == app {
                    continue;
                }
                if after.tickets[user][other_app] != before.tickets[user][other_app]
                    || after.instances[user][other_app] != before.instances[user][other_app]
                {
                    return Some("a launch changed another app");
                }
            }
            if after.alive != before.alive
                || after.present != before.present
                || after.users_present != before.users_present
                || after.user_gen != before.user_gen
                || after.app_gen != before.app_gen
            {
                return Some("a launch changed unrelated policy state");
            }
        }
        Action::Unlock { user, app } => {
            if !before.is_present(user, app) {
                if after.tickets != before.tickets
                    || after.windows != before.windows
                    || after.instances != before.instances
                    || after.user_gen != before.user_gen
                    || after.app_gen != before.app_gen
                    || after.pending != before.pending
                    || after.alive != before.alive
                    || after.present != before.present
                    || after.users_present != before.users_present
                {
                    return Some("an unlock changed state for a removed app");
                }
                return None;
            }
            let expected = if GRACE[app] == 0 {
                Ticket {
                    expires: before.now + PROMPT_TIMEOUT,
                    one_shot: true,
                }
            } else {
                Ticket {
                    expires: before.now + GRACE[app],
                    one_shot: false,
                }
            };
            if after.tickets[user][app] != Some(expected) {
                return Some("TK-1 an unlock ticket mismatch");
            }
            if !after.window(user, app) {
                return Some("WA-1 an unlock did not allow the window");
            }
            if after.instances != before.instances {
                return Some("an unlock changed the instance set");
            }
            for other_app in 0..APPS {
                if other_app == app {
                    continue;
                }
                if after.tickets[user][other_app] != before.tickets[user][other_app]
                    || after.window(user, other_app) != before.window(user, other_app)
                {
                    return Some("an unlock changed another app");
                }
            }
            if let Err(violation) = liveness_and_presence_unchanged(before, after) {
                return Some(violation);
            }
        }
        Action::Resolve { user, app, allow } => {
            let pending = before.pending.expect("resolve requires a pending request");
            let matches = pending.user_gen == before.user_gen[user]
                && pending.app_gen == before.app_gen[user][app];
            if allow && matches && before.is_present(user, app) {
                if GRACE[app] == 0 {
                    if !after.window(user, app) {
                        return Some("TK-5 a held exec did not allow the window");
                    }
                    if after.tickets[user][app] != before.tickets[user][app] {
                        return Some("TK-5 a held exec changed the ticket");
                    }
                } else {
                    let expected = Ticket {
                        expires: before.now + GRACE[app],
                        one_shot: false,
                    };
                    if after.tickets[user][app] != Some(expected) {
                        return Some("TK-2 a held exec ticket mismatch");
                    }
                    if !after.window(user, app) {
                        return Some("TK-2 a held exec did not allow the window");
                    }
                }
                let registered = {
                    let mut instances = before.instances[user][app];
                    if before.alive(pending.proc) {
                        instances |= 1 << pending.proc;
                    }
                    instances
                };
                if after.instances[user][app] != registered {
                    return Some("IN-2 a held exec did not register the caller");
                }
            } else {
                if after.tickets != before.tickets
                    || after.windows != before.windows
                    || after.instances != before.instances
                {
                    return Some("LK-5 a stale or denied pending request granted");
                }
            }
            for other_app in 0..APPS {
                if other_app == app {
                    continue;
                }
                if after.tickets[user][other_app] != before.tickets[user][other_app]
                    || after.window(user, other_app) != before.window(user, other_app)
                    || after.instances[user][other_app] != before.instances[user][other_app]
                {
                    return Some("a resolve changed another app");
                }
            }
            if let Err(violation) = liveness_and_presence_unchanged(before, after) {
                return Some(violation);
            }
            if after.pending.is_some() {
                return Some("LK-5 resolve did not clear the pending request");
            }
        }
        Action::LockAll { user } => {
            if after.user_gen[user] != before.user_gen[user] + 1 {
                return Some("LK-1 a global lock did not advance the generation");
            }
            if after.tickets[user].iter().any(Option::is_some) {
                return Some("LK-2 a global lock left a ticket");
            }
            if after.windows[user] != 0 {
                return Some("LK-2 a global lock left a window");
            }
            if after.app_gen[user] != before.app_gen[user] {
                return Some("LK-2 a global lock changed app generations");
            }
            if after.instances[user] != before.instances[user] {
                return Some("IN-3 a global lock ended an instance");
            }
            if let Err(violation) = liveness_and_presence_unchanged(before, after) {
                return Some(violation);
            }
        }
        Action::LockApp { user, app } => {
            if before.is_present(user, app)
                && after.app_gen[user][app] != before.app_gen[user][app] + 1
            {
                return Some("LK-3 an app lock did not advance the generation");
            }
            if !before.is_present(user, app)
                && after.app_gen[user][app] != before.app_gen[user][app]
            {
                return Some("LK-3 an app lock advanced a removed app generation");
            }
            if after.user_gen[user] != before.user_gen[user] {
                return Some("LK-3 an app lock changed the user generation");
            }
            if after.tickets[user][app].is_some() {
                return Some("LK-3 an app lock left the ticket");
            }
            if after.window(user, app) {
                return Some("LK-3 an app lock left the window");
            }
            if after.instances[user] != before.instances[user] {
                return Some("IN-3 an app lock ended an instance");
            }
            for other_app in 0..APPS {
                if other_app == app {
                    continue;
                }
                if after.tickets[user][other_app] != before.tickets[user][other_app]
                    || after.window(user, other_app) != before.window(user, other_app)
                    || after.app_gen[user][other_app] != before.app_gen[user][other_app]
                {
                    return Some("LK-3 an app lock changed another app");
                }
            }
            if let Err(violation) = liveness_and_presence_unchanged(before, after) {
                return Some(violation);
            }
        }
        Action::ScreenLock { user } => {
            if before.clears_on_lock(user) {
                if after.user_gen[user] != before.user_gen[user] + 1 {
                    return Some("LK-4 a clearing screen lock did not advance the generation");
                }
                if after.tickets[user].iter().any(Option::is_some) || after.windows[user] != 0 {
                    return Some("LK-4 a clearing screen lock left state");
                }
                if after.app_gen[user] != before.app_gen[user] {
                    return Some("LK-4 a clearing screen lock changed app generations");
                }
            } else if after.user_gen[user] != before.user_gen[user]
                || after.tickets[user] != before.tickets[user]
                || after.windows[user] != before.windows[user]
                || after.app_gen[user] != before.app_gen[user]
            {
                return Some("LK-4 a non-clearing screen lock changed launch state");
            }
            if after.instances[user] != before.instances[user] {
                return Some("IN-3 a screen lock ended an instance");
            }
            if let Err(violation) = liveness_and_presence_unchanged(before, after) {
                return Some(violation);
            }
        }
        Action::Hide { user, app } => {
            if after.window(user, app) {
                return Some("TK-8 hide left the window allowed");
            }
            if after.tickets[user][app] != before.tickets[user][app] {
                return Some("TK-8 hide changed the ticket");
            }
            if after.instances[user] != before.instances[user] {
                return Some("TK-8 hide changed the instances");
            }
            for other_app in 0..APPS {
                if other_app == app {
                    continue;
                }
                if after.tickets[user][other_app] != before.tickets[user][other_app]
                    || after.window(user, other_app) != before.window(user, other_app)
                {
                    return Some("TK-8 hide changed another app");
                }
            }
            if after.user_gen != before.user_gen || after.app_gen != before.app_gen {
                return Some("LK-7 hide changed a generation");
            }
            if let Err(violation) = liveness_and_presence_unchanged(before, after) {
                return Some(violation);
            }
        }
        Action::Unhide { user, app } => {
            let valid = before.is_present(user, app)
                && before.tickets[user][app].is_some_and(|ticket| ticket.expires > before.now);
            if valid && !after.window(user, app) {
                return Some("WA-3 unhide with a valid ticket did not allow the window");
            }
            if !valid && after.window(user, app) != before.window(user, app) {
                return Some("WA-3 unhide without a ticket changed the window");
            }
            if after.tickets[user][app] != before.tickets[user][app] {
                return Some("WA-3 unhide changed the ticket");
            }
            if after.instances[user] != before.instances[user] {
                return Some("WA-3 unhide changed the instances");
            }
            for other_app in 0..APPS {
                if other_app == app {
                    continue;
                }
                if after.tickets[user][other_app] != before.tickets[user][other_app]
                    || after.window(user, other_app) != before.window(user, other_app)
                {
                    return Some("WA-3 unhide changed another app");
                }
            }
            if after.user_gen != before.user_gen || after.app_gen != before.app_gen {
                return Some("WA-3 unhide changed a generation");
            }
            if let Err(violation) = liveness_and_presence_unchanged(before, after) {
                return Some(violation);
            }
        }
        Action::SetApp { user, app, present } => {
            if after.present[user][app] != present {
                return Some("PL-1 a policy reload did not set the app presence");
            }
            if after.users_present[user] != before.users_present[user] {
                return Some("PL-1 a policy reload changed the user presence");
            }
            if after.user_gen[user] != before.user_gen[user]
                || after.app_gen[user] != before.app_gen[user]
            {
                return Some("PL-2 a policy reload changed a generation");
            }
            if !present {
                if after.tickets[user][app].is_some()
                    || after.instances[user][app] != 0
                    || after.window(user, app)
                {
                    return Some("PL-1 a policy reload kept state of a removed app");
                }
            } else if after.tickets[user][app] != before.tickets[user][app]
                || after.instances[user][app] != before.instances[user][app]
                || after.window(user, app) != before.window(user, app)
            {
                return Some("PL-1 a policy reload restored state for an added app");
            }
            for other_app in 0..APPS {
                if other_app == app {
                    continue;
                }
                if after.present[user][other_app] != before.present[user][other_app]
                    || after.tickets[user][other_app] != before.tickets[user][other_app]
                    || after.window(user, other_app) != before.window(user, other_app)
                    || after.instances[user][other_app] != before.instances[user][other_app]
                {
                    return Some("PL-1 a policy reload changed another app");
                }
            }
            if after.alive != before.alive {
                return Some("PL-1 a policy reload changed process liveness");
            }
        }
        Action::SetUser { user, present } => {
            if after.users_present[user] != present {
                return Some("PL-3 a policy reload did not set the user presence");
            }
            if after.present[user] != before.present[user] {
                return Some("PL-3 a policy reload changed the app presence");
            }
            if after.user_gen[user] != before.user_gen[user]
                || after.app_gen[user] != before.app_gen[user]
            {
                return Some("PL-2 a policy reload changed a generation");
            }
            if !present {
                if after.tickets[user].iter().any(Option::is_some)
                    || after.windows[user] != 0
                    || after.instances[user].iter().any(|bits| *bits != 0)
                {
                    return Some("PL-3 a policy reload kept state of a removed user");
                }
            } else if after.tickets[user] != before.tickets[user]
                || after.windows[user] != before.windows[user]
                || after.instances[user] != before.instances[user]
            {
                return Some("PL-3 a policy reload restored state for an added user");
            }
            if after.alive != before.alive {
                return Some("PL-3 a policy reload changed process liveness");
            }
        }
        Action::Exit { proc } => {
            if after.alive & (1 << proc) != 0 {
                return Some("IN-1 an exit left the process alive");
            }
            if after.alive & !(1 << proc) != before.alive & !(1 << proc) {
                return Some("IN-1 an exit changed another process");
            }
            if after.instances != before.instances {
                return Some("IN-3 an exit removed an instance before prune");
            }
            if after.tickets != before.tickets
                || after.windows != before.windows
                || after.user_gen != before.user_gen
                || after.app_gen != before.app_gen
                || after.pending != before.pending
                || after.present != before.present
                || after.users_present != before.users_present
            {
                return Some("an exit changed policy state");
            }
        }
        Action::Reuse { old, new } => {
            if after.alive & (1 << new) == 0 {
                return Some("IN-1 a reused PID was not alive");
            }
            if after.alive & (1 << old) != 0 {
                return Some("IN-1 a reused PID revived the old process");
            }
            if after.alive & !((1 << old) | (1 << new)) != before.alive & !((1 << old) | (1 << new))
            {
                return Some("IN-1 a reuse changed another process");
            }
            if after.instances != before.instances {
                return Some("IN-3 a reuse removed an instance before prune");
            }
            if after.tickets != before.tickets
                || after.windows != before.windows
                || after.user_gen != before.user_gen
                || after.app_gen != before.app_gen
                || after.pending != before.pending
                || after.present != before.present
                || after.users_present != before.users_present
            {
                return Some("a reuse changed policy state");
            }
        }
        Action::Prune => {
            for user in 0..USERS {
                for app in 0..APPS {
                    let ticket = before.tickets[user][app];
                    if ticket.is_some_and(|ticket| ticket.expires <= before.now) {
                        if after.tickets[user][app].is_some() {
                            return Some("TK-9 prune kept an expired ticket");
                        }
                    } else if after.tickets[user][app] != ticket {
                        return Some("TK-9 prune changed a live ticket");
                    }
                    if after.instances[user][app] != before.instances[user][app] & before.alive {
                        return Some("IN-5 prune kept a dead instance");
                    }
                }
            }
            if after.windows != before.windows
                || after.user_gen != before.user_gen
                || after.app_gen != before.app_gen
                || after.pending != before.pending
                || after.alive != before.alive
                || after.present != before.present
                || after.users_present != before.users_present
            {
                return Some("TK-9 prune changed unrelated state");
            }
        }
        Action::Advance => {
            if after.now != before.now + 1 {
                return Some("the clock did not advance by one");
            }
            if after.tickets != before.tickets
                || after.windows != before.windows
                || after.user_gen != before.user_gen
                || after.app_gen != before.app_gen
                || after.pending != before.pending
                || after.alive != before.alive
                || after.instances != before.instances
                || after.present != before.present
                || after.users_present != before.users_present
            {
                return Some("advancing the clock changed policy state");
            }
        }
    }
    None
}

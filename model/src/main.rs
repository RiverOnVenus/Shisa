//! Bounded model of the policy core's ticket, lock, and window rules.
//!
//! This model mirrors the rules in docs/invariants.md, not the Rust `State`
//! implementation. It explores every interleaving of the actions below up to
//! `MAX_STEPS` and looks for a state that breaks a documented postcondition.
//! Scope, assumptions, and the invariant mapping live in
//! docs/model-checking.md.

use stateright::*;

const USERS: usize = 2;
const APPS: usize = 2;
const MAX_NOW: u8 = 4;
const MAX_STEPS: u8 = 6;
const PROMPT_TIMEOUT: u8 = 1;
/// App 0 has a positive grace period, app 1 has zero grace.
const GRACE: [u8; APPS] = [2, 0];
/// User 0 clears tickets on a screen lock, user 1 keeps them.
const CLEAR_ON_LOCK: [bool; USERS] = [true, false];

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq)]
struct Ticket {
    expires: u8,
    one_shot: bool,
}

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq)]
struct Pending {
    user: usize,
    app: usize,
    user_gen: u8,
    app_gen: u8,
}

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq)]
enum Action {
    Launch {
        user: usize,
        app: usize,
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
    Prune,
    Advance,
}

#[derive(Clone, Debug, Hash, Eq, PartialEq)]
struct State {
    now: u8,
    steps: u8,
    tickets: [[Option<Ticket>; APPS]; USERS],
    windows: [u8; USERS],
    user_gen: [u8; USERS],
    app_gen: [[u8; APPS]; USERS],
    pending: Option<Pending>,
    violation: Option<&'static str>,
}

impl State {
    fn initial() -> Self {
        Self {
            now: 0,
            steps: 0,
            tickets: [[None; APPS]; USERS],
            windows: [0; USERS],
            user_gen: [0; USERS],
            app_gen: [[0; APPS]; USERS],
            pending: None,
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

    fn window(&self, user: usize, app: usize) -> bool {
        self.windows[user] & (1 << app) != 0
    }

    fn set_window(&mut self, user: usize, app: usize) {
        self.windows[user] |= 1 << app;
    }

    fn clear_window(&mut self, user: usize, app: usize) {
        self.windows[user] &= !(1 << app);
    }
}

struct PolicyModel;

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
                    actions.push(Action::Launch { user, app });
                }
                actions.push(Action::Unlock { user, app });
                actions.push(Action::LockApp { user, app });
                actions.push(Action::Hide { user, app });
                actions.push(Action::Unhide { user, app });
            }
            actions.push(Action::LockAll { user });
            actions.push(Action::ScreenLock { user });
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
            Action::Launch { user, app } => {
                if next.pending.is_some() {
                    return None;
                }
                let ticket = next.tickets[user][app];
                if ticket.is_some_and(|ticket| ticket.expires > next.now) {
                    if ticket.is_some_and(|ticket| ticket.one_shot) {
                        next.tickets[user][app] = None;
                    }
                    next.set_window(user, app);
                } else {
                    // The decision removes a ticket it found expired.
                    next.tickets[user][app] = None;
                    next.pending = Some(Pending {
                        user,
                        app,
                        user_gen: next.user_gen[user],
                        app_gen: next.app_gen[user][app],
                    });
                }
            }
            Action::Unlock { user, app } => {
                next.grant_for_later(user, app);
                next.set_window(user, app);
            }
            Action::Resolve { user, app, allow } => {
                let pending = next.pending?;
                if pending.user != user || pending.app != app {
                    return None;
                }
                if allow
                    && pending.user_gen == next.user_gen[user]
                    && pending.app_gen == next.app_gen[user][app]
                {
                    // A held exec is allowed directly. Only a positive grace
                    // period also leaves a ticket for the next launch.
                    if GRACE[app] > 0 {
                        next.grant_for_later(user, app);
                    }
                    next.set_window(user, app);
                }
                next.pending = None;
            }
            Action::LockAll { user } => {
                next.user_gen[user] += 1;
                next.tickets[user] = [None; APPS];
                next.windows[user] = 0;
            }
            Action::LockApp { user, app } => {
                next.app_gen[user][app] += 1;
                next.tickets[user][app] = None;
                next.clear_window(user, app);
            }
            Action::ScreenLock { user } => {
                if CLEAR_ON_LOCK[user] {
                    next.user_gen[user] += 1;
                    next.tickets[user] = [None; APPS];
                    next.windows[user] = 0;
                }
            }
            Action::Hide { user, app } => {
                next.clear_window(user, app);
            }
            Action::Unhide { user, app } => {
                if next.tickets[user][app].is_some_and(|ticket| ticket.expires > next.now) {
                    next.set_window(user, app);
                }
            }
            Action::Prune => {
                for user in 0..USERS {
                    for app in 0..APPS {
                        if next.tickets[user][app].is_some_and(|ticket| ticket.expires <= next.now)
                        {
                            next.tickets[user][app] = None;
                        }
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

fn target_user(action: Action) -> Option<usize> {
    match action {
        Action::Launch { user, .. }
        | Action::Unlock { user, .. }
        | Action::Resolve { user, .. }
        | Action::LockAll { user }
        | Action::LockApp { user, .. }
        | Action::ScreenLock { user }
        | Action::Hide { user, .. }
        | Action::Unhide { user, .. } => Some(user),
        Action::Prune | Action::Advance => None,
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

    // A target-user action must not change another user's state.
    if let Some(user) = target_user(action) {
        let other = (user + 1) % USERS;
        if after.tickets[other] != before.tickets[other]
            || after.windows[other] != before.windows[other]
            || after.user_gen[other] != before.user_gen[other]
            || after.app_gen[other] != before.app_gen[other]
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
        Action::Launch { user, app } => {
            let ticket = before.tickets[user][app];
            let valid = ticket.is_some_and(|ticket| ticket.expires > before.now);
            if valid {
                if !after.window(user, app) {
                    return Some("WA-1 a ticket launch did not allow the window");
                }
                if ticket.is_some_and(|ticket| ticket.one_shot) {
                    if after.tickets[user][app].is_some() {
                        return Some("TK-4 a one-shot ticket was not consumed");
                    }
                } else if after.tickets[user][app] != ticket {
                    return Some("TK-2 a positive ticket changed on use");
                }
                if after.pending.is_some() {
                    return Some("a valid launch set a pending request");
                }
            } else {
                if after.tickets[user][app].is_some() {
                    return Some("TK-3 an expired ticket survived the launch");
                }
                let recorded = Pending {
                    user,
                    app,
                    user_gen: before.user_gen[user],
                    app_gen: before.app_gen[user][app],
                };
                if after.pending != Some(recorded) {
                    return Some("LG-8 a launch did not record the generations");
                }
                if after.window(user, app) != before.window(user, app) {
                    return Some("a launch without a ticket changed the window");
                }
            }
        }
        Action::Unlock { user, app } => {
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
        }
        Action::Resolve { user, app, allow } => {
            let pending = before.pending.expect("resolve requires a pending request");
            let matches = pending.user_gen == before.user_gen[user]
                && pending.app_gen == before.app_gen[user][app];
            let granted = after.tickets[user][app] != before.tickets[user][app]
                && after.tickets[user][app].is_some();
            if allow && matches {
                if GRACE[app] == 0 {
                    if !after.window(user, app) {
                        return Some("TK-5 a held exec did not allow the window");
                    }
                    if granted {
                        return Some("TK-5 a held exec left a ticket");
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
            } else {
                if granted {
                    return Some("LK-5 a stale or denied pending request granted");
                }
                if after.window(user, app) != before.window(user, app) {
                    return Some("LK-5 a stale resolve changed the window");
                }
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
        }
        Action::LockApp { user, app } => {
            if after.app_gen[user][app] != before.app_gen[user][app] + 1 {
                return Some("LK-3 an app lock did not advance the generation");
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
        }
        Action::ScreenLock { user } => {
            if CLEAR_ON_LOCK[user] {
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
        }
        Action::Hide { user, app } => {
            if after.window(user, app) {
                return Some("TK-8 hide left the window allowed");
            }
            if after.tickets[user][app] != before.tickets[user][app] {
                return Some("TK-8 hide changed the ticket");
            }
            if after.user_gen != before.user_gen || after.app_gen != before.app_gen {
                return Some("LK-7 hide changed a generation");
            }
        }
        Action::Unhide { user, app } => {
            let valid = before.tickets[user][app].is_some_and(|ticket| ticket.expires > before.now);
            if valid && !after.window(user, app) {
                return Some("WA-3 unhide with a valid ticket did not allow the window");
            }
            if !valid && after.window(user, app) != before.window(user, app) {
                return Some("WA-3 unhide without a ticket changed the window");
            }
            if after.tickets[user][app] != before.tickets[user][app] {
                return Some("WA-3 unhide changed the ticket");
            }
            if after.user_gen != before.user_gen || after.app_gen != before.app_gen {
                return Some("WA-3 unhide changed a generation");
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
                }
            }
            if after.windows != before.windows
                || after.user_gen != before.user_gen
                || after.app_gen != before.app_gen
                || after.pending != before.pending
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
            {
                return Some("advancing the clock changed policy state");
            }
        }
    }
    None
}

fn main() {
    let checker = PolicyModel.checker().threads(8).spawn_bfs().join();
    println!(
        "explored {} unique states, max depth {}",
        checker.unique_state_count(),
        checker.max_depth()
    );
    checker.assert_properties();
    println!("all modeled invariants hold");
}

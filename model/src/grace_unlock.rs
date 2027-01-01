//! Focused bounded model for `Grace::UntilLock` and `unlock_all_on_auth`.
//!
//! Kept separate from [`crate::PolicyModel`] so three per-user apps (until-lock,
//! positive timed, and zero grace), runtime grace reloads, and sibling ticket
//! grants stay within the CI state-space and runtime budget while checking
//! TK-2, TK-9, TK-13, LK-8, and WA-1 alongside lock, hide, unhide, and
//! policy-reload interleavings.

use stateright::*;

pub const USERS: usize = 2;
pub const APPS: usize = 3;
pub const MAX_NOW: u8 = 2;
pub const MAX_STEPS: u8 = 5;
pub const PROMPT_TIMEOUT: u8 = 1;
pub const POSITIVE_GRACE: u8 = 1;

/// User 0 enables `unlock_all_on_auth` and clears tickets on screen lock.
/// User 1 keeps `unlock_all_on_auth` off and retains tickets across screen lock.
pub const UNLOCK_ALL_ON_AUTH: [bool; USERS] = [true, false];
pub const CLEAR_ON_LOCK: [bool; USERS] = [true, false];

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq)]
pub enum Grace {
    Timed(u8),
    UntilLock,
}

impl Grace {
    pub const fn is_zero(self) -> bool {
        matches!(self, Grace::Timed(0))
    }

    pub const fn is_until_lock(self) -> bool {
        matches!(self, Grace::UntilLock)
    }
}

/// App 0 starts until-lock, app 1 positive timed, and app 2 zero-grace.
pub const INITIAL_GRACE: [Grace; APPS] = [
    Grace::UntilLock,
    Grace::Timed(POSITIVE_GRACE),
    Grace::Timed(0),
];

pub const GRACE_CHOICES: [Grace; 3] = [
    Grace::UntilLock,
    Grace::Timed(POSITIVE_GRACE),
    Grace::Timed(0),
];

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq)]
pub struct Ticket {
    /// `None` models `Grace::UntilLock`.
    pub expires: Option<u8>,
    pub one_shot: bool,
}

impl Ticket {
    pub fn valid_at(self, now: u8) -> bool {
        self.expires.is_none_or(|expires| expires > now)
    }

    pub fn longer_than(self, other: Self) -> bool {
        match (self.expires, other.expires) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(a), Some(b)) => a >= b,
        }
    }
}

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq)]
pub struct Pending {
    pub user: usize,
    pub app: usize,
    pub user_gen: u8,
    pub app_gen: u8,
}

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq)]
pub enum Action {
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
    SetApp {
        user: usize,
        app: usize,
        present: bool,
    },
    SetGrace {
        user: usize,
        app: usize,
        grace: Grace,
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
    pub present: [[bool; APPS]; USERS],
    pub grace: [[Grace; APPS]; USERS],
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
            present: [[true; APPS]; USERS],
            grace: [INITIAL_GRACE; USERS],
            violation: None,
        }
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

    pub fn is_present(&self, user: usize, app: usize) -> bool {
        self.present[user][app]
    }

    fn ticket_for_grant(&self, grace: Grace, held_exec: bool) -> Option<Ticket> {
        match grace {
            Grace::UntilLock => Some(Ticket {
                expires: None,
                one_shot: false,
            }),
            Grace::Timed(0) => (!held_exec).then_some(Ticket {
                expires: Some(self.now + PROMPT_TIMEOUT),
                one_shot: true,
            }),
            Grace::Timed(ticks) => Some(Ticket {
                expires: Some(self.now + ticks),
                one_shot: false,
            }),
        }
    }

    fn expected_sibling_ticket(&self, user: usize, app: usize) -> Option<Ticket> {
        let existing = self.tickets[user][app];
        if !self.is_present(user, app) || self.grace[user][app].is_zero() {
            return existing;
        }
        let next = match self.grace[user][app] {
            Grace::UntilLock => Ticket {
                expires: None,
                one_shot: false,
            },
            Grace::Timed(ticks) => Ticket {
                expires: Some(self.now + ticks),
                one_shot: false,
            },
        };
        let replace = existing.is_none_or(|ticket| ticket.one_shot || !ticket.longer_than(next));
        if replace { Some(next) } else { existing }
    }

    fn grant(&mut self, user: usize, app: usize, held_exec: bool) {
        if !self.is_present(user, app) {
            return;
        }
        if let Some(ticket) = self.ticket_for_grant(self.grace[user][app], held_exec) {
            self.tickets[user][app] = Some(ticket);
        }
        self.set_window(user, app);
        if UNLOCK_ALL_ON_AUTH[user] {
            for sibling in 0..APPS {
                if sibling == app {
                    continue;
                }
                self.tickets[user][sibling] = self.expected_sibling_ticket(user, sibling);
            }
        }
    }
}

pub struct GraceUnlockModel;

impl Model for GraceUnlockModel {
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
                // User 0 exercises the full hide/unhide/reload/grace-change
                // surface while user 1 keeps the branching factor bounded for
                // cross-user isolation, unlock_all_on_auth=false, and
                // clear_on_lock=false.
                if user == 0 {
                    actions.push(Action::Hide { user, app });
                    actions.push(Action::Unhide { user, app });
                    actions.push(Action::SetApp {
                        user,
                        app,
                        present: !state.present[user][app],
                    });
                    for grace in GRACE_CHOICES {
                        if state.grace[user][app] != grace {
                            actions.push(Action::SetGrace { user, app, grace });
                        }
                    }
                }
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
                if next.is_present(user, app) {
                    if let Some(ticket) = next.tickets[user][app]
                        && ticket.valid_at(next.now)
                    {
                        if ticket.one_shot {
                            next.tickets[user][app] = None;
                        }
                        next.set_window(user, app);
                    } else {
                        next.tickets[user][app] = None;
                        next.pending = Some(Pending {
                            user,
                            app,
                            user_gen: next.user_gen[user],
                            app_gen: next.app_gen[user][app],
                        });
                    }
                }
            }
            Action::Unlock { user, app } => {
                next.grant(user, app, false);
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
                    next.grant(user, app, true);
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
                if next.is_present(user, app)
                    && next.tickets[user][app].is_some_and(|ticket| ticket.valid_at(next.now))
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
                    next.tickets[user][app] = None;
                    next.clear_window(user, app);
                }
            }
            Action::SetGrace { user, app, grace } => {
                if next.grace[user][app] == grace {
                    return None;
                }
                next.grace[user][app] = grace;
                if next.is_present(user, app) {
                    next.tickets[user][app] = None;
                }
            }
            Action::Prune => {
                for user in 0..USERS {
                    for app in 0..APPS {
                        if next.tickets[user][app].is_some_and(|ticket| !ticket.valid_at(next.now))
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
            "no until-lock or unlock-all invariant violation",
            no_violation,
        )]
    }
}

fn no_violation(_: &GraceUnlockModel, state: &State) -> bool {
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
        | Action::Unhide { user, .. }
        | Action::SetApp { user, .. }
        | Action::SetGrace { user, .. } => Some(user),
        Action::Prune | Action::Advance => None,
    }
}

fn policy_unchanged(before: &State, after: &State) -> Result<(), &'static str> {
    if after.present != before.present || after.grace != before.grace {
        return Err("an action changed policy presence or grace");
    }
    Ok(())
}

fn check_grant_postconditions(
    before: &State,
    after: &State,
    user: usize,
    app: usize,
    held_exec: bool,
) -> Result<(), &'static str> {
    let expected_target = match before.ticket_for_grant(before.grace[user][app], held_exec) {
        Some(ticket) => Some(ticket),
        None => before.tickets[user][app],
    };
    if after.tickets[user][app] != expected_target {
        return Err(if held_exec && before.grace[user][app].is_zero() {
            "TK-5 a zero-grace held exec changed the target ticket"
        } else {
            "TK-2 a grant ticket did not match the app grace"
        });
    }
    if !after.window(user, app) {
        return Err("WA-1 a grant did not allow the authenticated app window");
    }
    for sibling in 0..APPS {
        if sibling == app {
            continue;
        }
        // TK-13 / WA-1: sibling windows are never opened by authenticating
        // another app, regardless of unlock_all_on_auth.
        if after.window(user, sibling) != before.window(user, sibling) {
            return Err("TK-13 a grant changed a sibling window allowance");
        }
        let expected_sibling = if UNLOCK_ALL_ON_AUTH[user] {
            before.expected_sibling_ticket(user, sibling)
        } else {
            before.tickets[user][sibling]
        };
        if after.tickets[user][sibling] != expected_sibling {
            if UNLOCK_ALL_ON_AUTH[user] && before.grace[user][sibling].is_zero() {
                return Err("TK-13 unlock_all_on_auth granted a ticket to a zero-grace sibling");
            }
            return Err("TK-13 sibling ticket mismatch after grant");
        }
    }
    Ok(())
}

fn check(before: &State, action: Action, after: &State) -> Option<&'static str> {
    check_postconditions(before, action, after).err()
}

fn check_postconditions(before: &State, action: Action, after: &State) -> Result<(), &'static str> {
    // LK-9: generations never decrease.
    for user in 0..USERS {
        if after.user_gen[user] < before.user_gen[user] {
            return Err("LK-9 user generation decreased");
        }
        for app in 0..APPS {
            if after.app_gen[user][app] < before.app_gen[user][app] {
                return Err("LK-9 app generation decreased");
            }
        }
    }

    if let Some(user) = target_user(action) {
        let other = (user + 1) % USERS;
        if after.tickets[other] != before.tickets[other]
            || after.windows[other] != before.windows[other]
            || after.user_gen[other] != before.user_gen[other]
            || after.app_gen[other] != before.app_gen[other]
            || after.present[other] != before.present[other]
            || after.grace[other] != before.grace[other]
        {
            return Err("TK-13 cross-user state changed");
        }
        if !matches!(action, Action::Launch { .. } | Action::Resolve { .. })
            && after.pending != before.pending
        {
            return Err("a non-auth action changed the pending request");
        }
    }

    match action {
        Action::Launch { user, app } => {
            if !before.is_present(user, app) {
                if after.tickets != before.tickets
                    || after.windows != before.windows
                    || after.user_gen != before.user_gen
                    || after.app_gen != before.app_gen
                    || after.pending != before.pending
                    || after.present != before.present
                    || after.grace != before.grace
                {
                    return Err("an unprotected launch changed policy state");
                }
                return Ok(());
            }
            let valid = before.tickets[user][app].filter(|ticket| ticket.valid_at(before.now));
            if let Some(ticket) = valid {
                if !after.window(user, app) {
                    return Err("WA-1 a ticket launch did not allow the window");
                }
                if after.pending.is_some() {
                    return Err("a valid ticket launch set a pending request");
                }
                if ticket.one_shot {
                    if after.tickets[user][app].is_some() {
                        return Err("TK-4 a one-shot ticket was not consumed");
                    }
                } else if after.tickets[user][app] != Some(ticket) {
                    return Err("TK-2 a reusable or until-lock ticket changed on launch");
                }
            } else {
                let recorded = Pending {
                    user,
                    app,
                    user_gen: before.user_gen[user],
                    app_gen: before.app_gen[user][app],
                };
                if after.pending != Some(recorded) {
                    return Err("LG-8 a refused launch did not record generations");
                }
                if after.tickets[user][app].is_some() {
                    return Err("TK-3 an expired ticket survived the launch");
                }
                if after.window(user, app) != before.window(user, app) {
                    return Err("a refused launch changed the window allowance");
                }
            }
            for other_app in 0..APPS {
                if other_app == app {
                    continue;
                }
                if after.tickets[user][other_app] != before.tickets[user][other_app]
                    || after.window(user, other_app) != before.window(user, other_app)
                {
                    return Err("a launch changed another app");
                }
            }
            if after.user_gen != before.user_gen || after.app_gen != before.app_gen {
                return Err("a launch changed generations");
            }
            policy_unchanged(before, after)?;
        }
        Action::Unlock { user, app } => {
            if !before.is_present(user, app) {
                if after.tickets != before.tickets
                    || after.windows != before.windows
                    || after.user_gen != before.user_gen
                    || after.app_gen != before.app_gen
                    || after.pending != before.pending
                    || after.present != before.present
                    || after.grace != before.grace
                {
                    return Err("TK-1 an unlock changed state for a removed app");
                }
                return Ok(());
            }
            check_grant_postconditions(before, after, user, app, false)?;
            if after.user_gen != before.user_gen || after.app_gen != before.app_gen {
                return Err("an unlock changed generations");
            }
            policy_unchanged(before, after)?;
        }
        Action::Resolve { user, app, allow } => {
            let pending = before.pending.expect("resolve requires a pending request");
            let matches = pending.user_gen == before.user_gen[user]
                && pending.app_gen == before.app_gen[user][app];
            if allow && matches && before.is_present(user, app) {
                check_grant_postconditions(before, after, user, app, true)?;
            } else if after.tickets != before.tickets || after.windows != before.windows {
                return Err("LK-5 a stale, removed, or denied resolve changed tickets or windows");
            }
            if after.user_gen != before.user_gen || after.app_gen != before.app_gen {
                return Err("a resolve changed generations");
            }
            if after.pending.is_some() {
                return Err("LK-5 resolve did not clear pending");
            }
            policy_unchanged(before, after)?;
        }
        Action::LockAll { user } => {
            if after.user_gen[user] != before.user_gen[user] + 1 {
                return Err("LK-1 a global lock did not advance user generation");
            }
            if after.tickets[user].iter().any(Option::is_some) {
                return Err("TK-2 a global lock left a ticket");
            }
            if after.windows[user] != 0 {
                return Err("LK-2 a global lock left a window");
            }
            if after.app_gen[user] != before.app_gen[user] {
                return Err("LK-2 a global lock changed app generations");
            }
            policy_unchanged(before, after)?;
        }
        Action::LockApp { user, app } => {
            if before.is_present(user, app)
                && after.app_gen[user][app] != before.app_gen[user][app] + 1
            {
                return Err("LK-3 an app lock did not advance generation");
            }
            if !before.is_present(user, app)
                && after.app_gen[user][app] != before.app_gen[user][app]
            {
                return Err("LK-3 an app lock advanced removed app generation");
            }
            if after.user_gen[user] != before.user_gen[user] {
                return Err("LK-3 an app lock changed user generation");
            }
            if after.tickets[user][app].is_some() || after.window(user, app) {
                return Err("TK-2 an app lock left ticket or window");
            }
            for other_app in 0..APPS {
                if other_app == app {
                    continue;
                }
                if after.tickets[user][other_app] != before.tickets[user][other_app]
                    || after.window(user, other_app) != before.window(user, other_app)
                    || after.app_gen[user][other_app] != before.app_gen[user][other_app]
                {
                    return Err("LK-3 an app lock changed another app");
                }
            }
            policy_unchanged(before, after)?;
        }
        Action::ScreenLock { user } => {
            if CLEAR_ON_LOCK[user] {
                if after.user_gen[user] != before.user_gen[user] + 1 {
                    return Err("LK-4 a clearing screen lock did not advance generation");
                }
                if after.tickets[user].iter().any(Option::is_some) || after.windows[user] != 0 {
                    return Err("TK-2 a clearing screen lock left an until-lock or timed ticket");
                }
                if after.app_gen[user] != before.app_gen[user] {
                    return Err("LK-4 a clearing screen lock changed app generations");
                }
            } else if after.user_gen[user] != before.user_gen[user]
                || after.tickets[user] != before.tickets[user]
                || after.windows[user] != before.windows[user]
                || after.app_gen[user] != before.app_gen[user]
            {
                return Err("TK-2 a non-clearing screen lock changed launch state");
            }
            policy_unchanged(before, after)?;
        }
        Action::Hide { user, app } => {
            if after.window(user, app) {
                return Err("TK-8 hide left the window allowed");
            }
            if after.tickets[user] != before.tickets[user]
                || after.user_gen != before.user_gen
                || after.app_gen != before.app_gen
            {
                return Err("LK-7 hide changed tickets or generations");
            }
            for other_app in 0..APPS {
                if other_app != app
                    && after.window(user, other_app) != before.window(user, other_app)
                {
                    return Err("TK-8 hide changed another app window");
                }
            }
            policy_unchanged(before, after)?;
        }
        Action::Unhide { user, app } => {
            let valid = before.is_present(user, app)
                && before.tickets[user][app].is_some_and(|ticket| ticket.valid_at(before.now));
            if valid && !after.window(user, app) {
                return Err("WA-3 unhide with a valid ticket did not allow the window");
            }
            if !valid && after.window(user, app) != before.window(user, app) {
                return Err("WA-3 unhide without a valid ticket changed the window");
            }
            if after.tickets[user] != before.tickets[user]
                || after.user_gen != before.user_gen
                || after.app_gen != before.app_gen
            {
                return Err("WA-3 unhide changed tickets or generations");
            }
            for other_app in 0..APPS {
                if other_app != app
                    && after.window(user, other_app) != before.window(user, other_app)
                {
                    return Err("WA-3 unhide changed another app window");
                }
            }
            policy_unchanged(before, after)?;
        }
        Action::SetApp { user, app, present } => {
            if after.present[user][app] != present || after.grace != before.grace {
                return Err("PL-1 set_app did not update only app presence");
            }
            if after.user_gen != before.user_gen || after.app_gen != before.app_gen {
                return Err("PL-2 set_app changed generations");
            }
            if !present {
                if after.tickets[user][app].is_some() || after.window(user, app) {
                    return Err("TK-10 removing an app kept its ticket or window");
                }
            } else if after.tickets[user][app] != before.tickets[user][app]
                || after.window(user, app) != before.window(user, app)
            {
                return Err("PL-1 adding an app changed its ticket or window");
            }
            for other_app in 0..APPS {
                if other_app == app {
                    continue;
                }
                if after.present[user][other_app] != before.present[user][other_app]
                    || after.tickets[user][other_app] != before.tickets[user][other_app]
                    || after.window(user, other_app) != before.window(user, other_app)
                {
                    return Err("PL-1 set_app changed another app");
                }
            }
        }
        Action::SetGrace { user, app, grace } => {
            if after.grace[user][app] != grace || after.present != before.present {
                return Err("LK-8 set_grace did not update only app grace");
            }
            if after.user_gen != before.user_gen || after.app_gen != before.app_gen {
                return Err("PL-2 set_grace changed generations");
            }
            if before.is_present(user, app) && after.tickets[user][app].is_some() {
                return Err("LK-8 changing grace kept the app ticket");
            }
            if after.windows[user] != before.windows[user] {
                return Err("LK-8 changing grace changed a window allowance");
            }
            for other_app in 0..APPS {
                if other_app == app {
                    continue;
                }
                if after.grace[user][other_app] != before.grace[user][other_app]
                    || after.tickets[user][other_app] != before.tickets[user][other_app]
                {
                    return Err("LK-8 set_grace changed another app");
                }
            }
        }
        Action::Prune => {
            for user in 0..USERS {
                for app in 0..APPS {
                    let ticket = before.tickets[user][app];
                    if ticket.is_some_and(|ticket| !ticket.valid_at(before.now)) {
                        if after.tickets[user][app].is_some() {
                            return Err("TK-9 prune kept an expired timed ticket");
                        }
                    } else if after.tickets[user][app] != ticket {
                        return Err("TK-9 prune dropped or changed an until-lock or live ticket");
                    }
                }
            }
            if after.windows != before.windows
                || after.user_gen != before.user_gen
                || after.app_gen != before.app_gen
                || after.pending != before.pending
            {
                return Err("TK-9 prune changed unrelated state");
            }
            policy_unchanged(before, after)?;
        }
        Action::Advance => {
            if after.now != before.now + 1 {
                return Err("advance did not increment the clock by one");
            }
            if after.tickets != before.tickets
                || after.windows != before.windows
                || after.user_gen != before.user_gen
                || after.app_gen != before.app_gen
                || after.pending != before.pending
            {
                return Err("TK-2 advancing time mutated tickets or state");
            }
            policy_unchanged(before, after)?;
        }
    }
    Ok(())
}

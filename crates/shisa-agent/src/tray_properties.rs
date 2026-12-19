//! Properties for the tray's color and ticket rules.
//!
//! These generalize the defects fixed in the verification log: a blue ring
//! after restoring one of two hidden apps, a tooltip that claimed the
//! password was required when the daemon had not answered, and an amber
//! flash while a granted window was still coming back.

use super::*;
use proptest::prelude::*;

fn tray(hidden: u64, ticketed: Option<TicketCounts>, offline: bool) -> TrayState {
    let (tx, _requests) = mpsc::sync_channel(ACTION_QUEUE_CAPACITY);
    let actions = ActionSender::new(
        tx,
        Arc::<Mutex<crate::QueueState>>::default(),
        ACTION_QUEUE_CAPACITY,
    );
    let mut windows = HashMap::new();
    if hidden > 0 {
        windows.insert("org.kde.kate".to_owned(), hidden as u32);
    }
    TrayState {
        protected_count: 1,
        has_folders: false,
        hidden_windows: ((1, 1), windows),
        ticketed,
        last_lock: None,
        refusals: LockRefusalSummary::default(),
        offline,
        ticket_grants: HashMap::new(),
        language: Language::ZhCn,
        actions,
    }
}

proptest! {
    /// The safe color means no concealed window and no valid ticket. A
    /// ticket for any protected app, concealed or not, leaves the safe state.
    /// This is the mixed two-app tray case: restoring one app must not turn
    /// the ring green while the other still has a ticket.
    #[test]
    fn the_tray_never_shows_safe_with_a_window_or_ticket(
        hidden in 0u64..4,
        total in 0u64..5,
        ticketed_hidden in 0u64..5,
        offline in any::<bool>(),
    ) {
        prop_assume!(ticketed_hidden <= total);
        let ticketed = Some(TicketCounts {
            hidden: ticketed_hidden as usize,
            total: total as usize,
        });
        let tray = tray(hidden, ticketed, offline);
        let icon = tray.icon_name();
        // The fixture conceals one app, so at most one app needs the password.
        let locked = usize::from(hidden > 0).saturating_sub(ticketed_hidden as usize);
        if offline {
            prop_assert_eq!(icon, OFFLINE_ICON);
        } else if total > 0 && locked > 0 {
            prop_assert!(icon.starts_with("shisa-tray-mixed-"));
        } else if total > 0 {
            prop_assert_eq!(icon, RESTORABLE_ICON);
        } else if hidden > 0 {
            prop_assert_eq!(icon, LOCKED_ICON);
        } else {
            prop_assert_eq!(icon, "shisa-tray-symbolic");
        }
    }

    /// A read that did not come back is not proof that a password is needed.
    #[test]
    fn an_unconfirmed_tray_never_claims_the_password_is_required(
        hidden in 1u64..4,
        chinese in any::<bool>(),
    ) {
        let language = if chinese { Language::ZhCn } else { Language::En };
        let mut tray = tray(hidden, None, false);
        tray.language = language;
        let description = tray.tool_tip().description;
        match language {
            Language::ZhCn => {
                prop_assert!(description.contains("恢复凭证状态未确认"));
                prop_assert!(!description.contains("恢复需要应用锁密码"));
            }
            Language::En => {
                prop_assert!(description.contains("The restore ticket state is unconfirmed"));
                prop_assert!(!description.contains("Restoring asks for the app-lock password"));
            }
        }
        prop_assert_ne!(tray.icon_name(), "shisa-tray-symbolic");
    }

    /// A grant that is still waiting for KWin keeps the previous color, but a
    /// confirmed drop (a lock, or the last ticket) always reaches the ring.
    #[test]
    fn a_grant_hold_delays_only_a_non_drop(
        current_hidden in 0usize..5,
        current_total in 0usize..5,
        next_hidden in 0usize..5,
        next_total in 0usize..5,
        hold in any::<bool>(),
    ) {
        prop_assume!(current_hidden <= current_total);
        prop_assume!(next_hidden <= next_total);
        let current = TicketCounts {
            hidden: current_hidden,
            total: current_total,
        };
        let next = TicketCounts {
            hidden: next_hidden,
            total: next_total,
        };
        let mut tray = tray(0, Some(current), false);
        if hold {
            tray.ticket_grants.insert(
                "org.kde.kate".to_owned(),
                Instant::now() + Duration::from_secs(60),
            );
        }
        publish_ticket_state(&mut tray, Some(next));
        let dropped = next.hidden < current.hidden || (next.total == 0 && current.total > 0);
        if hold && !dropped {
            prop_assert_eq!(tray.ticketed, Some(current));
        } else {
            prop_assert_eq!(tray.ticketed, Some(next));
        }
    }

    /// A read that did not answer is not a drop, so it must not interrupt a
    /// grant that is still waiting for its window.
    #[test]
    fn an_unconfirmed_read_does_not_break_a_grant_hold(
        current_hidden in 0usize..5,
        current_total in 0usize..5,
        hold in any::<bool>(),
    ) {
        prop_assume!(current_hidden <= current_total);
        let current = TicketCounts {
            hidden: current_hidden,
            total: current_total,
        };
        let mut tray = tray(0, Some(current), false);
        if hold {
            tray.ticket_grants.insert(
                "org.kde.kate".to_owned(),
                Instant::now() + Duration::from_secs(60),
            );
        }
        publish_ticket_state(&mut tray, None);
        if hold {
            prop_assert_eq!(tray.ticketed, Some(current));
        } else {
            prop_assert_eq!(tray.ticketed, None);
        }
    }

    /// A split ring keeps both colors visible, its amber arc never shrinks
    /// when a password-free app is added, and every step has an icon file.
    #[test]
    fn a_split_ring_shows_both_groups_in_proportion(
        locked in 1usize..40,
        free in 1usize..40,
    ) {
        let step = mixed_ring_step(locked, free).unwrap();
        prop_assert!((1..MIXED_RING_STEPS).contains(&step));
        prop_assert!(mixed_ring_step(locked, free + 1).unwrap() >= step);
        prop_assert!(mixed_ring_step(locked + 1, free).unwrap() <= step);
        let best = (0..=MIXED_RING_STEPS)
            .map(|s| (s * (locked + free)).abs_diff(free * MIXED_RING_STEPS))
            .min()
            .unwrap();
        let error = (step * (locked + free)).abs_diff(free * MIXED_RING_STEPS);
        // Off the nearest step only when the one-step floor or cap applies.
        prop_assert!(error <= best || step == 1 || step == MIXED_RING_STEPS - 1);
        for size in ["16x16", "22x22"] {
            let path = format!(
                "{}/../../data/icons/{size}/{}.svg",
                env!("CARGO_MANIFEST_DIR"),
                mixed_ring_icon(step)
            );
            prop_assert!(std::path::Path::new(&path).exists(), "missing {}", path);
        }
        prop_assert_eq!(mixed_ring_step(0, free), None);
        prop_assert_eq!(mixed_ring_step(locked, 0), None);
    }
}

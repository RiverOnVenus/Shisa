use super::*;

#[test]
fn only_the_notifications_subcommand_reaches_the_agent() {
    use std::ffi::OsString;

    let cases = [
        (vec![], Mode::Agent),
        (vec!["notifications"], Mode::Notifications(vec![])),
        (
            vec!["notifications", "status", "--format=toml"],
            Mode::Notifications(vec!["status".into(), "--format=toml".into()]),
        ),
        (
            vec!["recent-files", "sync"],
            Mode::RecentFiles(vec!["sync".into()]),
        ),
        (
            vec!["recent-files", "status", "--format=toml"],
            Mode::RecentFiles(vec!["status".into(), "--format=toml".into()]),
        ),
        (vec!["--help"], Mode::Usage),
        (vec!["status"], Mode::Usage),
    ];
    for (args, expected) in cases {
        let parsed = parse_mode(args.clone().into_iter().map(OsString::from)).unwrap();
        assert_eq!(parsed, expected, "arguments {args:?}");
    }
}

#[cfg(unix)]
#[test]
fn a_notifications_argument_that_is_not_utf8_is_refused() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let args = [
        OsString::from("notifications"),
        OsString::from_vec(vec![0xff]),
    ];
    assert!(parse_mode(args.into_iter()).is_err());
}

fn tray_action_channel() -> (ActionSender, Receiver<Action>) {
    let (tx, rx) = mpsc::sync_channel(ACTION_QUEUE_CAPACITY);
    (
        ActionSender::new(
            tx,
            Arc::<Mutex<QueueState>>::default(),
            ACTION_QUEUE_CAPACITY,
        ),
        rx,
    )
}

#[test]
fn a_launch_refused_body_deserializes_to_the_app() {
    let message = zbus::Message::signal("/Test", "io.Test", "LaunchRefused")
        .unwrap()
        .build(&("app",))
        .unwrap();
    assert_eq!(
        message.body().deserialize::<(String,)>().unwrap(),
        ("app".to_string(),)
    );
}

#[test]
fn faillock_notifier_rate_limits_and_resets_when_cleared() {
    let mut notifier = FaillockNotifier::default();
    let locked = FaillockInfo {
        known: true,
        locked: true,
        failures: 3,
        deny: 3,
        remaining_seconds: 420,
    };
    let unlocked = FaillockInfo {
        known: true,
        locked: false,
        failures: 0,
        deny: 3,
        remaining_seconds: 0,
    };
    let t0 = Instant::now();

    let first = notifier.maybe_message(locked, t0, Language::ZhCn);
    assert!(first.as_deref().is_some_and(|m| m.contains("pam_faillock")));
    assert_eq!(
        notifier.maybe_message(locked, t0 + Duration::from_secs(10), Language::ZhCn),
        None
    );
    assert!(
        notifier
            .maybe_message(
                locked,
                t0 + FAILLOCK_NOTIFY_COOLDOWN + Duration::from_secs(1),
                Language::En
            )
            .as_deref()
            .is_some_and(|m| m.contains("sudo faillock --user shisa-lock --reset"))
    );
    assert_eq!(
        notifier.maybe_message(
            unlocked,
            t0 + FAILLOCK_NOTIFY_COOLDOWN + Duration::from_secs(2),
            Language::En
        ),
        None
    );
    // Clearing the lockout lets a subsequent lockout notify immediately.
    assert!(
        notifier
            .maybe_message(
                locked,
                t0 + FAILLOCK_NOTIFY_COOLDOWN + Duration::from_secs(3),
                Language::En
            )
            .is_some()
    );
}

#[test]
fn the_action_queue_refuses_work_when_it_is_full() {
    let (tx, requests) = mpsc::sync_channel(1);
    let queued = Arc::<Mutex<QueueState>>::default();
    let actions = ActionSender::new(tx, queued.clone(), 1);
    assert!(actions.send(Action::OpenSettings).is_ok());
    assert_eq!(
        actions.send(Action::OpenRestore).unwrap_err().code,
        ErrorCode::TooManyPendingWindowActions
    );
    assert!(matches!(requests.recv(), Ok(Action::OpenSettings)));
    queued.lock().unwrap().pending -= 1;
    assert!(actions.send(Action::OpenRestore).is_ok());
}

#[test]
fn a_delayed_lock_failure_notifies_once_after_the_settings_window_exits() {
    let (reply, wait) = futures_channel::oneshot::channel();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let notices = Arc::new(Mutex::new(Vec::new()));
    let worker_notices = notices.clone();
    let worker = std::thread::spawn(move || {
        complete_lock_all(
            move || {
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Err(ShisaError::from_code(ErrorCode::FolderServiceUnavailable))
            },
            || panic!("window check must not run after a failed lock"),
            Some(reply),
            |_| panic!("a failed lock has no window report"),
            |error| {
                worker_notices.lock().unwrap().push(error.code);
            },
        );
    });
    started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    drop(wait);
    release_tx.send(()).unwrap();
    worker.join().unwrap();
    assert_eq!(
        *notices.lock().unwrap(),
        vec![ErrorCode::FolderServiceUnavailable]
    );
}

#[test]
fn a_completed_lock_checks_windows_once_and_replies_once() {
    let (reply, wait) = futures_channel::oneshot::channel();
    let mut checks = 0;
    let mut notices = 0;
    complete_lock_all(
        || Ok(()),
        || {
            checks += 1;
            WindowLockReport {
                status: LOCK_CONFIRMED,
                generation: 1,
                matched: 2,
                hidden: 2,
                missed: Vec::new(),
            }
        },
        Some(reply),
        |report| {
            assert_eq!(report.matched, 2);
            notices += 1;
        },
        |_| panic!("a completed lock must not report failure"),
    );
    let result = futures_lite::future::block_on(wait).unwrap();
    assert_eq!(result.unwrap().matched, 2);
    assert_eq!((checks, notices), (1, 1));
}

#[test]
fn the_tray_keeps_a_reserve_when_bus_callers_fill_the_queue() {
    let (tx, requests) = mpsc::sync_channel(ACTION_QUEUE_CAPACITY);
    let queued = Arc::<Mutex<QueueState>>::default();
    let bus = ActionSender::new(
        tx.clone(),
        queued.clone(),
        ACTION_QUEUE_CAPACITY - TRUSTED_ACTION_RESERVE,
    );
    let tray = ActionSender::new(tx, queued.clone(), ACTION_QUEUE_CAPACITY);
    for _ in 0..(ACTION_QUEUE_CAPACITY - TRUSTED_ACTION_RESERVE) {
        assert!(bus.send(Action::OpenRestore).is_ok());
    }
    assert_eq!(
        bus.send(Action::OpenRestore).unwrap_err().code,
        ErrorCode::TooManyPendingWindowActions
    );
    assert!(tray.send(Action::LockAll).is_ok());
    for _ in 0..(ACTION_QUEUE_CAPACITY - TRUSTED_ACTION_RESERVE + 1) {
        assert!(requests.try_recv().is_ok());
        queued.lock().unwrap().pending -= 1;
    }
}

#[test]
fn tray_menu_offers_restore_lock_and_settings() {
    let (actions, requests) = tray_action_channel();
    let mut tray = TrayState {
        hidden_windows: ((1, 1), HashMap::from([("org.kde.kate".into(), 2)])),
        ticketed: None,
        protected_count: 2,
        has_folders: false,
        last_lock: Some("已收起 2 个窗口".into()),
        refusals: LockRefusalSummary::default(),
        offline: false,
        ticket_grants: Default::default(),
        language: Language::ZhCn,
        actions,
    };
    let menu = tray.menu();
    let [
        MenuItem::Standard(restore),
        MenuItem::Standard(lock_all),
        MenuItem::Separator,
        MenuItem::Standard(settings),
    ] = menu.as_slice()
    else {
        panic!("expected restore, lock all and settings with a separator");
    };

    assert_eq!(lock_all.label, "锁定受保护应用");
    assert!(tray.tool_tip().description.contains("已隐藏 2 个窗口"));
    (restore.activate)(&mut tray);
    assert!(matches!(requests.try_recv(), Ok(Action::OpenRestore)));
    (lock_all.activate)(&mut tray);
    assert!(matches!(requests.try_recv(), Ok(Action::LockAll)));
    (settings.activate)(&mut tray);
    assert!(matches!(requests.try_recv(), Ok(Action::OpenSettings)));
}

#[test]
fn lock_all_is_disabled_without_protected_apps() {
    let (actions, _requests) = tray_action_channel();
    let tray = TrayState {
        hidden_windows: Default::default(),
        ticketed: None,
        protected_count: 0,
        has_folders: false,
        last_lock: None,
        refusals: LockRefusalSummary::default(),
        offline: false,
        ticket_grants: Default::default(),
        language: Language::ZhCn,
        actions,
    };
    let menu = tray.menu();
    let MenuItem::Standard(lock_all) = &menu[1] else {
        panic!("expected lock all");
    };
    assert!(!lock_all.enabled);
    assert!(lock_all.label.contains("没有受保护的应用"));
    let folder_only = TrayState {
        has_folders: true,
        ..tray
    };
    assert!(
        matches!(&folder_only.menu()[1], MenuItem::Standard(item) if item.enabled && item.label.contains("文件夹"))
    );
}

#[test]
fn lock_all_names_an_offline_daemon_in_the_tray_menu() {
    let (actions, _requests) = tray_action_channel();
    let tray = TrayState {
        hidden_windows: Default::default(),
        ticketed: None,
        protected_count: 2,
        has_folders: false,
        last_lock: None,
        refusals: LockRefusalSummary::default(),
        offline: true,
        ticket_grants: Default::default(),
        language: Language::En,
        actions,
    };
    let menu = tray.menu();
    let MenuItem::Standard(lock_all) = &menu[1] else {
        panic!("expected lock all");
    };
    assert!(!lock_all.enabled);
    assert_eq!(lock_all.label, "Lock protected apps (offline)");
}

#[test]
fn the_tray_icon_shows_the_normal_locked_and_password_free_states() {
    let (actions, _requests) = tray_action_channel();
    let mut tray = TrayState {
        hidden_windows: Default::default(),
        ticketed: Some(TicketCounts::default()),
        protected_count: 1,
        has_folders: false,
        last_lock: None,
        refusals: LockRefusalSummary::default(),
        offline: false,
        ticket_grants: Default::default(),
        language: Language::ZhCn,
        actions,
    };
    assert_eq!(tray.icon_name(), "shisa-tray-symbolic");
    // A ticket with no concealed window can still launch or reopen an
    // app without the password, so the ring leaves the safe state.
    tray.ticketed = Some(TicketCounts {
        hidden: 0,
        total: 1,
    });
    assert_eq!(tray.icon_name(), RESTORABLE_ICON);
    // An unconfirmed read keeps the ring out of the safe state too.
    tray.ticketed = None;
    assert_eq!(tray.icon_name(), RESTORABLE_ICON);
    tray.hidden_windows = ((1, 1), HashMap::from([("org.kde.kate".into(), 2)]));
    // A concealed window with no daemon confirmation stays locked.
    assert_eq!(tray.icon_name(), LOCKED_ICON);
    tray.ticketed = Some(TicketCounts::default());
    assert_eq!(tray.icon_name(), LOCKED_ICON);
    // Kate still needs the password while another app is password-free,
    // so the ring splits half blue and half amber.
    tray.ticketed = Some(TicketCounts {
        hidden: 0,
        total: 1,
    });
    assert_eq!(tray.icon_name(), "shisa-tray-mixed-4-symbolic");
    tray.ticketed = Some(TicketCounts {
        hidden: 1,
        total: 1,
    });
    assert_eq!(tray.icon_name(), RESTORABLE_ICON);
    tray.offline = true;
    assert_eq!(tray.icon_name(), OFFLINE_ICON);
}

#[test]
fn the_tray_tooltip_names_the_password_free_hidden_apps() {
    let (actions, _requests) = tray_action_channel();
    let mut tray = TrayState {
        hidden_windows: (
            (1, 1),
            HashMap::from([("org.kde.kate".into(), 2), ("org.kde.okular".into(), 1)]),
        ),
        ticketed: Some(TicketCounts {
            hidden: 1,
            total: 2,
        }),
        protected_count: 2,
        has_folders: false,
        last_lock: None,
        refusals: LockRefusalSummary::default(),
        offline: false,
        ticket_grants: Default::default(),
        language: Language::ZhCn,
        actions,
    };
    let description = tray.tool_tip().description;
    assert!(description.contains("已隐藏 3 个窗口"));
    assert!(description.contains("其中 1 个应用可免密恢复"));
    assert!(description.contains("另有 1 个应用处于免密期"));
    tray.ticketed = Some(TicketCounts {
        hidden: 0,
        total: 0,
    });
    assert!(tray.tool_tip().description.contains("恢复需要应用锁密码"));
    tray.language = Language::En;
    tray.ticketed = Some(TicketCounts {
        hidden: 2,
        total: 2,
    });
    assert!(
        tray.tool_tip()
            .description
            .contains("2 apps can restore without a password")
    );
}

#[test]
fn the_tray_tooltip_explains_a_password_free_ticket_without_hidden_windows() {
    let mut tray = tray_without_hidden();
    tray.ticketed = Some(TicketCounts {
        hidden: 0,
        total: 1,
    });
    assert!(tray.tool_tip().description.contains("1 个应用处于免密期"));
    tray.language = Language::En;
    assert!(
        tray.tool_tip()
            .description
            .contains("1 app in grace period")
    );
    tray.ticketed = None;
    assert!(
        tray.tool_tip()
            .description
            .contains("The password-free state is unconfirmed")
    );
}

#[test]
fn the_tray_tooltip_does_not_claim_a_password_while_the_ticket_state_is_unknown() {
    let (actions, _requests) = tray_action_channel();
    let mut tray = TrayState {
        hidden_windows: ((1, 1), HashMap::from([("org.kde.kate".into(), 2)])),
        ticketed: None,
        protected_count: 1,
        has_folders: false,
        last_lock: None,
        refusals: LockRefusalSummary::default(),
        offline: false,
        ticket_grants: Default::default(),
        language: Language::ZhCn,
        actions,
    };
    let description = tray.tool_tip().description;
    assert!(description.contains("已隐藏 2 个窗口"));
    assert!(description.contains("恢复凭证状态未确认"));
    assert!(!description.contains("恢复需要应用锁密码"));
    tray.language = Language::En;
    let description = tray.tool_tip().description;
    assert!(description.contains("The restore ticket state is unconfirmed"));
    assert!(!description.contains("Restoring asks for the app-lock password"));
}

#[test]
fn ticket_counts_separate_hidden_apps_from_all_ticketed_apps() {
    let app = |id: &str, unlocked: bool| AppStatus {
        id: id.into(),
        unlocked,
        configured_paths: Vec::new(),
        effective_paths: Vec::new(),
    };
    let apps = vec![
        app("org.kde.kate", true),
        app("org.kde.okular", true),
        app("org.kde.ark", false),
    ];
    let hidden = HashMap::from([("org.kde.kate".into(), 2), ("org.kde.ark".into(), 1)]);
    assert_eq!(
        ticketed_counts(&apps, &hidden),
        TicketCounts {
            hidden: 1,
            total: 2
        }
    );
    assert_eq!(
        ticketed_counts(&apps, &HashMap::new()),
        TicketCounts {
            hidden: 0,
            total: 2
        }
    );
}

#[test]
fn a_ticket_poll_counts_hidden_and_total_tickets() {
    let hidden = HashMap::from([("org.kde.kate".into(), 2)]);
    let apps = vec![
        AppStatus {
            id: "org.kde.kate".into(),
            unlocked: true,
            configured_paths: Vec::new(),
            effective_paths: Vec::new(),
        },
        AppStatus {
            id: "org.kde.ark".into(),
            unlocked: false,
            configured_paths: Vec::new(),
            effective_paths: Vec::new(),
        },
    ];
    // shisad offline: leave the last value alone.
    assert_eq!(ticket_poll(&hidden, true, None), TicketPoll::Skip);
    // A read counts both the concealed and the total ticketed apps.
    assert_eq!(
        ticket_poll(&hidden, false, Some(Ok(apps.clone()))),
        TicketPoll::Confirmed(TicketCounts {
            hidden: 1,
            total: 1
        })
    );
    // With nothing concealed, a read still reports the ticket that keeps
    // a launch password-free.
    assert_eq!(
        ticket_poll(&HashMap::new(), false, Some(Ok(apps))),
        TicketPoll::Confirmed(TicketCounts {
            hidden: 0,
            total: 1
        })
    );
    // A failed or missing read must not claim the password is needed.
    assert_eq!(
        ticket_poll(
            &hidden,
            false,
            Some(Err(zbus::Error::Failure("offline".into())))
        ),
        TicketPoll::Unconfirmed
    );
    assert_eq!(ticket_poll(&hidden, false, None), TicketPoll::Unconfirmed);
}

#[test]
fn the_ticket_poll_stops_only_after_a_confirmed_empty_state() {
    let hidden = HashMap::from([("org.kde.kate".into(), 1)]);
    // A concealed window always needs a read, even with no ticket.
    assert!(needs_ticket_poll(&hidden, Some(TicketCounts::default())));
    // An unconfirmed count is not zero.
    assert!(needs_ticket_poll(&HashMap::new(), None));
    // A valid ticket needs reads until it expires.
    assert!(needs_ticket_poll(
        &HashMap::new(),
        Some(TicketCounts {
            hidden: 0,
            total: 1
        })
    ));
    // Only a confirmed empty state lets the two-second read stop.
    assert!(!needs_ticket_poll(
        &HashMap::new(),
        Some(TicketCounts::default())
    ));
}

fn tray_without_hidden() -> TrayState {
    let (actions, _requests) = tray_action_channel();
    TrayState {
        hidden_windows: Default::default(),
        ticketed: Some(TicketCounts::default()),
        protected_count: 1,
        has_folders: false,
        last_lock: None,
        refusals: LockRefusalSummary::default(),
        offline: false,
        ticket_grants: Default::default(),
        language: Language::ZhCn,
        actions,
    }
}

#[test]
fn a_hidden_report_publishes_its_ticket_counts_in_the_same_update() {
    let mut tray = tray_without_hidden();
    let counts = HashMap::from([("org.kde.motrix".into(), 1)]);
    // The focus-loss hide kept the ticket, so the ring goes from green
    // straight to amber instead of showing the unconfirmed blue first.
    assert!(apply_hidden_windows(
        &mut tray,
        (1, 1),
        counts.clone(),
        Some(TicketCounts {
            hidden: 1,
            total: 1,
        })
    ));
    assert_eq!(tray.icon_name(), RESTORABLE_ICON);
    // A report that could not be matched to tickets keeps the fallback,
    // and a stale report changes nothing.
    assert!(apply_hidden_windows(
        &mut tray,
        (1, 2),
        counts.clone(),
        None
    ));
    assert_eq!(tray.icon_name(), LOCKED_ICON);
    assert!(!apply_hidden_windows(
        &mut tray,
        (1, 1),
        counts,
        Some(TicketCounts {
            hidden: 1,
            total: 1,
        })
    ));
    assert_eq!(tray.icon_name(), LOCKED_ICON);
}

#[test]
fn a_ticket_grant_holds_the_previous_color_until_its_window_returns() {
    let mut tray = tray_without_hidden();
    let counts = HashMap::from([("org.kde.motrix".into(), 1), ("org.kde.okular".into(), 1)]);
    // The locked blue before the user authenticates the restore.
    apply_hidden_windows(
        &mut tray,
        (1, 1),
        counts.clone(),
        Some(TicketCounts {
            hidden: 0,
            total: 0,
        }),
    );
    assert_eq!(tray.icon_name(), LOCKED_ICON);
    hold_ticket_grant(&mut tray, "org.kde.motrix", Instant::now());
    // The grant's read would count the app as amber, but KWin still
    // reports its window hidden.
    apply_ticket_poll(
        &mut tray,
        TicketPoll::Confirmed(TicketCounts {
            hidden: 1,
            total: 1,
        }),
    );
    assert_eq!(tray.icon_name(), LOCKED_ICON);
    // Once Motrix returns, its ticket turns half the ring amber while Okular
    // stays hidden and requires authentication.
    apply_hidden_windows(
        &mut tray,
        (1, 2),
        HashMap::from([("org.kde.okular".into(), 1)]),
        Some(TicketCounts {
            hidden: 0,
            total: 1,
        }),
    );
    assert!(tray.ticket_grants.is_empty());
    assert_eq!(tray.icon_name(), "shisa-tray-mixed-4-symbolic");
    apply_ticket_poll(&mut tray, TicketPoll::Confirmed(TicketCounts::default()));
    assert_eq!(tray.icon_name(), LOCKED_ICON);
}

#[test]
fn an_expired_ticket_grant_stops_holding_the_color() {
    let mut tray = tray_without_hidden();
    let counts = HashMap::from([("org.kde.motrix".into(), 1)]);
    apply_hidden_windows(
        &mut tray,
        (1, 1),
        counts,
        Some(TicketCounts {
            hidden: 0,
            total: 0,
        }),
    );
    // The window never came back. The hold expires instead of freezing
    // the color forever.
    tray.ticket_grants.insert(
        "org.kde.motrix".into(),
        Instant::now() - Duration::from_secs(1),
    );
    apply_ticket_poll(
        &mut tray,
        TicketPoll::Confirmed(TicketCounts {
            hidden: 1,
            total: 1,
        }),
    );
    assert_eq!(tray.icon_name(), RESTORABLE_ICON);
}

#[test]
fn a_confirmed_drop_bypasses_a_pending_ticket_grant() {
    let mut tray = tray_without_hidden();
    let counts = HashMap::from([("org.kde.motrix".into(), 1), ("org.kde.okular".into(), 1)]);
    apply_hidden_windows(
        &mut tray,
        (1, 1),
        counts,
        Some(TicketCounts {
            hidden: 1,
            total: 2,
        }),
    );
    assert_eq!(tray.icon_name(), "shisa-tray-mixed-5-symbolic");
    hold_ticket_grant(&mut tray, "org.kde.motrix", Instant::now());
    // The grant's own read is held back.
    apply_ticket_poll(
        &mut tray,
        TicketPoll::Confirmed(TicketCounts {
            hidden: 2,
            total: 2,
        }),
    );
    assert_eq!(tray.icon_name(), "shisa-tray-mixed-5-symbolic");
    // A lock revokes every ticket before the granted window returns. The
    // confirmed drop must reach the ring at once, not after the hold.
    apply_ticket_poll(
        &mut tray,
        TicketPoll::Confirmed(TicketCounts {
            hidden: 0,
            total: 0,
        }),
    );
    assert_eq!(tray.icon_name(), LOCKED_ICON);
}

#[test]
fn a_revoked_ticket_cancels_its_grant_hold() {
    let mut tray = tray_without_hidden();
    let counts = HashMap::from([("org.kde.motrix".into(), 1)]);
    apply_hidden_windows(
        &mut tray,
        (1, 1),
        counts,
        Some(TicketCounts {
            hidden: 0,
            total: 0,
        }),
    );
    apply_state_change(&mut tray, "org.kde.motrix", true, Instant::now());
    assert_eq!(tray.ticket_grants.len(), 1);
    apply_state_change(&mut tray, "org.kde.motrix", false, Instant::now());
    assert!(tray.ticket_grants.is_empty());
    // With the hold gone, the next read applies.
    apply_ticket_poll(
        &mut tray,
        TicketPoll::Confirmed(TicketCounts {
            hidden: 1,
            total: 1,
        }),
    );
    assert_eq!(tray.icon_name(), RESTORABLE_ICON);
}

fn report(matched: u32, hidden: u32, missed: &[(&str, u32)]) -> WindowReport {
    WindowReport {
        matched,
        hidden,
        missed: missed
            .iter()
            .map(|(app, count)| ((*app).to_string(), *count))
            .collect(),
    }
}

#[test]
fn the_notification_summary_matches_the_cli_for_the_same_lock_report() {
    let reports = [
        lock_report(1, Ok(report(0, 0, &[]))),
        lock_report(2, Ok(report(2, 2, &[]))),
        lock_report(3, Ok(report(3, 2, &[("shisa.test.missing", 1)]))),
        lock_report(4, Ok(report(2, 1, &[]))),
        lock_report(5, Err(NoReport::Unconfirmed)),
        lock_report(0, Err(NoReport::NoWindowLayer)),
    ];
    for report in &reports {
        for language in [Language::ZhCn, Language::En] {
            let notification =
                lock_notification(report, language, notifications::Coverage::Disabled, || true);
            assert_eq!(notification.summary, lock_report_text(report, language));
        }
    }
    assert_eq!(
        lock_notification(
            &reports[1],
            Language::ZhCn,
            notifications::Coverage::Complete,
            || true
        )
        .summary,
        "已锁定。已隐藏 2 个窗口。"
    );
    assert_eq!(
        lock_notification(
            &reports[1],
            Language::En,
            notifications::Coverage::Complete,
            || true
        )
        .summary,
        "Locked. Hid 2 windows."
    );
}

#[test]
fn a_lock_report_carries_the_status_and_counts() {
    let full = Ok(report(2, 2, &[]));
    assert_eq!(
        lock_report(7, full),
        WindowLockReport {
            status: LOCK_CONFIRMED,
            generation: 7,
            matched: 2,
            hidden: 2,
            missed: Vec::new(),
        }
    );

    let partial = Ok(report(3, 2, &[("org.kde.kate", 1)]));
    assert_eq!(
        lock_report(8, partial),
        WindowLockReport {
            status: LOCK_PARTIAL,
            generation: 8,
            matched: 3,
            hidden: 2,
            missed: vec![("org.kde.kate".to_string(), 1)],
        }
    );

    assert_eq!(
        lock_report(9, Err(NoReport::Unconfirmed)),
        WindowLockReport {
            status: LOCK_UNCONFIRMED,
            generation: 9,
            matched: 0,
            hidden: 0,
            missed: Vec::new(),
        }
    );
    assert_eq!(
        lock_report(10, Ok(report(2, 1, &[]))),
        WindowLockReport {
            status: LOCK_UNCONFIRMED,
            generation: 10,
            matched: 2,
            hidden: 1,
            missed: Vec::new(),
        }
    );
    assert_eq!(
        lock_report(0, Err(NoReport::NoWindowLayer)),
        WindowLockReport {
            status: LOCK_NO_LAYER,
            generation: 0,
            matched: 0,
            hidden: 0,
            missed: Vec::new(),
        }
    );
}

#[test]
fn the_dnd_hint_follows_a_lock_that_hid_something() {
    use notifications::Coverage::*;
    let full = lock_report(1, Ok(report(2, 2, &[])));
    let text = |coverage| lock_notification(&full, Language::ZhCn, coverage, || true);
    assert!(text(Disabled).summary.contains("已隐藏 2"));
    assert!(text(Disabled).hint.unwrap().contains("可开启勿扰"));
    assert!(text(Partial).hint.unwrap().contains("通知历史"));
    assert!(text(Unconfirmed).hint.unwrap().contains("可能仍然可见"));
    assert!(text(Complete).hint.is_none());
    assert!(
        lock_notification(&full, Language::En, Disabled, || false)
            .hint
            .is_none()
    );

    let none = lock_report(2, Ok(report(0, 0, &[])));
    assert!(
        lock_notification(&none, Language::ZhCn, Disabled, || unreachable!())
            .hint
            .is_none()
    );
}

#[test]
fn only_missing_display_vars_are_copied() {
    let variables = vec![
        "WAYLAND_DISPLAY=wayland-1".to_string(),
        "DISPLAY=:0".to_string(),
        "XAUTHORITY=/run/user/1000/xauth".to_string(),
        "LANG=zh_CN.UTF-8".to_string(),
    ];
    let picked = select_display_vars(variables, |key| key == "WAYLAND_DISPLAY");
    assert_eq!(
        picked,
        vec![
            ("DISPLAY".to_string(), ":0".to_string()),
            ("XAUTHORITY".to_string(), "/run/user/1000/xauth".to_string()),
        ]
    );
}

// Meaningful only in a desktop session: it checks that the user manager's
// exported environment reaches the settings process. Without a user
// manager (CI containers have none) there is nothing to observe, and with
// an exported WAYLAND_DISPLAY there is nothing to copy. Run it with:
//   env -u WAYLAND_DISPLAY -u DISPLAY cargo test -p shisa-agent manager
#[test]
fn the_manager_supplies_wayland_display_when_the_agent_lacks_it() {
    let variables = manager_environment();
    let manager_exports_it = variables
        .iter()
        .any(|entry| entry.starts_with("WAYLAND_DISPLAY="));
    if env::var_os("WAYLAND_DISPLAY").is_some() || !manager_exports_it {
        return;
    }
    let picked = select_display_vars(variables, |key| env::var_os(key).is_some());
    assert!(
        picked.iter().any(|(key, _)| key == "WAYLAND_DISPLAY"),
        "the user manager did not report WAYLAND_DISPLAY: {picked:?}"
    );
}

#[test]
fn a_complete_environment_gets_nothing() {
    let variables = vec!["WAYLAND_DISPLAY=wayland-1".to_string()];
    assert!(select_display_vars(variables, |_| true).is_empty());
}

#[test]
fn complete_display_env_skips_manager_query() {
    let mut queried = false;
    let missing = missing_display_env(
        |_| true,
        || {
            queried = true;
            vec!["WAYLAND_DISPLAY=wayland-1".to_string()]
        },
    );
    assert!(missing.is_empty());
    assert!(!queried);

    let mut queried_when_missing = false;
    let missing = missing_display_env(
        |key| key != "WAYLAND_DISPLAY",
        || {
            queried_when_missing = true;
            vec![
                "WAYLAND_DISPLAY=wayland-1".to_string(),
                "DISPLAY=:0".to_string(),
            ]
        },
    );
    assert!(queried_when_missing);
    assert_eq!(
        missing,
        vec![("WAYLAND_DISPLAY".to_string(), "wayland-1".to_string())]
    );
}

#[test]
fn the_tray_tooltip_shows_post_lock_refusals_when_online() {
    let mut tray = tray_without_hidden();
    tray.refusals = LockRefusalSummary {
        generation: 1,
        count: 2,
        app_ids: vec!["com.tencent.WeChat".into(), "org.telegram.desktop".into()],
        app_names: vec!["WeChat".into(), "Telegram".into()],
    };
    assert!(
        tray.tool_tip()
            .description
            .contains("上次锁定后有 2 次被拒绝的访问：WeChat、Telegram")
    );
    tray.language = Language::En;
    assert!(
        tray.tool_tip()
            .description
            .contains("2 refused attempts since last lock: WeChat, Telegram")
    );
    // Offline trays must not claim stale refusal counts from a daemon
    // that is no longer reachable.
    tray.offline = true;
    assert!(!tray.tool_tip().description.contains("refused"));
}

#[test]
fn sync_refusals_caches_names_preserves_on_error_and_clears_on_reset() {
    let tray = Mutex::new(tray_without_hidden());
    let ticket_sync = Mutex::new(());
    let mut resolves = 0;

    sync_refusals(
        &tray,
        &ticket_sync,
        || {
            Some(LockRefusalReport {
                generation: 1,
                count: 1,
                app_ids: vec!["wechat".into()],
            })
        },
        |ids| {
            resolves += 1;
            ids.iter().map(|id| id.to_uppercase()).collect()
        },
    );
    assert_eq!(resolves, 1);
    assert_eq!(tray.lock().unwrap().refusals.app_names, vec!["WECHAT"]);

    // Same generation, count and apps: no redundant name resolution.
    sync_refusals(
        &tray,
        &ticket_sync,
        || {
            Some(LockRefusalReport {
                generation: 1,
                count: 1,
                app_ids: vec!["wechat".into()],
            })
        },
        |_| {
            resolves += 1;
            Vec::new()
        },
    );
    assert_eq!(resolves, 1);

    // Count increased for the same app list: keep resolved names without
    // walking desktop entries again.
    sync_refusals(
        &tray,
        &ticket_sync,
        || {
            Some(LockRefusalReport {
                generation: 1,
                count: 2,
                app_ids: vec!["wechat".into()],
            })
        },
        |_| {
            resolves += 1;
            Vec::new()
        },
    );
    assert_eq!(resolves, 1);
    assert_eq!(tray.lock().unwrap().refusals.count, 2);
    assert_eq!(tray.lock().unwrap().refusals.app_names, vec!["WECHAT"]);

    // Transient bus error keeps the last known summary instead of clearing it.
    sync_refusals(
        &tray,
        &ticket_sync,
        || None,
        |_| {
            resolves += 1;
            Vec::new()
        },
    );
    assert_eq!(tray.lock().unwrap().refusals.count, 2);

    // A new global lock resets the summary to zero.
    sync_refusals(
        &tray,
        &ticket_sync,
        || {
            Some(LockRefusalReport {
                generation: 2,
                count: 0,
                app_ids: Vec::new(),
            })
        },
        |_| {
            resolves += 1;
            Vec::new()
        },
    );
    assert_eq!(resolves, 1);
    assert_eq!(tray.lock().unwrap().refusals.count, 0);
    assert!(tray.lock().unwrap().refusals.app_names.is_empty());
}

use super::{
    Action, LOCKED_ICON, OFFLINE_ICON, RESTORABLE_ICON, TrayState, mixed_ring_icon,
    mixed_ring_step, text,
};
use ksni::menu::{MenuItem, StandardItem};
use ksni::{Category, Status, Tray};
use shisa_core::i18n::{Language, lock_refusals_text};
use tracing::warn;

impl Tray for TrayState {
    fn id(&self) -> String {
        "shisa-agent".into()
    }

    fn title(&self) -> String {
        "Shisa".into()
    }

    fn category(&self) -> Category {
        Category::SystemServices
    }

    fn status(&self) -> Status {
        if self.offline {
            Status::NeedsAttention
        } else {
            Status::Active
        }
    }

    fn icon_name(&self) -> String {
        if self.offline {
            return OFFLINE_ICON.into();
        }
        if let Some(counts) = self.ticketed
            && let Some(step) = mixed_ring_step(self.locked_app_count(counts), counts.total)
        {
            return mixed_ring_icon(step);
        }
        match self.ticketed {
            Some(counts) if counts.total > 0 => RESTORABLE_ICON,
            _ if self.hidden_count() > 0 => LOCKED_ICON,
            Some(_) => "shisa-tray-symbolic",
            None => RESTORABLE_ICON,
        }
        .into()
    }

    fn attention_icon_name(&self) -> String {
        OFFLINE_ICON.into()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let mut description = if self.offline {
            text(
                self.language,
                "shisad 不在线，保护暂停",
                "shisad is offline, protection paused",
            )
            .to_string()
        } else {
            match (self.protected_count, self.language) {
                (1, Language::ZhCn) => "1 个应用受保护".to_string(),
                (count, Language::ZhCn) => format!("{count} 个应用受保护"),
                (1, Language::En) => "1 app protected".to_string(),
                (count, Language::En) => format!("{count} apps protected"),
            }
        };
        if let Some(last_lock) = &self.last_lock {
            description.push_str(&match self.language {
                Language::ZhCn => format!("\n上次上锁：{last_lock}"),
                Language::En => format!("\nLast lock: {last_lock}"),
            });
        }
        if !self.offline
            && let Some(refusals) =
                lock_refusals_text(self.refusals.count, &self.refusals.app_names, self.language)
        {
            description.push('\n');
            description.push_str(&refusals);
        }
        let hidden = self.hidden_count();
        if hidden > 0 {
            description.push_str(&match (hidden, self.language) {
                (1, Language::ZhCn) => "\nShisa 已隐藏 1 个窗口".to_string(),
                (hidden, Language::ZhCn) => format!("\nShisa 已隐藏 {hidden} 个窗口"),
                (1, Language::En) => "\nShisa hid 1 window".to_string(),
                (hidden, Language::En) => format!("\nShisa hid {hidden} windows"),
            });
            match self.ticketed {
                Some(counts) if counts.hidden > 0 => {
                    description.push_str(&match (counts.hidden, self.language) {
                        (1, Language::ZhCn) => "\n其中 1 个应用可免密还原".to_string(),
                        (counts, Language::ZhCn) => format!("\n其中 {counts} 个应用可免密还原"),
                        (1, Language::En) => {
                            "\n1 app can restore without the app-lock password".to_string()
                        }
                        (counts, Language::En) => {
                            format!("\n{counts} apps can restore without the app-lock password")
                        }
                    });
                }
                Some(_) => {
                    description.push_str(text(
                        self.language,
                        "\n恢复需要应用锁密码",
                        "\nRestoring asks for the app-lock password",
                    ));
                }
                // `None` means no daemon read has confirmed the ticket state.
                // Saying the password is required would turn an unknown state
                // into a claim the tray cannot support.
                None => {
                    description.push_str(text(
                        self.language,
                        "\n还原凭证状态未确认",
                        "\nThe restore ticket state is unconfirmed",
                    ));
                }
            }
            if let Some(counts) = self.ticketed {
                let others = counts.total.saturating_sub(counts.hidden);
                if others > 0 {
                    description.push_str(&match (others, self.language) {
                        (1, Language::ZhCn) => {
                            "\n另有 1 个应用可在宽限期内免密启动".to_string()
                        }
                        (others, Language::ZhCn) => {
                            format!("\n另有 {others} 个应用可在宽限期内免密启动")
                        }
                        (1, Language::En) => {
                            "\n1 more app can launch without the app-lock password in its grace period"
                                .to_string()
                        }
                        (others, Language::En) => {
                            format!(
                                "\n{others} more apps can launch without the app-lock password in their grace period"
                            )
                        }
                    });
                }
            }
        } else {
            match self.ticketed {
                Some(counts) if counts.total > 0 => {
                    description.push_str(&match (counts.total, self.language) {
                        (1, Language::ZhCn) => {
                            "\n1 个应用可在宽限期内免密启动".to_string()
                        }
                        (counts, Language::ZhCn) => {
                            format!("\n{counts} 个应用可在宽限期内免密启动")
                        }
                        (1, Language::En) => {
                            "\n1 app can launch without the app-lock password in its grace period"
                                .to_string()
                        }
                        (counts, Language::En) => {
                            format!(
                                "\n{counts} apps can launch without the app-lock password in their grace period"
                            )
                        }
                    });
                }
                // No concealed window and no confirmed read. The ring stays
                // out of the safe state, and the tooltip says why.
                None => {
                    description.push_str(text(
                        self.language,
                        "\n免密状态未确认",
                        "\nThe password-free state is unconfirmed",
                    ));
                }
                Some(_) => {}
            }
        }
        ksni::ToolTip {
            icon_name: self.icon_name(),
            title: "Shisa".into(),
            description,
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        if let Err(error) = self.actions.send(Action::OpenRestore) {
            warn!("tray: {error}");
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        use ksni::menu::MenuItem::Separator;
        let send = |action: fn() -> Action| -> Box<dyn Fn(&mut TrayState) + Send> {
            let actions = self.actions.clone();
            Box::new(move |_this: &mut TrayState| {
                if let Err(error) = actions.send(action()) {
                    warn!("tray: {error}");
                }
            })
        };
        // A disabled row that only says "Lock protected apps" leaves the
        // reason to the tooltip. The menu is read on its own, so the reason
        // belongs in the label.
        let lock_label = if self.offline {
            text(
                self.language,
                "锁定受保护应用（离线）",
                "Lock protected apps (offline)",
            )
        } else if self.protected_count == 0 {
            text(self.language, "没有受保护的应用", "No protected apps")
        } else {
            text(self.language, "锁定受保护应用", "Lock protected apps")
        };
        vec![
            StandardItem {
                label: text(self.language, "恢复窗口…", "Restore windows…").into(),
                activate: send(|| Action::OpenRestore),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: lock_label.into(),
                enabled: !self.offline && self.protected_count > 0,
                activate: send(|| Action::LockAll),
                ..Default::default()
            }
            .into(),
            Separator,
            StandardItem {
                label: text(self.language, "打开设置", "Open settings").into(),
                activate: send(|| Action::OpenSettings),
                ..Default::default()
            }
            .into(),
        ]
    }
}

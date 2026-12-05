pub(super) fn redact_line(line: &str, user: &str, home: &str, host: &str) -> String {
    let mut line = line.to_owned();
    if let Some((start, end)) = journal_host(&line) {
        line.replace_range(start..end, "<host>");
    }
    for prefix in [
        "shisad::load: keeping the previous policy of ",
        "shisad::load: ",
    ] {
        mask_after(&mut line, prefix, "<user>", |value| {
            let name = value.split_once(": ").map_or(value, |(name, _)| name);
            if name.chars().all(is_identity_char) {
                name.len()
            } else {
                0
            }
        });
    }
    mask_after(&mut line, "/etc/shisa/users/", "<user>", |value| {
        value[..value
            .find(|ch| !is_identity_char(ch))
            .unwrap_or(value.len())]
            .strip_suffix(".toml")
            .map_or(0, str::len)
    });
    if home.starts_with('/') && home != "/" {
        mask_identity(&mut line, home.trim_end_matches('/'), "$HOME");
    }
    mask_after(&mut line, "/home/", "$HOME", |value| {
        value
            .find(|ch| !is_identity_char(ch))
            .unwrap_or(value.len())
    });
    for prefix in ["uid=", "/run/user/"] {
        mask_after(&mut line, prefix, "<uid>", |value| {
            value
                .find(|ch: char| !ch.is_ascii_digit())
                .unwrap_or(value.len())
        });
    }
    mask_identity(&mut line, host, "<host>");
    mask_identity(&mut line, user, "<user>");
    line
}

fn is_identity_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '.' | '-' | '_')
}

fn mask_after(line: &mut String, prefix: &str, replacement: &str, length: impl Fn(&str) -> usize) {
    let mut start = 0;
    while let Some(offset) = line[start..].find(prefix) {
        let prefix_start = start + offset;
        start = prefix_start + prefix.len();
        if line[..prefix_start].ends_with(is_identity_char) {
            continue;
        }
        let length = length(&line[start..]);
        if length != 0 {
            let mut value_start = start;
            if prefix == "/home/" {
                value_start = prefix_start;
            }
            line.replace_range(value_start..start + length, replacement);
            start = value_start + replacement.len();
        }
    }
}

fn mask_identity(line: &mut String, identity: &str, replacement: &str) {
    if identity.is_empty() {
        return;
    }
    let mut start = 0;
    while let Some(offset) = line[start..].find(identity) {
        let value_start = start + offset;
        start = value_start + identity.len();
        let before = &line[..value_start];
        let after = &line[start..];
        let field = before.trim_end_matches(['\'', '"']);
        if before.ends_with(|ch| is_identity_char(ch) || matches!(ch, '<' | '$'))
            || after.starts_with(|ch| is_identity_char(ch) || ch == '=')
            || field.ends_with("app=")
            || field.ends_with("outcome=")
        {
            continue;
        }
        line.replace_range(value_start..start, replacement);
        start = value_start + replacement.len();
    }
}

fn journal_host(line: &str) -> Option<(usize, usize)> {
    let mut words = line.split_ascii_whitespace();
    let month = words.next()?;
    let day = words.next()?;
    let time = words.next()?;
    let host = words.next()?;
    let source = words.next()?;
    if ![
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .contains(&month)
        || day
            .parse::<u8>()
            .ok()
            .is_none_or(|day| !(1..=31).contains(&day))
        || time.len() != 8
        || !time
            .split(':')
            .all(|part| part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_digit()))
        || !source.ends_with(':')
    {
        return None;
    }
    let start = host.as_ptr() as usize - line.as_ptr() as usize;
    Some((start, start + host.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redact(line: &str) -> String {
        redact_line(line, "alice", "/mnt/accounts/alice", "laptop.example")
    }

    #[test]
    fn hides_usernames_from_load_messages_and_policy_paths() {
        assert_eq!(
            redact(" INFO shisad::load: alice: 4 protected apps"),
            " INFO shisad::load: <user>: 4 protected apps"
        );
        assert_eq!(
            redact(
                " WARN shisad::load: bob: com.tencent.wechat has no usable path, it covers nothing"
            ),
            " WARN shisad::load: <user>: com.tencent.wechat has no usable path, it covers nothing"
        );
        assert_eq!(
            redact(" WARN shisad::load: keeping the previous policy of bob"),
            " WARN shisad::load: keeping the previous policy of <user>"
        );
        assert_eq!(
            redact("[problem] shisad could not read /etc/shisa/users/bob.toml"),
            "[problem] shisad could not read /etc/shisa/users/<user>.toml"
        );
        assert_eq!(redact("user=alice"), "user=<user>");
    }

    #[test]
    fn hides_uid_fields_and_runtime_directories() {
        assert_eq!(
            redact("DEBUG shisad::bus: tickets cleared uid=1000 app=com.tencent.wechat pid=1000"),
            "DEBUG shisad::bus: tickets cleared uid=<uid> app=com.tencent.wechat pid=1000"
        );
        assert_eq!(
            redact(
                "WARN shisa_agent::window: window snapshots: /run/user/1000/shisa/window-snapshots.json: error"
            ),
            "WARN shisa_agent::window: window snapshots: /run/user/<uid>/shisa/window-snapshots.json: error"
        );
    }

    #[test]
    fn hides_default_and_custom_home_paths() {
        assert_eq!(
            redact(
                "window snapshots: /mnt/accounts/alice/with spaces/window-snapshots.json: error"
            ),
            "window snapshots: $HOME/with spaces/window-snapshots.json: error"
        );
        assert_eq!(
            redact("cannot mark /home/bob/.local/bin/app: error"),
            "cannot mark $HOME/.local/bin/app: error"
        );
    }

    #[test]
    fn hides_journal_host_even_if_it_changed_this_boot() {
        assert_eq!(
            redact(
                "Dec  5 12:34:56 old-host shisad[1000]: INFO shisad::bus: serving on the system bus"
            ),
            "Dec  5 12:34:56 <host> shisad[1000]: INFO shisad::bus: serving on the system bus"
        );
        assert_eq!(redact("host=laptop.example"), "host=<host>");
    }

    #[test]
    fn leaves_other_bytes_and_desktop_ids_intact() {
        let line = "  正常\tapp=com.alice.chat app=alice app=\"laptop.example\" outcome=alice path=/opt/home/bin 有效  ";
        assert_eq!(redact(line).as_bytes(), line.as_bytes());
    }
}

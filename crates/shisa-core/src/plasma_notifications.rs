//! Application groups in Plasma's per-user notification configuration.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::desktop::Env;
use crate::files::read_small_text;

pub const CONFIG_FILE: &str = "plasmanotifyrc";
const MAX_CONFIG_SIZE: u64 = 1024 * 1024;

pub type Groups = BTreeMap<String, BTreeMap<String, String>>;

/// Desktop IDs that Plasma has recorded as notification sources. Missing or
/// unreadable configuration leaves matching unconfirmed.
pub fn recognized_apps() -> BTreeSet<String> {
    read_recognized_apps(&Env::current().config_home)
}

fn read_recognized_apps(config_home: &Path) -> BTreeSet<String> {
    if !config_home.is_absolute() {
        return BTreeSet::new();
    }
    let Ok(text) = read_small_text(&config_home.join(CONFIG_FILE), MAX_CONFIG_SIZE, |_, _| {
        Ok(())
    }) else {
        return BTreeSet::new();
    };
    application_groups(&text)
        .into_iter()
        .filter(|(_, entries)| {
            entries.get("Seen").is_some_and(|value| value == "true")
                && !entries.keys().any(|key| key.starts_with("Seen["))
        })
        .map(|(app, _)| app)
        .collect()
}

pub fn plain_group_name(app: &str) -> bool {
    !app.is_empty() && !app.contains(['[', ']', '\\']) && !app.chars().any(char::is_control)
}

pub fn application_groups(text: &str) -> Groups {
    config_groups(text)
        .into_iter()
        .filter_map(|(group, entries)| {
            let app = group.strip_prefix("Applications\x1d")?;
            plain_group_name(app).then(|| (app.to_owned(), entries))
        })
        .collect()
}

pub fn config_groups(text: &str) -> Groups {
    let mut groups = Groups::new();
    let mut current = String::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(header) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            current = header
                .strip_suffix("][$i")
                .unwrap_or(header)
                .replace("][", "\x1d");
            continue;
        }
        let (key, value) = match line.split_once('=') {
            Some(entry) => entry,
            None if line.ends_with("[$d]") => (line, ""),
            None => continue,
        };
        groups
            .entry(current.clone())
            .or_default()
            .insert(key.trim().to_owned(), value.trim().to_owned());
    }
    groups
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn recognition_requires_seen_in_the_exact_application_group() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join(CONFIG_FILE);
        assert!(read_recognized_apps(dir.path()).is_empty());
        fs::write(
            &config,
            concat!(
                "[Applications][org.kde.kate]\r\n Seen = true\r\n",
                "[Applications][chat]\nShowPopups=false\n",
                "[Applications][mail]\nSeen=false\n",
                "[Applications][browser]\n# Seen=true\n",
                "[Applications][files]\nSeen=true\nSeen[$d]\n",
                "[Applications][other][subgroup]\nSeen=true\n",
                "[Services][chat]\nSeen=true\n",
            ),
        )
        .unwrap();
        assert_eq!(
            read_recognized_apps(dir.path()),
            BTreeSet::from(["org.kde.kate".into()])
        );
        fs::write(config, [0xff]).unwrap();
        assert!(read_recognized_apps(dir.path()).is_empty());
    }
}

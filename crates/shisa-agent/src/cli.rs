//! CLI subcommand parsing for `shisa-agent`.

/// What the process arguments ask for. The agent has no argument of its own,
/// so an unknown one must stop here instead of starting a tray that could
/// take the window bus name from the real agent.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Agent,
    Notifications(Vec<String>),
    RecentFiles(Vec<String>),
    Usage,
}

pub(crate) const USAGE: &str = "Usage: shisa-agent\n       shisa-agent notifications status [--format=toml]\n       shisa-agent notifications reset --apply\n       shisa-agent recent-files sync\n       shisa-agent recent-files status --format=toml";

/// Split the arguments before any connection is opened. `None` for the
/// program name is already consumed by the caller. Everything that is not
/// `notifications` or `recent-files` becomes `Usage`, never the agent:
/// `shisa-agent --help` once started a second tray that took over the window
/// bus name.
pub(crate) fn parse_mode(
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> std::io::Result<Mode> {
    match args.next() {
        None => Ok(Mode::Agent),
        Some(command) if command == "notifications" || command == "recent-files" => {
            let recent = command == "recent-files";
            let options = args
                .map(|arg| {
                    arg.into_string()
                        .map_err(|_| std::io::Error::other("arguments must be UTF-8"))
                })
                .collect::<std::io::Result<Vec<_>>>()?;
            if recent {
                Ok(Mode::RecentFiles(options))
            } else {
                Ok(Mode::Notifications(options))
            }
        }
        Some(_) => Ok(Mode::Usage),
    }
}

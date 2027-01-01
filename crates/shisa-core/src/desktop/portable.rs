//! Portable sandbox configuration lookup and target binary resolution.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use super::exec::{canonical_file, exec_lines, portable_conf, split_exec};
use super::scan::{all_desktop_files, is_hidden};
use super::{Env, MAX_SCAN_BYTES};

/// Portable configs read during one scan, keyed by the value of
/// `PORTABLE_CONF`. `None` means the config or the target it names could not
/// be used. The byte budget keeps a user directory full of Portable entries
/// from making shisad read without bound.
#[derive(Debug, Default)]
pub(super) struct PortableEntries {
    by_conf: HashMap<String, Option<PathBuf>>,
    bytes: usize,
}

impl PortableEntries {
    pub(super) fn target(&self, conf: &str) -> Option<PathBuf> {
        self.by_conf.get(conf).cloned().flatten()
    }

    pub(super) fn ensure(&mut self, conf: &str, env: &Env) {
        if self.by_conf.contains_key(conf) {
            return;
        }
        if self.bytes >= MAX_SCAN_BYTES {
            self.by_conf.insert(conf.to_string(), None);
            return;
        }
        let entry = read_portable_target(conf, env, &mut self.bytes);
        self.by_conf.insert(conf.to_string(), entry);
    }
}

/// Read the Portable configuration `conf` selects. `conf` is an app id looked
/// up in `portable_roots` or an absolute path to a config file. This mirrors
/// Portable's precedence.
fn read_portable_config(conf: &str, env: &Env) -> Option<String> {
    let path = Path::new(conf);
    if path.is_absolute() {
        return env.read(path).ok();
    }
    // A relative path is interpreted against Portable's working directory,
    // which the resolver does not know.
    if !single_component(conf) {
        return None;
    }
    for root in &env.portable_roots {
        match env.read(&root.join(conf).join("config.toml")) {
            Ok(text) => return Some(text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            // Portable selects the first config that exists and then fails if
            // it cannot parse it, instead of falling through.
            Err(_) => return None,
        }
    }
    None
}

/// Read the target Portable starts for `conf`.
fn read_portable_target(conf: &str, env: &Env, bytes: &mut usize) -> Option<PathBuf> {
    let text = read_portable_config(conf, env)?;
    *bytes += text.len();
    let id_hint = (!Path::new(conf).is_absolute()).then_some(conf);
    let PortableConfig { metadata, exec } = toml::from_str::<PortableConfig>(&text).ok()?;
    let app_id = metadata
        .as_ref()
        .and_then(|metadata| metadata.app_id.as_deref())
        .or(id_hint)?;
    let exec = exec?;
    let target = exec.target?;
    portable_target_file(&target, app_id, exec.overlay, env)
}

/// The Portable sandbox id whose controller serves `app_id` on the session
/// bus. None when the desktop entry does not invoke Portable or the selected
/// config cannot be read. A renamed desktop entry can select a config with a
/// different `metadata.appID`, so this is not always the desktop id.
pub fn portable_sandbox_id(app_id: &str, env: &Env) -> Option<String> {
    let (_, desktop) = all_desktop_files(env)
        .into_iter()
        .find(|(id, _)| id == app_id)?;
    let text = env.read(&desktop).ok()?;
    if is_hidden(&text) {
        return None;
    }
    let conf = exec_lines(&text)
        .into_iter()
        .find_map(|exec| portable_conf(&split_exec(&exec)))?;
    let config: PortableConfig = toml::from_str(&read_portable_config(&conf, env)?).ok()?;
    let id = config.metadata?.app_id?;
    single_component(&id).then_some(id)
}

fn portable_target_file(target: &str, app_id: &str, overlay: bool, env: &Env) -> Option<PathBuf> {
    if target.is_empty() || target.contains('\0') {
        return None;
    }
    // Marking Portable's own runtime would gate every sandbox and still
    // leave the configured target unmarked.
    let markable = |file: Option<PathBuf>| {
        file.filter(|file| file.file_name().is_none_or(|name| name != "portable"))
    };
    let path = Path::new(target);
    if path.is_absolute() {
        // Portable's /usr/bin is an overlay, and the app-private bin layer
        // sits above the host directory. An absolute target under /usr/bin
        // starts the private file when it exists, just like a bare name.
        if overlay
            && let Ok(rest) = path.strip_prefix("/usr/bin")
            && let Some(private) = portable_private_file(app_id, rest, env)
        {
            return markable(canonical_file(&private));
        }
        return markable(canonical_file(path));
    }
    // A bare name is looked up in the sandbox's PATH. A relative path with a
    // slash is resolved against the sandbox's working directory instead,
    // which the resolver cannot know.
    if target.contains('/') || !single_component(target) {
        return None;
    }
    if overlay && let Some(private) = portable_private_file(app_id, Path::new(target), env) {
        // The entry shadowed here stays in effect even when it cannot be
        // executed, so a usable PATH file must not be marked in its place.
        return markable(canonical_file(&private));
    }
    markable(
        env.path
            .iter()
            .find_map(|directory| canonical_file(&directory.join(target))),
    )
}

/// The app-private entry Portable's /usr/bin overlay puts above the host file.
/// `Some` means the entry exists, even when it cannot be executed.
fn portable_private_file(app_id: &str, relative: &Path, env: &Env) -> Option<PathBuf> {
    if !single_component(app_id) {
        return None;
    }
    let relative = normal_relative(relative)?;
    let private = env
        .portable_roots
        .last()?
        .join(app_id)
        .join("bin")
        .join(relative);
    private.symlink_metadata().ok().map(|_| private)
}

/// A relative path made only of normal components. None for an empty path, a
/// root, a parent directory, or a current-directory component, so a target
/// cannot leave Portable's private bin directory.
pub(super) fn normal_relative(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => out.push(part),
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// One normal path component, which Portable uses as an app id.
pub(super) fn single_component(value: &str) -> bool {
    !value.is_empty()
        && !value.contains('\0')
        && matches!(
            Path::new(value).components().collect::<Vec<_>>().as_slice(),
            [std::path::Component::Normal(_)]
        )
}

#[derive(serde::Deserialize)]
struct PortableConfig {
    metadata: Option<PortableMetadata>,
    exec: Option<PortableExec>,
}

#[derive(serde::Deserialize)]
struct PortableMetadata {
    #[serde(rename = "appID")]
    app_id: Option<String>,
}

#[derive(serde::Deserialize)]
struct PortableExec {
    target: Option<String>,
    #[serde(default)]
    overlay: bool,
}

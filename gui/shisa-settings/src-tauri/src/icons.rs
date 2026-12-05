//! The icon resolver behind the `icon` command. It finds an application's
//! icon in the session's icon themes, following KDE's current theme and its
//! inherited themes, and returns it as a data URL the page can draw.

use crate::R;
use base64::Engine;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use tauri::State;

/// Resolved icon files, as data URLs, keyed by theme name and pixel size. The
/// theme lookup happens once per key.
type IconCache = HashMap<(String, u32), Option<String>>;

#[derive(Clone, Default)]
pub(crate) struct Icons(Arc<Mutex<IconCache>>);

/// Resolving an icon walks several theme directories. Keep that off the IPC
/// thread: the first app list asks for one icon per row, and a few hundred
/// misses would otherwise freeze the window while it paints.
///
/// `px` is the physical pixel size the page will draw the icon at, from its
/// `devicePixelRatio`. The page sends it because this side cannot see how the
/// desktop scales the window.
#[tauri::command]
pub(crate) async fn icon(state: State<'_, Icons>, name: String, px: u32) -> R<Option<String>> {
    if name.is_empty() {
        return Ok(None);
    }
    let px = px.clamp(16, 512);
    if let Some(hit) = state.0.lock().unwrap().get(&(name.clone(), px)) {
        return Ok(hit.clone());
    }
    let cache = state.0.clone();
    let found = tauri::async_runtime::spawn_blocking(move || {
        // Two rows can ask for the same icon before either one finishes.
        if let Some(hit) = cache.lock().unwrap().get(&(name.clone(), px)) {
            return hit.clone();
        }
        let found = find_icon(&name, px);
        cache.lock().unwrap().insert((name, px), found.clone());
        found
    })
    .await
    .ok()
    .flatten();
    Ok(found)
}

/// The icon directories the session can see. They do not change while the
/// window is open, so the list is built once.
fn icon_roots() -> &'static [PathBuf] {
    static ROOTS: OnceLock<Vec<PathBuf>> = OnceLock::new();
    ROOTS.get_or_init(|| {
        let mut bases = Vec::new();
        if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
            bases.push(PathBuf::from(data));
        } else if let Some(home) = std::env::var_os("HOME") {
            bases.push(PathBuf::from(home).join(".local/share"));
        }
        match std::env::var_os("XDG_DATA_DIRS") {
            Some(dirs) => bases.extend(std::env::split_paths(&dirs)),
            None => {
                bases.push(PathBuf::from("/usr/local/share"));
                bases.push(PathBuf::from("/usr/share"));
            }
        }
        // The daemon finds Flatpak applications in these exports, and the host
        // session's XDG_DATA_DIRS does not list them.
        if let Some(home) = std::env::var_os("HOME") {
            bases.push(PathBuf::from(home).join(".local/share/flatpak/exports/share"));
        }
        bases.push(PathBuf::from("/var/lib/flatpak/exports/share"));
        let mut roots: Vec<PathBuf> = Vec::new();
        for base in bases {
            let root = base.join("icons");
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
        let system = PathBuf::from("/usr/share/icons");
        if !roots.contains(&system) {
            roots.push(system);
        }
        roots
    })
}

/// The icon theme KDE uses, so the window shows the same icons as the rest of
/// the desktop. Papirus and friends keep their own icons and only inherit
/// hicolor, so searching a fixed list of themes misses most applications.
fn current_theme() -> String {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return "breeze".into();
    };
    let Ok(text) = std::fs::read_to_string(home.join(".config/kdeglobals")) else {
        return "breeze".into();
    };
    kde_icon_theme(&text).unwrap_or_else(|| "breeze".into())
}

/// The `[Icons] Theme=` value. An unreadable or incomplete file means KDE's
/// default, so `None` keeps `current_theme`'s fallback in one place.
fn kde_icon_theme(text: &str) -> Option<String> {
    let mut in_icons = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_icons = line == "[Icons]";
            continue;
        }
        if in_icons
            && let Some(theme) = line.strip_prefix("Theme=")
            && !theme.is_empty()
        {
            return Some(theme.to_string());
        }
    }
    None
}

/// Themes named in the current theme's index.theme, in order.
fn inherited(theme: &str) -> Vec<String> {
    for root in icon_roots() {
        let Ok(text) = std::fs::read_to_string(root.join(theme).join("index.theme")) else {
            continue;
        };
        return inherited_themes(&text);
    }
    Vec::new()
}

fn inherited_themes(text: &str) -> Vec<String> {
    let mut in_icon_theme = false;
    let mut chain = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_icon_theme = line == "[Icon Theme]";
            continue;
        }
        if in_icon_theme && let Some(list) = line.strip_prefix("Inherits=") {
            for name in list.split(',') {
                let name = name.trim();
                if !name.is_empty() {
                    chain.push(name.to_string());
                }
            }
        }
    }
    chain
}

/// Raster sizes icon themes ship, ascending. `scalable` is tried before any of
/// them because vector art is sharp at every size.
const RASTER_SIZES: [u32; 10] = [16, 22, 24, 32, 48, 64, 96, 128, 256, 512];

/// Icon sizes to try, best first. A raster at least as large as the request is
/// drawn down and stays sharp, so those come first with the smallest winning
/// to keep the data URL short. Sizes below the request follow, largest first,
/// because they can only be stretched and the largest stretches least. This is
/// why a 16px PNG must not be picked for a 22px row on a scaled display.
fn size_order(px: u32) -> Vec<u32> {
    let (mut order, below): (Vec<u32>, Vec<u32>) =
        RASTER_SIZES.iter().copied().partition(|size| *size >= px);
    order.extend(below.into_iter().rev());
    order
}

/// The theme chain is the same for every icon in one run of the window.
/// Reading kdeglobals and every index.theme once keeps a long app list from
/// repeating that work for each row.
fn icon_themes() -> &'static [String] {
    static THEMES: OnceLock<Vec<String>> = OnceLock::new();
    THEMES.get_or_init(|| {
        let mut themes = vec![current_theme()];
        for parent in inherited(&themes[0]) {
            if !themes.contains(&parent) {
                themes.push(parent);
            }
        }
        for fallback in ["breeze", "hicolor"] {
            if !themes.iter().any(|t| t == fallback) {
                themes.push(fallback.to_string());
            }
        }
        themes
    })
}

fn find_icon(name: &str, px: u32) -> Option<String> {
    // Icon= may be an absolute path.
    if name.starts_with('/') {
        return data_url(std::path::Path::new(name));
    }

    let themes = icon_themes();
    for root in icon_roots() {
        // A relative path in Icon= is rooted at the icon directory.
        if name.contains('/')
            && let Some(found) = data_url(&root.join(name))
        {
            return Some(found);
        }
        for theme in themes {
            // A theme's scalable art is sharp at every size, so it wins over
            // any raster even when the raster matches the request exactly.
            for ext in ["svg", "png"] {
                let file = format!("{name}.{ext}");
                for path in [
                    root.join(theme).join("scalable").join("apps").join(&file),
                    root.join(theme).join("apps").join("scalable").join(&file),
                ] {
                    if let Some(found) = data_url(&path) {
                        return Some(found);
                    }
                }
            }
            for size in size_order(px) {
                for ext in ["svg", "png"] {
                    let file = format!("{name}.{ext}");
                    for path in [
                        root.join(theme)
                            .join("apps")
                            .join(size.to_string())
                            .join(&file),
                        root.join(theme)
                            .join(format!("{size}x{size}"))
                            .join("apps")
                            .join(&file),
                    ] {
                        if let Some(found) = data_url(&path) {
                            return Some(found);
                        }
                    }
                }
            }
        }
    }

    // Last resort: the flat pixmap directories.
    let mut pixmaps = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        pixmaps.push(PathBuf::from(home).join(".local/share/pixmaps"));
    }
    pixmaps.push(PathBuf::from("/usr/share/pixmaps"));
    for dir in pixmaps {
        for ext in ["svg", "png", "xpm"] {
            if let Some(found) = data_url(&dir.join(format!("{name}.{ext}"))) {
                return Some(found);
            }
        }
    }
    None
}

/// Icons are small. An `Icon=` path can be absolute or reach through a
/// symlink, so refuse a device or an unbounded file instead of reading it
/// into memory.
const MAX_ICON_BYTES: u64 = 4 << 20;

fn data_url(path: &std::path::Path) -> Option<String> {
    let mime = match path.extension().and_then(|e| e.to_str()) {
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("xpm") => "image/x-xpixmap",
        _ => return None,
    };
    let bytes = shisa_core::files::read_small_file(path, MAX_ICON_BYTES, |_, _| Ok(())).ok()?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Some(format!("data:{mime};base64,{encoded}"))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_icon_path_must_be_a_small_regular_file() {
        let dir = std::env::temp_dir().join(format!("shisa-icon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let small = dir.join("small.png");
        std::fs::write(&small, b"\x89PNG").unwrap();
        assert!(data_url(&small).is_some());
        let large = dir.join("large.png");
        let file = std::fs::File::create(&large).unwrap();
        file.set_len(MAX_ICON_BYTES + 1).unwrap();
        assert!(data_url(&large).is_none());
        let zero = dir.join("zero.png");
        std::os::unix::fs::symlink("/dev/zero", &zero).unwrap();
        assert!(data_url(&zero).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_small_raster_is_not_chosen_for_a_larger_box() {
        // A 1.25x desktop draws the 22px row at 28 physical pixels. The 16px
        // raster used to come first and was stretched, which is the blur.
        assert_eq!(size_order(28)[0], 32);
        assert_eq!(size_order(22)[0], 22);
        assert_eq!(size_order(20)[0], 22);
        assert_eq!(size_order(44)[0], 48);
        // Nothing large enough leaves the largest raster first: it stretches
        // the least.
        assert_eq!(size_order(900)[0], 512);
        // Every size is still tried, so a theme that ships only one resolves.
        let mut order = size_order(28);
        order.sort_unstable();
        assert_eq!(order, RASTER_SIZES);
    }

    #[test]
    fn the_theme_comes_from_the_icons_group() {
        assert_eq!(
            kde_icon_theme("[General]\nTheme=x\n[Icons]\nTheme=Breeze\n"),
            Some("Breeze".into())
        );
        assert_eq!(kde_icon_theme("[Other]\nTheme=Breeze\n"), None);
        assert_eq!(kde_icon_theme("[Icons]\nTheme=\n"), None);
        assert_eq!(kde_icon_theme(""), None);
    }

    #[test]
    fn only_the_icon_theme_group_names_inherited_themes() {
        assert_eq!(
            inherited_themes("[Icon Theme]\nInherits=hicolor, breeze,  ,Papirus\n"),
            vec!["hicolor", "breeze", "Papirus"]
        );
        assert_eq!(
            inherited_themes("[Other]\nInherits=hicolor\n"),
            Vec::<String>::new()
        );
        assert_eq!(inherited_themes(""), Vec::<String>::new());
    }
}

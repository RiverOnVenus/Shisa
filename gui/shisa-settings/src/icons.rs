//! Application icon resolver following KDE's configured icon theme and its
//! inheritance chain.

use gpui_kit::{Image, ImageFormat, ImageSource};
use image::{DynamicImage, ImageDecoder};
use image_extras::xpm::XpmDecoder;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Icons are small. An `Icon=` path can be absolute or reach through a
/// symlink, so refuse a device or an unbounded file instead of reading it
/// into memory.
const MAX_ICON_BYTES: u64 = 4 << 20;

/// Raster sizes icon themes ship, ascending. `scalable` is tried before any of
/// them because vector art is sharp at every size.
const RASTER_SIZES: [u32; 10] = [16, 22, 24, 32, 48, 64, 96, 128, 256, 512];

#[derive(Clone)]
pub struct ResolvedIcon(Arc<Image>);

impl ResolvedIcon {
    pub fn into_image_source(self) -> ImageSource {
        ImageSource::Image(self.0)
    }
}

type IconCache = HashMap<(String, u32), Option<ResolvedIcon>>;

#[derive(Clone, Default)]
pub struct IconResolver(Arc<Mutex<IconCache>>);

impl IconResolver {
    pub fn prewarm(&self) {
        let _ = icon_roots();
        let _ = icon_themes();
        let _ = icon_index();
    }

    pub fn resolve(&self, name: &str, px: u32) -> Option<ResolvedIcon> {
        if name.is_empty() {
            return None;
        }
        let px = px.clamp(16, 512);
        let key = (name.to_owned(), px);
        if let Some(hit) = self.0.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return hit.clone();
        }
        let found = find_icon(name, px);
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, found.clone());
        found
    }
}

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

fn current_theme() -> String {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return "breeze".into();
    };
    let Ok(text) = shisa_core::files::read_small_text(
        &home.join(".config/kdeglobals"),
        1 << 20,
        |_, _| Ok(()),
    ) else {
        return "breeze".into();
    };
    kde_icon_theme(&text).unwrap_or_else(|| "breeze".into())
}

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

fn inherited(theme: &str) -> Vec<String> {
    for root in icon_roots() {
        let Ok(text) = shisa_core::files::read_small_text(
            &root.join(theme).join("index.theme"),
            1 << 20,
            |_, _| Ok(()),
        ) else {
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

fn size_order_indices(px: u32) -> [usize; RASTER_SIZES.len()] {
    let mut order = [0usize; RASTER_SIZES.len()];
    let mut out = 0;
    for (idx, &size) in RASTER_SIZES.iter().enumerate() {
        if size >= px {
            order[out] = idx;
            out += 1;
        }
    }
    for (idx, &size) in RASTER_SIZES.iter().enumerate().rev() {
        if size < px {
            order[out] = idx;
            out += 1;
        }
    }
    order
}

#[cfg(test)]
fn size_order(px: u32) -> Vec<u32> {
    size_order_indices(px)
        .into_iter()
        .map(|idx| RASTER_SIZES[idx])
        .collect()
}

struct RootIndex {
    root: PathBuf,
    themes: Vec<ThemeIndex>,
}

struct ThemeIndex {
    scalable: Vec<PathBuf>,
    raster: [Vec<PathBuf>; RASTER_SIZES.len()],
}

struct IconIndex {
    roots: Vec<RootIndex>,
    pixmaps: Vec<PathBuf>,
}

fn icon_index() -> &'static IconIndex {
    static INDEX: OnceLock<IconIndex> = OnceLock::new();
    INDEX.get_or_init(|| {
        let themes = icon_themes();
        let mut roots = Vec::new();
        for root in icon_roots() {
            if !root.is_dir() {
                continue;
            }
            let mut theme_entries = Vec::new();
            for theme in themes {
                let theme_dir = root.join(theme);
                if !theme_dir.is_dir() {
                    continue;
                }
                let mut scalable = Vec::new();
                for candidate in [
                    theme_dir.join("scalable").join("apps"),
                    theme_dir.join("apps").join("scalable"),
                ] {
                    if candidate.is_dir() {
                        scalable.push(candidate);
                    }
                }
                let raster = std::array::from_fn(|idx| {
                    let size = RASTER_SIZES[idx];
                    let mut dirs = Vec::new();
                    for candidate in [
                        theme_dir.join("apps").join(size.to_string()),
                        theme_dir.join(format!("{size}x{size}")).join("apps"),
                    ] {
                        if candidate.is_dir() {
                            dirs.push(candidate);
                        }
                    }
                    dirs
                });
                if !scalable.is_empty() || raster.iter().any(|dirs| !dirs.is_empty()) {
                    theme_entries.push(ThemeIndex { scalable, raster });
                }
            }
            roots.push(RootIndex {
                root: root.clone(),
                themes: theme_entries,
            });
        }

        let mut pixmaps = Vec::new();
        if let Some(home) = std::env::var_os("HOME") {
            let local = PathBuf::from(home).join(".local/share/pixmaps");
            if local.is_dir() {
                pixmaps.push(local);
            }
        }
        let system = PathBuf::from("/usr/share/pixmaps");
        if system.is_dir() {
            pixmaps.push(system);
        }

        IconIndex { roots, pixmaps }
    })
}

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

fn find_icon(name: &str, px: u32) -> Option<ResolvedIcon> {
    if name.starts_with('/') {
        return read_icon(Path::new(name));
    }

    let index = icon_index();
    let order = size_order_indices(px);
    let svg = format!("{name}.svg");
    let png = format!("{name}.png");
    let files = [svg.as_str(), png.as_str()];
    let has_slash = name.contains('/');

    for root_entry in &index.roots {
        if has_slash && let Some(found) = read_icon(&root_entry.root.join(name)) {
            return Some(found);
        }
        for theme in &root_entry.themes {
            if !theme.scalable.is_empty() {
                for file in files {
                    for dir in &theme.scalable {
                        if let Some(found) = read_icon(&dir.join(file)) {
                            return Some(found);
                        }
                    }
                }
            }
            for size_idx in order {
                let dirs = &theme.raster[size_idx];
                if dirs.is_empty() {
                    continue;
                }
                for file in files {
                    for dir in dirs {
                        if let Some(found) = read_icon(&dir.join(file)) {
                            return Some(found);
                        }
                    }
                }
            }
        }
    }

    let xpm = format!("{name}.xpm");
    for dir in &index.pixmaps {
        for file in [svg.as_str(), png.as_str(), xpm.as_str()] {
            if let Some(found) = read_icon(&dir.join(file)) {
                return Some(found);
            }
        }
    }
    None
}

fn read_icon(path: &Path) -> Option<ResolvedIcon> {
    let extension = path.extension()?.to_str()?;
    let format = match extension {
        "svg" => ImageFormat::Svg,
        "png" | "xpm" => ImageFormat::Png,
        _ => return None,
    };
    let bytes = shisa_core::files::read_small_file(path, MAX_ICON_BYTES, |_, _| Ok(())).ok()?;
    let bytes = if extension == "xpm" {
        xpm_to_png(&bytes)?
    } else {
        bytes
    };
    Some(ResolvedIcon(Arc::new(Image::from_bytes(format, bytes))))
}

fn xpm_to_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let decoder = XpmDecoder::new(bytes).ok()?;
    let (width, height) = decoder.dimensions();
    if !(1..=1024).contains(&width) || !(1..=1024).contains(&height) {
        return None;
    }
    let decoded = DynamicImage::from_decoder(decoder).ok()?.into_rgba8();
    let mut output = std::io::Cursor::new(Vec::new());
    decoded
        .write_to(&mut output, image::ImageFormat::Png)
        .ok()?;
    Some(output.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xpm_icons_keep_transparency_and_bound_dimensions() {
        let source = br##"/* XPM */
static char *icon[] = {
"2 1 2 1",
"a c #ff0000",
"b c None",
"ab"};"##;
        let png = xpm_to_png(source).unwrap();
        let pixels = image::load_from_memory(&png).unwrap().into_rgba8();
        assert_eq!(pixels.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(pixels.get_pixel(1, 0).0[3], 0);
        assert!(xpm_to_png(b"/* XPM */\nstatic char *x[] = {\"99999 99999 1 1\",").is_none());
    }

    #[test]
    fn an_icon_path_must_be_a_small_regular_file() {
        let dir = std::env::temp_dir().join(format!("shisa-icon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let small = dir.join("small.png");
        std::fs::write(&small, b"\x89PNG").unwrap();
        assert!(read_icon(&small).is_some());
        let large = dir.join("large.png");
        let file = std::fs::File::create(&large).unwrap();
        file.set_len(MAX_ICON_BYTES + 1).unwrap();
        assert!(read_icon(&large).is_none());
        let zero = dir.join("zero.png");
        std::os::unix::fs::symlink("/dev/zero", &zero).unwrap();
        assert!(read_icon(&zero).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_small_raster_is_not_chosen_for_a_larger_box() {
        assert_eq!(size_order(28)[0], 32);
        assert_eq!(size_order(22)[0], 22);
        assert_eq!(size_order(20)[0], 22);
        assert_eq!(size_order(44)[0], 48);
        assert_eq!(size_order(900)[0], 512);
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

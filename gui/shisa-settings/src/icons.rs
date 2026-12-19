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

fn size_order(px: u32) -> Vec<u32> {
    let (mut order, below): (Vec<u32>, Vec<u32>) =
        RASTER_SIZES.iter().copied().partition(|size| *size >= px);
    order.extend(below.into_iter().rev());
    order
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

    let themes = icon_themes();
    for root in icon_roots() {
        if name.contains('/')
            && let Some(found) = read_icon(&root.join(name))
        {
            return Some(found);
        }
        for theme in themes {
            for ext in ["svg", "png"] {
                let file = format!("{name}.{ext}");
                for path in [
                    root.join(theme).join("scalable").join("apps").join(&file),
                    root.join(theme).join("apps").join("scalable").join(&file),
                ] {
                    if let Some(found) = read_icon(&path) {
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
                        if let Some(found) = read_icon(&path) {
                            return Some(found);
                        }
                    }
                }
            }
        }
    }

    let mut pixmaps = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        pixmaps.push(PathBuf::from(home).join(".local/share/pixmaps"));
    }
    pixmaps.push(PathBuf::from("/usr/share/pixmaps"));
    for dir in pixmaps {
        for ext in ["svg", "png", "xpm"] {
            if let Some(found) = read_icon(&dir.join(format!("{name}.{ext}"))) {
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

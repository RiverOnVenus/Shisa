//! Embedded SVG icons bundled with the binary, including the spinner asset
//! required by `gpui-component`'s `Spinner`.

use gpui_kit::{AssetSource, Result, SharedString};
use std::borrow::Cow;

pub const ICON_SHISA_RING: &str = "shisa/shisa-ring.svg";
pub const ICON_SHISA_KEYHOLE: &str = "shisa/shisa-keyhole.svg";
pub const ICON_GEAR: &str = "shisa/gear.svg";
pub const ICON_EXTENSIONS: &str = "shisa/extensions.svg";
pub const ICON_LOCK: &str = "shisa/lock.svg";
pub const ICON_MINIMIZE: &str = "shisa/minimize.svg";
pub const ICON_CLOSE: &str = "shisa/close.svg";
pub const ICON_CHEVRON_DOWN: &str = "shisa/chevron-down.svg";
pub const ICON_CHEVRON_RIGHT: &str = "shisa/chevron-right.svg";
pub const ICON_HELP_CIRCLE: &str = "shisa/help-circle.svg";
const ICON_LOADER: &str = "icons/loader.svg";

const BUNDLED: &[(&str, &[u8])] = &[
    (
        ICON_SHISA_RING,
        include_bytes!("../assets/icons/shisa-ring.svg"),
    ),
    (
        ICON_SHISA_KEYHOLE,
        include_bytes!("../assets/icons/shisa-keyhole.svg"),
    ),
    (ICON_GEAR, include_bytes!("../assets/icons/gear.svg")),
    (
        ICON_EXTENSIONS,
        include_bytes!("../assets/icons/extensions.svg"),
    ),
    (ICON_LOCK, include_bytes!("../assets/icons/lock.svg")),
    (
        ICON_MINIMIZE,
        include_bytes!("../assets/icons/minimize.svg"),
    ),
    (ICON_CLOSE, include_bytes!("../assets/icons/close.svg")),
    (
        ICON_CHEVRON_DOWN,
        include_bytes!("../assets/icons/chevron-down.svg"),
    ),
    (
        ICON_CHEVRON_RIGHT,
        include_bytes!("../assets/icons/chevron-right.svg"),
    ),
    (
        ICON_HELP_CIRCLE,
        include_bytes!("../assets/icons/help-circle.svg"),
    ),
    (ICON_LOADER, include_bytes!("../assets/icons/loader.svg")),
];

#[derive(Default)]
pub struct ShisaAssets;

impl AssetSource for ShisaAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(BUNDLED
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(BUNDLED
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| (*name).into())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::{IconName, IconNamed};

    #[test]
    fn spinner_loader_icon_is_bundled() {
        let loader_path = IconName::Loader.path();
        assert_eq!(loader_path.as_ref(), ICON_LOADER);
        assert!(ShisaAssets.load(&loader_path).unwrap().is_some());
    }
}

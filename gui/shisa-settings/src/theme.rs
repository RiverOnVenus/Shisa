//! Colour palette, typography scale, and `gpui-component` theme alignment.
//!
//! Mirrors the exact light and dark tokens from the original `app.css`.

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{
    App, BoxShadow, Font, FontFallbacks, FontFeatures, Global, Hsla, Pixels, Rgba, SharedString,
    Window, font, hsla, point, px, rgb,
};
use std::sync::{Arc, LazyLock, OnceLock};

pub const TEXT_XS: Pixels = px(11.0);
pub const TEXT_SM: Pixels = px(12.0);
pub const TEXT_MD: Pixels = px(13.0);
pub const TEXT_LG: Pixels = px(14.0);
pub const TEXT_XL: Pixels = px(16.0);
pub const LINE_XL: Pixels = px(22.0);
pub const TEXT_TITLE: Pixels = px(18.0);
pub const LINE_TITLE: Pixels = px(24.0);

pub const MONO_FONT: &str = "Noto Sans Mono CJK SC";
const DEFAULT_SANS_FONT: &str = "Noto Sans CJK SC";
const MISSING_FONT_SENTINEL: &str = "shisa-font-that-does-not-exist";

const SANS_CANDIDATES: &[&str] = &[
    "Inter",
    "Adwaita Sans",
    "Noto Sans",
    "Liberation Sans",
    "DejaVu Sans",
];

const MONO_CANDIDATES: &[&str] = &[
    "JetBrains Mono",
    "JetBrainsMono Nerd Font",
    "Adwaita Mono",
    "Noto Sans Mono",
    "Noto Sans Mono CJK SC",
    "Liberation Mono",
    "DejaVu Sans Mono",
];

#[derive(Debug, Clone)]
pub struct ShisaFonts {
    pub sans: SharedString,
    pub mono: SharedString,
    pub sans_fallbacks: FontFallbacks,
    pub mono_fallbacks: FontFallbacks,
}

impl Global for ShisaFonts {}

impl Default for ShisaFonts {
    fn default() -> Self {
        Self {
            sans: DEFAULT_SANS_FONT.into(),
            mono: MONO_FONT.into(),
            sans_fallbacks: sans_fallbacks(),
            mono_fallbacks: mono_fallbacks(),
        }
    }
}

fn sans_fallbacks() -> FontFallbacks {
    static FALLBACKS: LazyLock<FontFallbacks> = LazyLock::new(|| {
        FontFallbacks::from_fonts(vec![
            "Noto Sans CJK SC".into(),
            "Noto Sans CJK TC".into(),
            "Source Han Sans SC".into(),
            "WenQuanYi Micro Hei".into(),
            "Noto Sans".into(),
        ])
    });
    FALLBACKS.clone()
}

fn mono_fallbacks() -> FontFallbacks {
    static FALLBACKS: LazyLock<FontFallbacks> = LazyLock::new(|| {
        FontFallbacks::from_fonts(vec![
            "Noto Sans Mono CJK SC".into(),
            "Noto Sans CJK SC".into(),
            "Noto Sans Mono".into(),
        ])
    });
    FALLBACKS.clone()
}

fn pick_installed(cx: &App, candidates: &[&'static str], default: &'static str) -> SharedString {
    let text_system = cx.text_system();
    let missing = text_system.resolve_font(&font(MISSING_FONT_SENTINEL));
    for &candidate in candidates {
        if text_system.resolve_font(&font(candidate)) != missing {
            return candidate.into();
        }
    }
    default.into()
}

fn resolve_fonts(cx: &App) -> ShisaFonts {
    static RESOLVED: OnceLock<ShisaFonts> = OnceLock::new();
    RESOLVED
        .get_or_init(|| ShisaFonts {
            sans: pick_installed(cx, SANS_CANDIDATES, DEFAULT_SANS_FONT),
            mono: pick_installed(cx, MONO_CANDIDATES, MONO_FONT),
            sans_fallbacks: sans_fallbacks(),
            mono_fallbacks: mono_fallbacks(),
        })
        .clone()
}

pub fn fonts(cx: &App) -> ShisaFonts {
    cx.try_global::<ShisaFonts>().cloned().unwrap_or_default()
}

pub fn ui_font(cx: &App) -> Font {
    let f = fonts(cx);
    let mut base = font(f.sans);
    base.fallbacks = Some(f.sans_fallbacks);
    base
}

pub fn mono_font(cx: &App) -> Font {
    let f = fonts(cx);
    let mut base = font(f.mono);
    base.fallbacks = Some(f.mono_fallbacks);
    base
}

pub fn tabular_nums() -> FontFeatures {
    static TNUM: LazyLock<Arc<Vec<(String, u32)>>> =
        LazyLock::new(|| Arc::new(vec![("tnum".into(), 1)]));
    FontFeatures(TNUM.clone())
}

#[derive(Debug, Clone, Copy)]
pub struct ShisaPalette {
    pub dark: bool,
    pub bg: Hsla,
    pub card: Hsla,
    pub pill: Hsla,
    pub pill_active: Hsla,
    pub line: Hsla,
    pub line_2: Hsla,
    pub fg: Hsla,
    pub fg_2: Hsla,
    pub muted: Hsla,
    pub ctl_fg: Hsla,
    pub accent: Hsla,
    pub accent_ring: Hsla,
    pub accent_fresh: Hsla,
    pub brand: Hsla,
    pub green: Hsla,
    pub green_soft: Hsla,
    pub green_border: Hsla,
    pub red: Hsla,
    pub red_soft: Hsla,
    pub red_danger_text: Hsla,
    pub red_danger_border: Hsla,
    pub red_confirm_bg: Hsla,
    pub red_confirm_border: Hsla,
    pub amber: Hsla,
    pub amber_soft: Hsla,
    pub amber_border: Hsla,
    pub overlay_bg: Hsla,
}

impl Global for ShisaPalette {}

fn hex(value: u32) -> Hsla {
    rgb(value).into()
}

pub fn mix(a: Hsla, weight_a: f32, b: Hsla) -> Hsla {
    let ra = a.to_rgb();
    let rb = b.to_rgb();
    let wb = 1.0 - weight_a;
    Rgba {
        r: ra.r * weight_a + rb.r * wb,
        g: ra.g * weight_a + rb.g * wb,
        b: ra.b * weight_a + rb.b * wb,
        a: ra.a * weight_a + rb.a * wb,
    }
    .into()
}

impl ShisaPalette {
    pub fn light() -> Self {
        let bg = hex(0xf4f4f6);
        let card = hex(0xffffff);
        let pill = hex(0xf1f1f4);
        let line = hex(0xe3e3e8);
        let line_2 = hex(0xececf0);
        let fg = hex(0x1c1c21);
        let fg_2 = hex(0x4b4b53);
        let muted = hex(0x6b6b73);
        let ctl_fg = hex(0x63636b);
        let accent = hex(0x4f46e5);
        let brand = hex(0xb4462e);
        let green = hex(0x189a58);
        let green_soft = hex(0xe4f6ec);
        let red = hex(0xd64545);
        let red_soft = hex(0xfbe9e9);
        let amber = hex(0xb45309);
        let amber_soft = hex(0xfbf0df);
        Self {
            dark: false,
            bg,
            card,
            pill,
            pill_active: mix(fg, 0.07, pill),
            line,
            line_2,
            fg,
            fg_2,
            muted,
            ctl_fg,
            accent,
            accent_ring: accent.opacity(0.18),
            accent_fresh: accent.opacity(0.09),
            brand,
            green,
            green_soft,
            green_border: mix(green, 0.26, line),
            red,
            red_soft,
            red_danger_text: mix(red, 0.64, fg),
            red_danger_border: mix(red, 0.42, line),
            red_confirm_bg: mix(red, 0.035, card),
            red_confirm_border: mix(red, 0.22, line),
            amber,
            amber_soft,
            amber_border: mix(amber, 0.32, line),
            overlay_bg: bg.opacity(0.55),
        }
    }

    pub fn dark() -> Self {
        let bg = hex(0x1a1a1e);
        let card = hex(0x232327);
        let pill = hex(0x2d2d33);
        let line = hex(0x333339);
        let line_2 = hex(0x2c2c32);
        let fg = hex(0xededf1);
        let fg_2 = hex(0xb9b9c1);
        let muted = hex(0x9c9ca6);
        let ctl_fg = hex(0xa1a1aa);
        let accent = hex(0xa5b4fc);
        let brand = hex(0xd9765a);
        let green = hex(0x6fd99b);
        let green_soft = hex(0x1e3a2b);
        let red = hex(0xf28b82);
        let red_soft = hex(0x45272a);
        let amber = hex(0xf2b544);
        let amber_soft = hex(0x3f3220);
        Self {
            dark: true,
            bg,
            card,
            pill,
            pill_active: mix(fg, 0.07, pill),
            line,
            line_2,
            fg,
            fg_2,
            muted,
            ctl_fg,
            accent,
            accent_ring: accent.opacity(0.18),
            accent_fresh: accent.opacity(0.09),
            brand,
            green,
            green_soft,
            green_border: mix(green, 0.26, line),
            red,
            red_soft,
            red_danger_text: mix(red, 0.64, fg),
            red_danger_border: mix(red, 0.42, line),
            red_confirm_bg: mix(red, 0.035, card),
            red_confirm_border: mix(red, 0.22, line),
            amber,
            amber_soft,
            amber_border: mix(amber, 0.32, line),
            overlay_bg: bg.opacity(0.55),
        }
    }

    pub fn for_mode(dark: bool) -> Self {
        if dark { Self::dark() } else { Self::light() }
    }

    pub fn seg_shadow(&self) -> Vec<BoxShadow> {
        if self.dark {
            vec![
                BoxShadow {
                    color: hsla(0.0, 0.0, 1.0, 0.08),
                    offset: point(px(0.0), px(0.5)),
                    blur_radius: px(0.0),
                    spread_radius: px(0.0),
                    inset: true,
                },
                BoxShadow {
                    color: hsla(0.0, 0.0, 0.0, 0.30),
                    offset: point(px(0.0), px(1.0)),
                    blur_radius: px(2.0),
                    spread_radius: px(0.0),
                    inset: false,
                },
            ]
        } else {
            vec![
                BoxShadow {
                    color: hsla(0.0, 0.0, 0.0, 0.14),
                    offset: point(px(0.0), px(1.0)),
                    blur_radius: px(2.0),
                    spread_radius: px(0.0),
                    inset: false,
                },
                BoxShadow {
                    color: hsla(0.0, 0.0, 0.0, 0.08),
                    offset: point(px(0.0), px(0.0)),
                    blur_radius: px(0.0),
                    spread_radius: px(0.5),
                    inset: false,
                },
            ]
        }
    }

    pub fn action_shadow(&self) -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: hsla(0.0, 0.0, 0.0, 0.04),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(1.0),
            spread_radius: px(0.0),
            inset: false,
        }]
    }

    pub fn popover_shadow(&self) -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: hsla(0.0, 0.0, 0.0, 0.18),
            offset: point(px(0.0), px(8.0)),
            blur_radius: px(24.0),
            spread_radius: px(0.0),
            inset: false,
        }]
    }

    pub fn banner_shadow(&self) -> Vec<BoxShadow> {
        vec![
            BoxShadow {
                color: hsla(0.62, 0.2, 0.1, 0.12),
                offset: point(px(0.0), px(8.0)),
                blur_radius: px(24.0),
                spread_radius: px(0.0),
                inset: false,
            },
            BoxShadow {
                color: hsla(0.62, 0.2, 0.1, 0.08),
                offset: point(px(0.0), px(0.0)),
                blur_radius: px(0.0),
                spread_radius: px(0.5),
                inset: false,
            },
        ]
    }

    pub fn busy_shadow(&self) -> Vec<BoxShadow> {
        vec![
            BoxShadow {
                color: hsla(0.62, 0.2, 0.1, 0.16),
                offset: point(px(0.0), px(16.0)),
                blur_radius: px(44.0),
                spread_radius: px(0.0),
                inset: false,
            },
            BoxShadow {
                color: hsla(0.62, 0.2, 0.1, 0.06),
                offset: point(px(0.0), px(2.0)),
                blur_radius: px(8.0),
                spread_radius: px(0.0),
                inset: false,
            },
        ]
    }
}

pub fn palette(cx: &App) -> ShisaPalette {
    cx.try_global::<ShisaPalette>()
        .copied()
        .unwrap_or_else(ShisaPalette::light)
}

/// Applies the Shisa palette to both our global tokens and `gpui-component`'s
/// built-in `Theme` so `Input`, `Tooltip`, and `WindowBorder` match seamlessly.
pub fn apply_theme(dark: bool, window: Option<&mut Window>, cx: &mut App) {
    let p = ShisaPalette::for_mode(dark);
    let resolved_fonts = resolve_fonts(cx);
    cx.set_global(p);
    cx.set_global(resolved_fonts.clone());

    let mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, window, cx);

    let theme = Theme::global_mut(cx);
    theme.font_family = resolved_fonts.sans;
    theme.mono_font_family = resolved_fonts.mono;
    theme.radius = px(0.0);
    theme.window_radius = px(0.0);
    theme.colors.background = p.bg;
    theme.colors.foreground = p.fg;
    theme.colors.muted = p.pill;
    theme.colors.muted_foreground = mix(p.muted, 0.65, p.card);
    theme.colors.border = p.line;
    theme.colors.input = p.line;
    theme.colors.ring = p.accent;
    theme.colors.primary = p.fg;
    theme.colors.primary_foreground = p.card;
    theme.colors.secondary = p.pill;
    theme.colors.secondary_foreground = p.fg_2;
    theme.colors.popover = p.card;
    theme.colors.popover_foreground = p.fg_2;
    theme.colors.accent = p.pill;
    theme.colors.accent_foreground = p.fg;
    theme.colors.window_border = p.line;
    theme.colors.skeleton = p.line_2;
    theme.colors.danger = p.red;
    theme.colors.danger_foreground = p.card;
    cx.refresh_windows();
}

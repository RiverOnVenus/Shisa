use crate::assets::{ICON_HELP_CIRCLE, ICON_SHISA_KEYHOLE, ICON_SHISA_RING};
use crate::theme::{ShisaPalette, TEXT_MD, TEXT_SM, TEXT_XS, tabular_nums, ui_font};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// Dual-tone Shisa emblem: ring in foreground color, keyhole in vermilion brand.
pub fn shisa_logo(p: ShisaPalette) -> impl IntoElement {
    div()
        .relative()
        .size(px(16.0))
        .flex_none()
        .child(
            svg()
                .path(ICON_SHISA_RING)
                .size(px(16.0))
                .text_color(p.fg)
                .absolute()
                .top_0()
                .left_0(),
        )
        .child(
            svg()
                .path(ICON_SHISA_KEYHOLE)
                .size(px(16.0))
                .text_color(p.brand)
                .absolute()
                .top_0()
                .left_0(),
        )
}

pub fn window_frame(
    p: ShisaPalette,
    window: &Window,
    cx: &App,
    child: impl IntoElement,
) -> impl IntoElement {
    let server_decorated = matches!(window.window_decorations(), Decorations::Server);
    div()
        .size_full()
        .bg(p.bg)
        .font(ui_font(cx))
        .text_color(p.fg)
        .text_size(TEXT_MD)
        .line_height(px(19.0))
        .when(server_decorated, |this| {
            this.border_1().border_color(p.line)
        })
        .overflow_hidden()
        .child(child)
}

/// Square 28px Shisa-styled text input backed by `gpui-component`'s `Input`
/// for full selection, clipboard, and Wayland IME support.
pub fn shisa_input(
    state: &Entity<InputState>,
    text_size: Pixels,
    focus_ring: bool,
    p: ShisaPalette,
    window: &Window,
    cx: &App,
) -> Div {
    let focused = state.read(cx).focus_handle(cx).is_focused(window);
    div()
        .h(px(28.0))
        .w_full()
        .bg(p.card)
        .border_1()
        .border_color(if focused { p.accent } else { p.line })
        .flex()
        .items_center()
        .when(focused && focus_ring, |this| {
            this.shadow(vec![BoxShadow {
                color: p.accent_ring,
                offset: point(px(0.0), px(0.0)),
                blur_radius: px(0.0),
                spread_radius: px(3.0),
                inset: false,
            }])
        })
        .child(
            Input::new(state)
                .appearance(false)
                .h(px(26.0))
                .px(px(8.0))
                .py_0()
                .text_size(text_size)
                .text_color(p.fg),
        )
}

/// Topbar icon button (26x26, square, subtle pill hover).
pub fn icon_button(
    id: impl Into<ElementId>,
    icon_path: &'static str,
    icon_size: Pixels,
    tooltip_text: impl Into<SharedString>,
    disabled: bool,
    p: ShisaPalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let tip: SharedString = tooltip_text.into();
    div()
        .id(id)
        .size(px(26.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .text_color(p.muted)
        .when(disabled, |this| this.opacity(0.4))
        .when(!disabled, |this| {
            this.focusable()
                .tab_stop(true)
                .focus_visible(move |style| style.bg(p.accent_ring))
                .cursor_pointer()
                .hover(move |style| style.bg(p.pill).text_color(p.fg))
                .active(move |style| style.bg(p.pill_active))
                .on_click(on_click)
        })
        .when(!tip.is_empty(), |this| {
            this.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        })
        .child(svg().path(icon_path).size(icon_size).text_color(p.muted))
}

/// Bordered action button (`.text.action`, 28px tall).
pub fn action_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    disabled: bool,
    p: ShisaPalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.0))
        .px(px(11.0))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .bg(p.card)
        .border_1()
        .border_color(p.line)
        .text_size(TEXT_SM)
        .text_color(p.fg_2)
        .shadow(p.action_shadow())
        .whitespace_nowrap()
        .when(disabled, |this| this.opacity(0.5))
        .when(!disabled, |this| {
            this.focusable()
                .tab_stop(true)
                .focus_visible(move |style| style.border_color(p.accent))
                .cursor_pointer()
                .hover(move |style| style.border_color(p.muted).bg(p.pill).text_color(p.fg))
                .active(move |style| style.bg(p.pill_active))
                .on_click(on_click)
        })
        .child(label.into())
}

/// Flat text button (`.text`).
pub fn text_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    disabled: bool,
    p: ShisaPalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .px(px(8.0))
        .py(px(4.0))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .text_size(TEXT_SM)
        .text_color(p.ctl_fg)
        .whitespace_nowrap()
        .when(disabled, |this| this.opacity(0.4))
        .when(!disabled, |this| {
            this.focusable()
                .tab_stop(true)
                .focus_visible(move |style| style.bg(p.accent_ring))
                .cursor_pointer()
                .hover(move |style| style.bg(p.pill).text_color(p.fg))
                .active(move |style| style.bg(p.pill_active))
                .on_click(on_click)
        })
        .child(label.into())
}

/// Flat danger button (`.text.danger`).
pub fn danger_text_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    disabled: bool,
    tooltip_text: Option<SharedString>,
    p: ShisaPalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .px(px(8.0))
        .py(px(4.0))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .text_size(TEXT_SM)
        .text_color(p.red)
        .whitespace_nowrap()
        .when(disabled, |this| this.opacity(0.4))
        .when(!disabled, |this| {
            this.focusable()
                .tab_stop(true)
                .focus_visible(move |style| style.bg(p.accent_ring))
                .cursor_pointer()
                .hover(move |style| style.bg(p.red_soft).text_color(p.red))
                .on_click(on_click)
        })
        .when_some(tooltip_text, |this, tip| {
            this.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        })
        .child(label.into())
}

/// Segmented control matching `.segs` + `.opt` + `.opt.on`.
/// Keeps the confirmed selection visible while highlighting a pending target
/// until read-back confirms the write.
#[allow(clippy::too_many_arguments)]
pub fn segmented_control<T: Copy + PartialEq + 'static>(
    id_prefix: &'static str,
    options: Vec<(T, String)>,
    selected: Option<T>,
    pending: Option<T>,
    disabled: bool,
    wide: bool,
    wrap: bool,
    stretch: bool,
    p: ShisaPalette,
    on_select: impl Fn(&T, &mut Window, &mut App) + 'static,
) -> impl Styled + IntoElement {
    let on_select = std::rc::Rc::new(on_select);
    let pad_x = if stretch {
        px(6.0)
    } else if wide {
        px(12.0)
    } else {
        px(8.0)
    };
    let mut track = div()
        .id(id_prefix)
        .test_support()
        .flex()
        .flex_none()
        .p(px(2.0))
        .bg(p.pill)
        .when(stretch, |this| this.w_full())
        .when(disabled && pending.is_none(), |this| this.opacity(0.6))
        .when(wrap, |this| this.flex_wrap().gap_y(px(2.0)));

    for (idx, (value, label)) in options.into_iter().enumerate() {
        let is_on = selected == Some(value);
        let is_pending = pending == Some(value) && !is_on;
        let cb = on_select.clone();
        track = track.child(
            div()
                .id((id_prefix, idx))
                .test_support()
                .h(px(24.0))
                .px(pad_x)
                .flex()
                .when(stretch, |this| this.flex_auto())
                .when(!stretch, |this| this.flex_none())
                .items_center()
                .justify_center()
                .whitespace_nowrap()
                .text_size(TEXT_SM)
                .font_features(tabular_nums())
                .when(!disabled, |this| {
                    this.focusable()
                        .tab_stop(true)
                        .focus_visible(move |style| style.bg(p.accent_ring))
                        .cursor_pointer()
                        .on_click(move |_, window, cx| cb(&value, window, cx))
                })
                .when(is_on, |this| {
                    this.bg(p.card)
                        .text_color(p.fg)
                        .font_weight(FontWeight::MEDIUM)
                        .shadow(p.seg_shadow())
                })
                .when(is_pending, |this| {
                    this.bg(p.accent_ring)
                        .border_1()
                        .border_color(p.accent)
                        .text_color(p.fg)
                })
                .when(!is_on && !is_pending, |this| {
                    this.text_color(p.muted).when(!disabled, |el| {
                        el.hover(move |style| style.text_color(p.fg_2))
                    })
                })
                .child(label),
        );
    }
    track
}

/// Graphite toggle switch matching `.lib-switch` (32x19px, 15x15 circular knob).
pub fn shisa_switch(
    id: impl Into<ElementId>,
    checked: bool,
    pending: bool,
    disabled: bool,
    tooltip_text: Option<SharedString>,
    p: ShisaPalette,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let knob_left = if checked { px(15.0) } else { px(2.0) };
    let knob_bg = if checked {
        p.card
    } else {
        rgb(0xffffff).into()
    };
    let track_bg = if checked { p.fg } else { p.line };
    div()
        .id(id)
        .test_support()
        .relative()
        .flex_none()
        .w(px(32.0))
        .h(px(19.0))
        .rounded(px(10.0))
        .bg(track_bg)
        .when(pending, |this| this.border_1().border_color(p.accent))
        .when(disabled && !pending, |this| this.opacity(0.42))
        .when(!disabled, |this| {
            this.focusable()
                .tab_stop(true)
                .focus_visible(move |style| style.border_1().border_color(p.accent))
                .cursor_pointer()
                .on_click(on_toggle)
        })
        .when_some(tooltip_text, |this, tip| {
            this.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        })
        .child(
            div()
                .absolute()
                .top(px(2.0))
                .left(knob_left)
                .size(px(15.0))
                .rounded_full()
                .bg(knob_bg)
                .shadow(vec![BoxShadow {
                    color: hsla(0.0, 0.0, 0.0, 0.25),
                    offset: point(px(0.0), px(1.0)),
                    blur_radius: px(2.0),
                    spread_radius: px(0.0),
                    inset: false,
                }]),
        )
}

/// Inline spinner + status label shown next to a row while a write is in flight.
pub fn inline_progress(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    p: ShisaPalette,
) -> impl Styled + IntoElement {
    div()
        .id(id)
        .test_support()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.0))
        .text_size(TEXT_XS)
        .text_color(p.muted)
        .whitespace_nowrap()
        .child(Spinner::new().color(p.fg_2))
        .child(label.into())
}

/// Status dot (6px or 7px) with optional 3px soft halo.
pub fn status_dot(size_px: f32, color: Hsla, halo: Option<Hsla>) -> Div {
    let mut dot = div().flex_none().size(px(size_px)).rounded_full().bg(color);
    if let Some(halo_color) = halo {
        dot = dot.shadow(vec![BoxShadow {
            color: halo_color,
            offset: point(px(0.0), px(0.0)),
            blur_radius: px(0.0),
            spread_radius: px(3.0),
            inset: false,
        }]);
    }
    dot
}

/// Highlighted surface block for primary master gates and callouts.
pub fn master_box(p: ShisaPalette) -> Div {
    div()
        .flex_none()
        .flex()
        .flex_col()
        .bg(p.bg)
        .border_1()
        .border_color(p.line_2)
}

/// Section heading placed with tight proximity to the rows below it.
pub fn section_heading(title: String, p: ShisaPalette) -> Div {
    div()
        .flex_none()
        .mb(px(6.0))
        .text_size(TEXT_XS)
        .line_height(px(16.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.muted)
        .child(title)
}

/// Quiet top separator between major sections on the clean workspace surface.
pub fn section_block(bordered: bool, p: ShisaPalette) -> Div {
    div().flex_none().flex().flex_col().when(bordered, |this| {
        this.border_t_1().border_color(p.line_2).pt(px(20.0))
    })
}

/// Unboxed setting row relying on vertical rhythm rather than per-row dividers.
pub fn setting_row(narrow: bool) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap_x(px(16.0))
        .gap_y(px(6.0))
        .min_h(px(if narrow { 36.0 } else { 44.0 }))
        .py(px(if narrow { 5.0 } else { 8.0 }))
        .when(narrow, |this| this.flex_wrap())
}

/// Indented container with a crisp vertical guide rail for expanded disclosure details.
pub fn disclosure_body(p: ShisaPalette) -> Div {
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .mt(px(4.0))
        .ml(px(2.0))
        .pl(px(14.0))
        .border_l_2()
        .border_color(p.line_2)
}

/// Card container matching `.set > .list`.
pub fn card_list(p: ShisaPalette) -> Div {
    div()
        .flex_none()
        .flex()
        .flex_col()
        .bg(p.card)
        .border_1()
        .border_color(p.line)
}

/// Amber notice card matching `.set.notice > .list`.
pub fn notice_card(p: ShisaPalette) -> Div {
    div()
        .flex()
        .flex_col()
        .bg(p.amber_soft)
        .border_1()
        .border_color(p.amber_border)
}

pub fn prefrow(border_top: bool, narrow: bool, p: ShisaPalette) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap_x(px(12.0))
        .gap_y(px(8.0))
        .min_h(px(if border_top { 49.0 } else { 48.0 }))
        .py(px(8.0))
        .pl(px(14.0))
        .pr(px(14.0))
        .when(narrow, |this| this.flex_wrap())
        .when(border_top, |this| this.border_t_1().border_color(p.line_2))
}

/// Skeleton loading block shown while initial daemon reads are in flight.
pub fn skeleton_card(p: ShisaPalette) -> Div {
    let row = || {
        setting_row(false)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(7.0))
                    .child(div().w(px(92.0)).h(px(10.0)).bg(p.line_2))
                    .child(div().w(px(160.0)).h(px(9.0)).bg(p.line_2)),
            )
            .child(div().w(px(108.0)).h(px(24.0)).bg(p.line_2))
    };
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(row())
        .child(row())
}

/// Help icon button with floating popover preferred above the button so it
/// does not cover controls wrapped below the label. The anchor flips it below
/// when there is not enough room above.
#[allow(clippy::too_many_arguments)]
pub fn help_popover(
    id: &'static str,
    active: bool,
    lines: Vec<String>,
    focus_handle: &FocusHandle,
    p: ShisaPalette,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_hover: impl Fn(&bool, &mut Window, &mut App) + 'static,
    on_bounds: impl Fn(Bounds<Pixels>, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let wrap_id: SharedString = format!("help-wrap-{id}").into();
    let btn_id: SharedString = format!("help-btn-{id}").into();
    div()
        .on_children_prepainted(move |bounds, window, cx| {
            if let Some(first) = bounds.first().copied() {
                on_bounds(first, window, cx);
            }
        })
        .id(wrap_id)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .ml(px(4.0))
        .on_hover(on_hover)
        .child(
            div()
                .id(btn_id)
                .test_support()
                .track_focus(focus_handle)
                .tab_stop(true)
                .focus_visible(move |style| style.bg(p.accent_ring))
                .size(px(18.0))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(p.muted)
                .cursor_pointer()
                .hover(move |style| style.text_color(p.fg).bg(p.pill))
                .on_click(on_toggle)
                .child(
                    svg()
                        .path(ICON_HELP_CIRCLE)
                        .size(px(14.0))
                        .text_color(p.muted),
                ),
        )
        .when(active, |this| {
            let mut pop = div()
                .id("help-popup")
                .test_support()
                .occlude()
                .w(px(300.0))
                .px(px(11.0))
                .py(px(9.0))
                .bg(p.card)
                .border_1()
                .border_color(p.line)
                .shadow(p.popover_shadow())
                .text_color(p.fg_2)
                .text_size(TEXT_SM)
                .line_height(px(18.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
            for line in lines {
                pop = pop.child(div().child(line));
            }
            let popup = anchored()
                .position_mode(AnchoredPositionMode::Local)
                .anchor(Anchor::BottomLeft)
                .attach(
                    Bounds::new(Point::default(), size(px(18.0), px(18.0))),
                    Anchor::TopLeft,
                )
                .offset(point(px(0.0), px(-6.0)))
                .snap_to_window_with_margin(px(8.0))
                .child(pop);
            this.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .child(deferred(popup).with_priority(20)),
            )
        })
}

pub type BannerAction = (
    String,
    Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
);

/// Bottom floating banner for error or toast confirmation.
pub fn floating_banner(
    message: String,
    is_error: bool,
    close_label: String,
    retry: Option<BannerAction>,
    left_offset: Pixels,
    p: ShisaPalette,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let (bg, border, fg) = if is_error {
        (p.red_soft, p.red_soft, p.red)
    } else {
        (p.green_soft, p.green_border, p.green)
    };
    deferred(
        div()
            .id("floating-banner")
            .test_support()
            .absolute()
            .left(left_offset)
            .right(px(16.0))
            .bottom(px(16.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .pl(px(14.0))
            .pr(px(10.0))
            .py(px(9.0))
            .bg(bg)
            .border_1()
            .border_color(border)
            .text_color(fg)
            .text_size(TEXT_SM)
            .shadow(p.banner_shadow())
            .child(div().flex_1().min_w_0().child(message))
            .when(is_error, |this| {
                this.when_some(retry, |this, (retry_label, on_retry)| {
                    this.child(
                        div()
                            .id("banner-retry")
                            .test_support()
                            .focusable()
                            .tab_stop(true)
                            .px(px(8.0))
                            .py(px(4.0))
                            .border_1()
                            .border_color(fg.opacity(0.35))
                            .text_size(TEXT_SM)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg)
                            .cursor_pointer()
                            .hover(move |style| style.bg(fg.opacity(0.14)))
                            .on_click(move |event, window, cx| on_retry(event, window, cx))
                            .child(retry_label),
                    )
                })
                .child(
                    div()
                        .id("banner-close")
                        .test_support()
                        .focusable()
                        .tab_stop(true)
                        .px(px(8.0))
                        .py(px(4.0))
                        .text_size(TEXT_SM)
                        .text_color(fg)
                        .cursor_pointer()
                        .hover(move |style| style.bg(fg.opacity(0.14)))
                        .on_click(on_close)
                        .child(close_label),
                )
            }),
    )
    .with_priority(45)
}

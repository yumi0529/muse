//! Small shared UI building blocks (line icons, avatars, setting rows).

use std::sync::Arc;

use gpui::{
    AnyElement, App, ClickEvent, Hsla, Image, IntoElement, ParentElement, Pixels, SharedString,
    Styled, Window, div, img, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    switch::Switch,
};

/// Lucide line icon by name, e.g. `icon("phone")`.
pub fn icon(name: &str) -> Icon {
    Icon::empty().path(SharedString::from(format!("icons/{name}.svg")))
}

/// Ghost icon button with a tooltip.
pub fn icon_button(id: impl Into<SharedString>, name: &str, tooltip: &str) -> Button {
    let id: SharedString = id.into();
    Button::new(gpui::ElementId::Name(id)).icon(icon(name)).ghost().tooltip(tooltip.to_owned())
}

fn initials(name: &str) -> String {
    name.trim_start_matches(['@', '#', '!'])
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "?".into())
}

fn color_for(seed: &str) -> Hsla {
    let hash = seed.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32);
    gpui::hsla((hash % 360) as f32 / 360.0, 0.45, 0.45, 1.0)
}

/// Round avatar: image if loaded, otherwise a coloured initial.
pub fn avatar(name: &str, seed: &str, image: Option<Arc<Image>>, size: Pixels) -> AnyElement {
    let base = div()
        .size(size)
        .flex_none()
        .rounded_full()
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center();
    match image {
        Some(image) => base.child(img(image).size(size).rounded_full()).into_any_element(),
        None => base
            .bg(color_for(seed))
            .text_color(gpui::white())
            .text_size(size * 0.45)
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child(initials(name))
            .into_any_element(),
    }
}

pub fn section_title(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    div()
        .pt_4()
        .pb_2()
        .text_sm()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
        .into_any_element()
}

/// A row with a label, an optional description and a control on the right.
pub fn setting_row(label: impl Into<SharedString>, description: impl Into<SharedString>, control: impl IntoElement, cx: &App) -> AnyElement {
    let description: SharedString = description.into();
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .py_2()
        .border_b_1()
        .border_color(cx.theme().border)
        .child(
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(div().child(label.into()))
                .when(!description.is_empty(), |d| {
                    d.child(div().text_xs().text_color(cx.theme().muted_foreground).child(description))
                }),
        )
        .child(control)
        .into_any_element()
}

pub fn toggle(
    id: &'static str,
    checked: bool,
    on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    Switch::new(id).checked(checked).on_click(on_change)
}

/// Segmented single-choice control made of small buttons.
pub fn segmented<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: &[(T, &'static str)],
    current: T,
    on_select: impl Fn(T, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let on_select = std::rc::Rc::new(on_select);
    let mut row = div().flex().gap_1();
    for (i, (value, label)) in options.iter().enumerate() {
        let value = *value;
        let cb = on_select.clone();
        let mut b = Button::new(gpui::ElementId::NamedInteger(id.into(), i as u64))
            .label(*label)
            .small()
            .on_click(move |_: &ClickEvent, window, cx| cb(value, window, cx));
        b = if value == current { b.primary() } else { b.outline() };
        row = row.child(b);
    }
    row
}

pub fn format_time(ts_ms: u64, use_24h: bool) -> String {
    use chrono::{Local, TimeZone};
    let Some(dt) = Local.timestamp_millis_opt(ts_ms as i64).single() else {
        return String::new();
    };
    if use_24h { dt.format("%H:%M").to_string() } else { dt.format("%-I:%M %p").to_string() }
}

pub fn format_date(ts_ms: u64) -> String {
    use chrono::{Duration, Local, TimeZone};
    let Some(dt) = Local.timestamp_millis_opt(ts_ms as i64).single() else {
        return String::new();
    };
    let today = Local::now().date_naive();
    let date = dt.date_naive();
    if date == today {
        super::i18n::t("今日", "Today").to_owned()
    } else if date == today - Duration::days(1) {
        super::i18n::t("昨日", "Yesterday").to_owned()
    } else {
        dt.format("%Y/%m/%d").to_string()
    }
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{bytes} B") } else { format!("{v:.1} {}", UNITS[i]) }
}

/// Simple modal overlay with a centred card.
pub fn modal(id: &'static str, width: Pixels, content: impl IntoElement, on_backdrop: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static, cx: &App) -> AnyElement {
    div()
        .id(id)
        .absolute()
        .inset_0()
        .bg(gpui::hsla(0., 0., 0., 0.45))
        .flex()
        .items_center()
        .justify_center()
        .on_click(on_backdrop)
        .child(
            div()
                .id(SharedString::from(format!("{id}-card")))
                .w(width)
                .max_h(gpui::relative(0.9))
                .overflow_y_scroll()
                .bg(cx.theme().background)
                .border_1()
                .border_color(cx.theme().border)
                .rounded_lg()
                .shadow_lg()
                .p_5()
                // Clicks inside the card must not close it.
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(content),
        )
        .into_any_element()
}

#[allow(dead_code)]
pub fn px_f(v: f32) -> Pixels {
    px(v)
}

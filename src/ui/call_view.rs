//! Call screen.
//! Top-right: phone / chat / info. Bottom-centre: mic▼ camera▼ screen share,
//! reactions, leave. Bottom-left: more menu. Bottom-right: spotlight/grid.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, App, ClickEvent, Context, EventEmitter, IntoElement, ParentElement, Render, RenderImage, SharedString,
    Styled, Window, div, img, prelude::*, px,
};
use gpui_component::{ActiveTheme as _, Sizable as _, button::{Button, ButtonVariants as _}};

use super::{
    i18n::t,
    widgets::{avatar, icon, icon_button},
};
use crate::call::{CallLayout, CallSnapshot, ParticipantView, capture::FrameSlot};
use crate::runtime;

pub enum CallViewEvent {
    ToggleChat,
    ToggleInfo,
    /// Leave the call screen (the call keeps running).
    ShowCall,
    OpenSettings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Menu {
    Mic,
    Camera,
    Reactions,
    More,
}

pub struct CallView {
    layout: CallLayout,
    menu: Option<Menu>,
    pinned: Option<String>,
    frames: HashMap<(String, bool), (u64, Arc<RenderImage>)>,
    devices: (Vec<String>, Vec<String>, Vec<String>),
}

impl EventEmitter<CallViewEvent> for CallView {}

impl CallView {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Repaint when a new video frame arrives (~15 fps).
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(66)).await;
            let alive = this.update(cx, |this, cx| {
                if this.frames_dirty(cx) {
                    cx.notify();
                }
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();
        Self { layout: CallLayout::Spotlight, menu: None, pinned: None, frames: HashMap::new(), devices: Default::default() }
    }

    fn frames_dirty(&self, cx: &App) -> bool {
        let snapshot = super::state(cx).call.snapshot();
        snapshot.participants.iter().any(|p| {
            [(false, &p.video), (true, &p.screen)].into_iter().any(|(screen, slot)| match slot {
                Some(slot) => self.frames.get(&(p.identity.clone(), screen)).map(|(g, _)| *g) != Some(slot.generation()),
                None => false,
            })
        })
    }

    fn frame_image(&mut self, identity: &str, screen: bool, slot: &FrameSlot, window: &mut Window) -> Option<Arc<RenderImage>> {
        let key = (identity.to_owned(), screen);
        let generation = slot.generation();
        if let Some((g, image)) = self.frames.get(&key) {
            if *g == generation {
                return Some(image.clone());
            }
        }
        let frame = slot.get()?;
        let buffer = image::RgbaImage::from_raw(frame.width, frame.height, (*frame.bgra).clone())?;
        // RenderImage expects BGRA, which is what the capture pipeline produces.
        let image = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
        if let Some((_, old)) = self.frames.insert(key, (generation, image.clone())) {
            let _ = window.drop_image(old);
        }
        Some(image)
    }

    fn toggle_menu(&mut self, menu: Menu, cx: &mut Context<Self>) {
        if menu == Menu::Mic || menu == Menu::Camera {
            self.devices = crate::call::CallManager::list_devices();
        }
        self.menu = if self.menu == Some(menu) { None } else { Some(menu) };
        cx.notify();
    }

    fn tile(&mut self, p: &ParticipantView, big: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let image = match (&p.screen, &p.video) {
            (Some(slot), _) if big => self.frame_image(&p.identity, true, slot, window),
            (_, Some(slot)) => self.frame_image(&p.identity, false, slot, window),
            (Some(slot), None) => self.frame_image(&p.identity, true, slot, window),
            _ => None,
        };
        let avatar_img = super::avatar_image(None, cx);
        let identity = p.identity.clone();
        div()
            .id(SharedString::from(format!("tile-{}-{big}", p.identity)))
            .relative()
            .size_full()
            .rounded_lg()
            .overflow_hidden()
            .bg(gpui::hsla(0., 0., 0.12, 1.))
            .border_2()
            .border_color(if p.speaking { theme.success } else { gpui::transparent_black() })
            .flex()
            .items_center()
            .justify_center()
            .child(match image {
                Some(image) => img(image).size_full().object_fit(gpui::ObjectFit::Contain).into_any_element(),
                None => avatar(&p.name, &p.identity, avatar_img, if big { px(96.) } else { px(48.) }),
            })
            .child(
                div()
                    .absolute()
                    .bottom(px(6.))
                    .left(px(6.))
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py_0p5()
                    .rounded_md()
                    .bg(gpui::hsla(0., 0., 0., 0.55))
                    .text_color(gpui::white())
                    .text_xs()
                    .when(p.audio_muted, |d| d.child(icon("mic-off").size_3()))
                    .child(p.name.clone()),
            )
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.pinned = if this.pinned.as_deref() == Some(identity.as_str()) { None } else { Some(identity.clone()) };
                this.layout = CallLayout::Spotlight;
                cx.notify();
            }))
            .into_any_element()
    }

    fn render_stage(&mut self, snapshot: &CallSnapshot, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        if snapshot.connecting && !snapshot.connected {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme.muted_foreground)
                .child(t("接続中…", "Connecting…"))
                .into_any_element();
        }
        let participants = snapshot.participants.clone();
        if participants.is_empty() {
            return div().flex_1().into_any_element();
        }
        match self.layout {
            CallLayout::Grid => {
                let n = participants.len();
                let cols = (n as f32).sqrt().ceil().max(1.0) as usize;
                let mut grid = div().flex_1().flex().flex_wrap().gap_2().p_2().content_center().justify_center();
                let basis = gpui::relative(1.0 / cols as f32 - 0.02);
                for p in &participants {
                    let tile = self.tile(p, false, window, cx);
                    grid = grid.child(div().w(basis).h(gpui::relative(1.0 / ((n + cols - 1) / cols) as f32 - 0.02)).child(tile));
                }
                grid.into_any_element()
            }
            CallLayout::Spotlight => {
                // Main: pinned > someone sharing their screen > active speaker > first remote.
                let main = self
                    .pinned
                    .as_ref()
                    .and_then(|id| participants.iter().find(|p| &p.identity == id))
                    .or_else(|| participants.iter().find(|p| p.screen.is_some()))
                    .or_else(|| participants.iter().find(|p| p.speaking && !p.is_local))
                    .or_else(|| participants.iter().find(|p| !p.is_local))
                    .or(participants.first())
                    .cloned();
                let Some(main) = main else { return div().into_any_element() };
                let big = self.tile(&main, true, window, cx);
                let mut strip = div().id("call-strip").flex().gap_2().h(px(120.)).overflow_x_scroll();
                for p in participants.iter().filter(|p| p.identity != main.identity) {
                    let tile = self.tile(p, false, window, cx);
                    strip = strip.child(div().w(px(180.)).h_full().flex_none().child(tile));
                }
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_2()
                    .min_h_0()
                    .child(div().flex_1().min_h_0().child(big))
                    .when(participants.len() > 1, |d| d.child(strip))
                    .into_any_element()
            }
        }
    }

    fn render_menu(&mut self, menu: Menu, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let settings = super::settings(cx).clone();
        let mut col = div()
            .absolute()
            .bottom(px(64.))
            .w(px(280.))
            .p_1()
            .rounded_md()
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .shadow_lg()
            .flex()
            .flex_col();
        col = match menu {
            Menu::More => col.left(px(12.)),
            _ => col.left(gpui::relative(0.5)).ml(px(-140.)),
        };
        let row = |id: String, label: String, checked: bool, cx: &App| {
            div()
                .id(SharedString::from(id))
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .rounded_sm()
                .cursor_pointer()
                .text_sm()
                .hover(|d| d.bg(cx.theme().list_hover))
                .child(div().w(px(16.)).child(if checked { icon("check").size_3().into_any_element() } else { div().into_any_element() }))
                .child(div().truncate().child(label))
        };
        match menu {
            Menu::Mic => {
                col = col.child(div().px_2().py_1().text_xs().text_color(theme.muted_foreground).child(t("マイク", "Microphone")));
                for (i, name) in self.devices.0.clone().into_iter().enumerate() {
                    let checked = settings.microphone.as_deref() == Some(name.as_str());
                    let n = name.clone();
                    col = col.child(row(format!("mic-{i}"), name, checked, cx).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let n = n.clone();
                        super::update_settings(cx, |s| s.microphone = Some(n));
                        this.menu = None;
                        cx.notify();
                    })));
                }
                col = col.child(div().px_2().py_1().text_xs().text_color(theme.muted_foreground).child(t("スピーカー", "Speaker")));
                for (i, name) in self.devices.1.clone().into_iter().enumerate() {
                    let checked = settings.speaker.as_deref() == Some(name.as_str());
                    let n = name.clone();
                    col = col.child(row(format!("spk-{i}"), name, checked, cx).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let n = n.clone();
                        super::update_settings(cx, |s| s.speaker = Some(n));
                        this.menu = None;
                        cx.notify();
                    })));
                }
                col = col.child(
                    div().px_2().py_1().text_xs().text_color(theme.muted_foreground).child(t(
                        "デバイスの変更は次回の通話から適用されます",
                        "Device changes apply to the next call",
                    )),
                );
            }
            Menu::Camera => {
                col = col.child(div().px_2().py_1().text_xs().text_color(theme.muted_foreground).child(t("カメラ", "Camera")));
                for (i, name) in self.devices.2.clone().into_iter().enumerate() {
                    let checked = settings.camera.as_deref() == Some(name.as_str());
                    let n = name.clone();
                    col = col.child(row(format!("cam-{i}"), name, checked, cx).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let n = n.clone();
                        super::update_settings(cx, |s| s.camera = Some(n));
                        this.menu = None;
                        cx.notify();
                    })));
                }
                if self.devices.2.is_empty() {
                    col = col.child(div().px_2().py_1().text_sm().child(t("カメラが見つかりません", "No camera found")));
                }
            }
            Menu::Reactions => {
                let mut r = div().flex().flex_wrap().gap_1().p_1();
                for (i, e) in ["👍", "👏", "😂", "❤️", "🎉", "😮", "🙋", "👋"].iter().enumerate() {
                    let emoji = e.to_string();
                    r = r.child(
                        div()
                            .id(SharedString::from(format!("call-rx-{i}")))
                            .text_2xl()
                            .px_1()
                            .rounded_md()
                            .cursor_pointer()
                            .hover(|d| d.bg(theme.list_hover))
                            .child(*e)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                let call = super::state(cx).call.clone();
                                let emoji = emoji.clone();
                                runtime::spawn(async move { call.send_reaction(emoji).await });
                                this.menu = None;
                                cx.notify();
                            })),
                    );
                }
                col = col.child(r);
            }
            Menu::More => {
                col = col
                    .child(row("more-settings".into(), t("音声とビデオの設定", "Voice & video settings").into(), false, cx).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.menu = None;
                            cx.emit(CallViewEvent::OpenSettings);
                        },
                    )))
                    .child(row("more-ns".into(), t("ノイズ抑制", "Noise suppression").into(), settings.noise_suppression, cx).on_click(
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            super::update_settings(cx, |s| s.noise_suppression = !s.noise_suppression);
                            cx.notify();
                        }),
                    ))
                    .child(row("more-ec".into(), t("エコーキャンセル", "Echo cancellation").into(), settings.echo_cancellation, cx).on_click(
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            super::update_settings(cx, |s| s.echo_cancellation = !s.echo_cancellation);
                            cx.notify();
                        }),
                    ));
            }
        }
        col.into_any_element()
    }
}

fn control(id: &'static str, icon_name: &'static str, tooltip: &'static str, active: bool) -> Button {
    let b = Button::new(id).icon(icon(icon_name)).tooltip(tooltip).large().rounded(px(999.));
    if active { b.primary() } else { b.outline() }
}

impl Render for CallView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let snapshot = super::state(cx).call.snapshot();
        let stage = self.render_stage(&snapshot, window, cx);
        let menu = self.menu.map(|m| self.render_menu(m, cx));
        let call = super::state(cx).call.clone();

        let (c1, c2, c3, c4) = (call.clone(), call.clone(), call.clone(), call.clone());
        let mic_muted = snapshot.mic_muted;
        let camera_on = snapshot.camera_on;
        let screen_on = snapshot.screen_on;
        let deafened = snapshot.deafened;

        let top = div()
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .h(px(52.))
            .flex_none()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(snapshot.e2ee, |d| {
                        d.child(icon("shield-check").size_4().text_color(theme.success))
                            .child(div().text_xs().text_color(theme.muted_foreground).child(t("通話はエンドツーエンド暗号化されています", "Call is end-to-end encrypted")))
                    }),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(icon_button("call-top-phone", "phone", t("タイムラインに戻る（通話は継続）", "Back to timeline (call continues)")).on_click(
                        cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(CallViewEvent::ShowCall)),
                    ))
                    .child(icon_button("call-top-chat", "message-square", t("チャット", "Chat")).on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.emit(CallViewEvent::ToggleChat)
                    })))
                    .child(icon_button("call-top-info", "info", t("ルーム情報", "Room info")).on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.emit(CallViewEvent::ToggleInfo)
                    }))),
            );

        let bottom = div()
            .relative()
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .h(px(72.))
            .flex_none()
            .child(icon_button("call-more", "ellipsis", t("その他", "More")).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_menu(Menu::More, cx))))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .child(
                                control("call-mic", if mic_muted { "mic-off" } else { "mic" }, t("マイク", "Microphone"), !mic_muted)
                                    .on_click(move |_, _, _| {
                                        let c = c1.clone();
                                        runtime::spawn(async move { c.set_mic_muted(!mic_muted).await });
                                    }),
                            )
                            .child(icon_button("call-mic-menu", "chevron-down", t("マイクとスピーカー", "Microphone & speaker")).xsmall().on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_menu(Menu::Mic, cx)),
                            )),
                    )
                    .child(
                        control("call-deafen", if deafened { "headphone-off" } else { "headphones" }, t("スピーカーミュート", "Deafen"), !deafened)
                            .on_click(move |_, _, _| {
                                let c = c4.clone();
                                runtime::spawn(async move { c.set_deafened(!deafened).await });
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .child(
                                control("call-cam", if camera_on { "video" } else { "video-off" }, t("カメラ", "Camera"), camera_on).on_click(
                                    cx.listener(move |_, _: &ClickEvent, _, cx| {
                                        let c = c2.clone();
                                        let cam = super::settings(cx).camera.clone();
                                        runtime::spawn(async move {
                                            if let Err(err) = c.set_camera(!camera_on, cam).await {
                                                tracing::warn!("camera: {err}");
                                            }
                                        });
                                    }),
                                ),
                            )
                            .child(icon_button("call-cam-menu", "chevron-down", t("カメラを選択", "Choose camera")).xsmall().on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_menu(Menu::Camera, cx)),
                            )),
                    )
                    .child(
                        control("call-screen", if screen_on { "screen-share-off" } else { "screen-share" }, t("画面共有", "Share screen"), screen_on)
                            .on_click(move |_, _, _| {
                                let c = c3.clone();
                                runtime::spawn(async move {
                                    if let Err(err) = c.set_screen_share(!screen_on).await {
                                        tracing::warn!("screen share: {err}");
                                    }
                                });
                            }),
                    )
                    .child(
                        control("call-react", "face-slightly-smiling", t("リアクション", "Reactions"), false)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_menu(Menu::Reactions, cx))),
                    )
                    .child(
                        Button::new("call-leave")
                            .icon(icon("phone-off"))
                            .tooltip(t("退出", "Leave"))
                            .danger()
                            .large()
                            .rounded_full()
                            .on_click(move |_, _, _| {
                                let c = call.clone();
                                runtime::spawn(async move { c.leave().await });
                            }),
                    ),
            )
            .child(
                icon_button(
                    "call-layout",
                    if self.layout == CallLayout::Grid { "spotlight" } else { "layout-grid" },
                    if self.layout == CallLayout::Grid { t("スポットライト表示", "Spotlight") } else { t("グリッド表示", "Grid") },
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.layout = if this.layout == CallLayout::Grid { CallLayout::Spotlight } else { CallLayout::Grid };
                    this.pinned = None;
                    cx.notify();
                })),
            )
            .children(menu);

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .child(top)
            .child(stage)
            .when_some(snapshot.error.clone(), |d, e| d.child(div().px_3().text_sm().text_color(theme.danger).child(e)))
            .child(bottom)
    }
}

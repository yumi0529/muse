//! Settings dialog with every section from the spec.

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, IntoElement, KeyDownEvent, ParentElement,
    PathPromptOptions, Render, SharedString, Styled, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    input::{Input, InputState},
    notification::Notification,
};
use matrix_sdk::ruma::OwnedUserId;
use zeroize::Zeroizing;

use super::{
    i18n::t,
    spawn_op, update_settings,
    widgets::{avatar, icon, section_title, segmented, setting_row, toggle},
};
use crate::hotkeys::{BindingProblem, action_label, keystroke_to_accelerator};
use crate::matrix::types::*;
use crate::settings::{GlobalAction, ImageSize, Language, MessageLayout, RoomSort, ThemeChoice, default_global_keybindings};

pub enum SettingsEvent {
    Close,
    Logout,
    AppearanceChanged,
    HotkeysChanged,
    StartVerification,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Account,
    Sessions,
    Appearance,
    Notifications,
    Preferences,
    Keyboard,
    Sidebar,
    VoiceVideo,
    Security,
    Encryption,
    Help,
}

const SECTIONS: [(Section, &str, &str, &str); 11] = [
    (Section::Account, "circle-user", "アカウント", "Account"),
    (Section::Sessions, "laptop", "セッション", "Sessions"),
    (Section::Appearance, "palette", "外観", "Appearance"),
    (Section::Notifications, "bell", "通知", "Notifications"),
    (Section::Preferences, "sparkles", "環境設定", "Preferences"),
    (Section::Keyboard, "keyboard", "キーボード", "Keyboard"),
    (Section::Sidebar, "list", "サイドバー", "Sidebar"),
    (Section::VoiceVideo, "mic", "音声とビデオ", "Voice & video"),
    (Section::Security, "shield", "セキュリティとプライバシー", "Security & privacy"),
    (Section::Encryption, "key-round", "暗号化", "Encryption"),
    (Section::Help, "circle-question-mark", "ヘルプと情報", "Help & about"),
];

pub struct SettingsView {
    section: Section,
    profile: Option<Profile>,
    display_name: Entity<InputState>,
    devices: Vec<DeviceInfo>,
    renaming: Option<String>,
    rename_input: Entity<InputState>,
    deleting: Option<Vec<String>>,
    password_input: Entity<InputState>,
    keywords: Vec<String>,
    keyword_input: Entity<InputState>,
    ignored: Vec<OwnedUserId>,
    ignore_input: Entity<InputState>,
    encryption: Option<EncryptionStatus>,
    shown_key: Option<Zeroizing<String>>,
    recovery_input: Entity<InputState>,
    reset_password: Entity<InputState>,
    hotkey_problems: Vec<BindingProblem>,
    capturing: Option<GlobalAction>,
    capture_focus: FocusHandle,
    server_versions: Vec<String>,
    audio_devices: (Vec<String>, Vec<String>, Vec<String>),
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl SettingsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            section: Section::Account,
            profile: None,
            display_name: cx.new(|cx| InputState::new(window, cx)),
            devices: Vec::new(),
            renaming: None,
            rename_input: cx.new(|cx| InputState::new(window, cx)),
            deleting: None,
            password_input: cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(t("パスワード", "Password"))),
            keywords: Vec::new(),
            keyword_input: cx.new(|cx| InputState::new(window, cx).placeholder(t("キーワード", "Keyword"))),
            ignored: Vec::new(),
            ignore_input: cx.new(|cx| InputState::new(window, cx).placeholder("@user:example.org")),
            encryption: None,
            shown_key: None,
            recovery_input: cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(t("リカバリーキー", "Recovery key"))),
            reset_password: cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(t("パスワード", "Password"))),
            hotkey_problems: Vec::new(),
            capturing: None,
            capture_focus: cx.focus_handle(),
            server_versions: Vec::new(),
            audio_devices: Default::default(),
        };
        this.reload(window, cx);
        this
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(service) = super::service(cx) else { return };
        let s = service.clone();
        spawn_op(window, cx, async move { s.own_profile().await }, |this, profile, window, cx| {
            let name = profile.display_name.clone().unwrap_or_default();
            this.display_name.update(cx, |i, cx| i.set_value(name, window, cx));
            this.profile = Some(profile);
            cx.notify();
        });
        let s = service.clone();
        spawn_op(window, cx, async move { s.devices().await }, |this, devices, _, cx| {
            this.devices = devices;
            cx.notify();
        });
        let s = service.clone();
        spawn_op(window, cx, async move { Ok(s.keywords().await) }, |this, k, _, cx| {
            this.keywords = k;
            cx.notify();
        });
        let s = service.clone();
        spawn_op(window, cx, async move { Ok(s.ignored_users().await) }, |this, u, _, cx| {
            this.ignored = u;
            cx.notify();
        });
        let s = service.clone();
        spawn_op(window, cx, async move { Ok(s.encryption_status().await) }, |this, e, _, cx| {
            this.encryption = Some(e);
            cx.notify();
        });
        let s = service;
        spawn_op(window, cx, async move { Ok(s.server_versions().await) }, |this, v, _, cx| {
            this.server_versions = v;
            cx.notify();
        });
    }

    pub fn set_hotkey_problems(&mut self, problems: Vec<BindingProblem>, cx: &mut Context<Self>) {
        self.hotkey_problems = problems;
        cx.notify();
    }

    fn on_capture_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(action) = self.capturing else { return };
        let ks = &event.keystroke;
        if ks.key == "escape" {
            self.capturing = None;
            cx.notify();
            return;
        }
        let mut mods = Vec::new();
        if ks.modifiers.control {
            mods.push("ctrl");
        }
        if ks.modifiers.alt {
            mods.push("alt");
        }
        if ks.modifiers.shift {
            mods.push("shift");
        }
        if ks.modifiers.platform {
            mods.push("super");
        }
        let Some(accel) = keystroke_to_accelerator(&mods, &ks.key) else { return };
        self.capturing = None;
        // Conflict with another action → unbind the other one and report.
        let settings = super::settings(cx).clone();
        let conflict = settings.global_keybindings.iter().find(|(a, b)| *a != action && b.eq_ignore_ascii_case(&accel)).map(|(a, _)| *a);
        update_settings(cx, |s| {
            if let Some(other) = conflict {
                s.set_binding(other, String::new());
            }
            s.set_binding(action, accel);
        });
        if let Some(other) = conflict {
            self.hotkey_problems.push(BindingProblem {
                action: other,
                message: format!("{} {}", action_label(action), t("に割り当てたため解除しました", "now uses this key; unbound")),
            });
        }
        cx.emit(SettingsEvent::HotkeysChanged);
        cx.notify();
    }

    // --- sections -------------------------------------------------------------

    fn account(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let profile = self.profile.clone();
        let image = super::avatar_image(profile.as_ref().and_then(|p| p.avatar.as_ref()), cx);
        let name = profile.as_ref().and_then(|p| p.display_name.clone()).unwrap_or_default();
        let uid = profile.as_ref().map(|p| p.user_id.to_string()).unwrap_or_default();
        let lang = super::settings(cx).language;
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .py_2()
                    .child(avatar(&name, &uid, image, px(72.)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_color(theme.muted_foreground).child(uid.clone()))
                            .child(Button::new("change-avatar").label(t("アバターを変更", "Change avatar")).small().outline().on_click(
                                cx.listener(|_, _: &ClickEvent, window, cx| {
                                    let paths = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
                                    cx.spawn_in(window, async move |this, cx| {
                                        if let Ok(Ok(Some(mut paths))) = paths.await {
                                            if let Some(path) = paths.pop() {
                                                let _ = this.update_in(cx, |_, window, cx| {
                                                    let Some(service) = super::service(cx) else { return };
                                                    spawn_op(window, cx, async move { service.set_avatar(path).await }, |this: &mut SettingsView, _, window, cx| {
                                                        this.reload(window, cx)
                                                    });
                                                });
                                            }
                                        }
                                    })
                                    .detach();
                                }),
                            )),
                    ),
            )
            .child(section_title(t("表示名", "Display name"), cx))
            .child(
                div().flex().gap_2().child(div().flex_1().child(Input::new(&self.display_name))).child(
                    Button::new("save-name").label(t("保存", "Save")).primary().on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        let Some(service) = super::service(cx) else { return };
                        let name = this.display_name.read(cx).value().trim().to_owned();
                        spawn_op(window, cx, async move { service.set_display_name(name).await }, |_, _, window, cx| {
                            window.push_notification(Notification::success(t("保存しました", "Saved")), cx);
                        });
                    })),
                ),
            )
            .child(section_title(t("言語", "Language"), cx))
            .child(segmented("lang", &[(Language::Japanese, "日本語"), (Language::English, "English")], lang, |l, _, cx| {
                update_settings(cx, |s| s.language = l)
            }))
            .child(div().pt_6().child(
                Button::new("logout").icon(icon("log-out")).label(t("ログアウト", "Sign out")).danger().on_click(cx.listener(
                    |_, _: &ClickEvent, _, cx| cx.emit(SettingsEvent::Logout),
                )),
            ))
            .into_any_element()
    }

    fn sessions(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let mut col = div().flex().flex_col().gap_2();
        let others: Vec<String> = self.devices.iter().filter(|d| !d.is_current).map(|d| d.device_id.clone()).collect();
        for d in self.devices.clone() {
            let did = d.device_id.clone();
            let renaming = self.renaming.as_deref() == Some(did.as_str());
            let last_seen = d
                .last_seen_ts
                .map(|ts| format!("{} {}", super::widgets::format_date(ts), super::widgets::format_time(ts, true)))
                .unwrap_or_default();
            let (r1, r2, del) = (did.clone(), did.clone(), did.clone());
            let display = d.display_name.clone().unwrap_or_else(|| did.clone());
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(icon("laptop").size_5())
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(display.clone()))
                                            .when(d.is_current, |x| x.child(div().text_xs().text_color(theme.primary).child(t("（このデバイス）", "(this device)")))),
                                    )
                                    .child(div().text_xs().text_color(theme.muted_foreground).child(format!(
                                        "{did} · {} · {}",
                                        d.last_seen_ip.clone().unwrap_or_default(),
                                        last_seen
                                    ))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .text_xs()
                                    .text_color(if d.verified { theme.success } else { theme.warning })
                                    .child(icon(if d.verified { "shield-check" } else { "shield" }).size_4())
                                    .child(if d.verified { t("検証済み", "Verified") } else { t("未検証", "Unverified") }),
                            ),
                    )
                    .when(renaming, |x| {
                        x.child(
                            div().flex().gap_1().child(div().flex_1().child(Input::new(&self.rename_input).small())).child(
                                Button::new(SharedString::from(format!("rename-ok-{r1}"))).label(t("保存", "Save")).small().primary().on_click(
                                    cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        let Some(service) = super::service(cx) else { return };
                                        let name = this.rename_input.read(cx).value().trim().to_owned();
                                        let id = r1.clone();
                                        this.renaming = None;
                                        spawn_op(window, cx, async move { service.rename_device(id, name).await }, |this, _, window, cx| {
                                            this.reload(window, cx)
                                        });
                                    }),
                                ),
                            ),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .child(Button::new(SharedString::from(format!("rename-{did}"))).label(t("名前を変更", "Rename")).xsmall().outline().on_click(
                                cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    let current = display.clone();
                                    this.rename_input.update(cx, |i, cx| i.set_value(current, window, cx));
                                    this.renaming = Some(r2.clone());
                                    cx.notify();
                                }),
                            ))
                            .when(!d.is_current && !d.verified, |x| {
                                x.child(Button::new(SharedString::from(format!("verify-{did}"))).label(t("検証", "Verify")).xsmall().outline().on_click(
                                    cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(SettingsEvent::StartVerification)),
                                ))
                            })
                            .when(!d.is_current, |x| {
                                x.child(Button::new(SharedString::from(format!("delete-{did}"))).label(t("サインアウト", "Sign out")).xsmall().danger().on_click(
                                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.deleting = Some(vec![del.clone()]);
                                        cx.notify();
                                    }),
                                ))
                            }),
                    ),
            );
        }
        if others.len() > 1 {
            col = col.child(
                Button::new("delete-others").label(t("他のすべてのセッションからサインアウト", "Sign out all other sessions")).danger().small().on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.deleting = Some(others.clone());
                        cx.notify();
                    }),
                ),
            );
        }
        if let Some(ids) = self.deleting.clone() {
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.danger)
                    .child(div().text_sm().child(format!("{} {}", ids.len(), t("件のセッションを削除します。パスワードで確認してください。", "session(s) will be removed. Confirm with your password."))))
                    .child(Input::new(&self.password_input))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(Button::new("delete-cancel").label(t("キャンセル", "Cancel")).outline().small().on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| {
                                    this.deleting = None;
                                    this.password_input.update(cx, |i, cx| i.set_value("", window, cx));
                                    cx.notify();
                                },
                            )))
                            .child(Button::new("delete-ok").label(t("削除", "Remove")).danger().small().on_click(cx.listener(
                                move |this, _: &ClickEvent, window, cx| {
                                    let Some(service) = super::service(cx) else { return };
                                    let pw = Zeroizing::new(this.password_input.read(cx).value().to_string());
                                    this.password_input.update(cx, |i, cx| i.set_value("", window, cx));
                                    this.deleting = None;
                                    let ids = ids.clone();
                                    spawn_op(window, cx, async move { service.delete_devices(ids, pw).await }, |this, _, window, cx| {
                                        this.reload(window, cx)
                                    });
                                },
                            ))),
                    ),
            );
        }
        col.into_any_element()
    }

    fn appearance(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let s = super::settings(cx).clone();
        let emit = cx.entity().downgrade();
        let changed = move |cx: &mut App| {
            if let Some(v) = emit.upgrade() {
                v.update(cx, |_, cx| cx.emit(SettingsEvent::AppearanceChanged));
            }
        };
        let (c1, c2, c3, c4, c5) = (changed.clone(), changed.clone(), changed.clone(), changed.clone(), changed.clone());
        div()
            .flex()
            .flex_col()
            .child(section_title(t("テーマ", "Theme"), cx))
            .child(segmented(
                "theme",
                &[(ThemeChoice::Dark, t("ダーク", "Dark")), (ThemeChoice::Light, t("ライト", "Light")), (ThemeChoice::System, t("システム", "System"))],
                s.theme,
                move |v, _, cx| {
                    update_settings(cx, |s| s.theme = v);
                    c1(cx);
                },
            ))
            .child(section_title(t("文字サイズ", "Font size"), cx))
            .child(segmented(
                "font",
                &[(12, "12"), (13, "13"), (14, "14"), (15, "15"), (16, "16"), (18, "18"), (20, "20")],
                s.font_size.round() as i32,
                move |v, _, cx| {
                    update_settings(cx, |s| s.font_size = v as f32);
                    c2(cx);
                },
            ))
            .child(section_title(t("メッセージのレイアウト", "Message layout"), cx))
            .child(segmented(
                "layout",
                &[(MessageLayout::Modern, t("モダン", "Modern")), (MessageLayout::Bubble, t("吹き出し", "Bubbles")), (MessageLayout::Irc, "IRC")],
                s.message_layout,
                move |v, _, cx| {
                    update_settings(cx, |s| s.message_layout = v);
                    c3(cx);
                },
            ))
            .child(section_title(t("タイムラインの画像サイズ", "Timeline image size"), cx))
            .child(segmented(
                "imgsize",
                &[(ImageSize::Small, t("小", "Small")), (ImageSize::Medium, t("中", "Medium")), (ImageSize::Large, t("大", "Large"))],
                s.image_size,
                move |v, _, cx| {
                    update_settings(cx, |s| s.image_size = v);
                    c4(cx);
                },
            ))
            .child(section_title(t("時刻表示", "Clock"), cx))
            .child(segmented("clock", &[(true, t("24時間", "24-hour")), (false, t("12時間", "12-hour"))], s.use_24h_clock, move |v, _, cx| {
                update_settings(cx, |s| s.use_24h_clock = v);
                c5(cx);
            }))
            .into_any_element()
    }

    fn notifications(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let s = super::settings(cx).clone();
        let mut keywords = div().flex().flex_wrap().gap_1();
        for k in self.keywords.clone() {
            let kk = k.clone();
            keywords = keywords.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pl_2()
                    .rounded_full()
                    .bg(theme.muted)
                    .text_sm()
                    .child(k.clone())
                    .child(super::widgets::icon_button(format!("kw-del-{k}"), "close", t("削除", "Remove")).xsmall().on_click(cx.listener(
                        move |_, _: &ClickEvent, window, cx| {
                            let Some(service) = super::service(cx) else { return };
                            let k = kk.clone();
                            spawn_op(window, cx, async move { service.remove_keyword(k).await }, |this: &mut SettingsView, _, window, cx| {
                                this.reload(window, cx)
                            });
                        },
                    ))),
            );
        }
        div()
            .flex()
            .flex_col()
            .child(setting_row(t("デスクトップ通知", "Desktop notifications"), "", toggle("n-desktop", s.desktop_notifications, |v, _, cx| {
                let v = *v;
                update_settings(cx, |s| s.desktop_notifications = v)
            }), cx))
            .child(setting_row(t("本文を表示", "Show message body"), t("オフにすると「新しいメッセージ」とだけ表示します", "When off, only \"New message\" is shown"), toggle("n-body", s.notification_show_body, |v, _, cx| {
                let v = *v;
                update_settings(cx, |s| s.notification_show_body = v)
            }), cx))
            .child(setting_row(t("通知音", "Sound"), "", toggle("n-sound", s.notification_sound, |v, _, cx| {
                let v = *v;
                update_settings(cx, |s| s.notification_sound = v)
            }), cx))
            .child(setting_row(t("メンションのみ", "Mentions only"), t("サーバーの通知ルールにも反映されます", "Also updates your server push rules"), toggle("n-mentions", s.mentions_only, |v, window, cx| {
                let v = *v;
                update_settings(cx, |s| s.mentions_only = v);
                if let Some(service) = super::service(cx) {
                    crate::runtime::spawn(async move { service.set_mentions_only(v).await });
                }
                let _ = window;
            }), cx))
            .child(section_title(t("キーワード", "Keywords"), cx))
            .child(keywords)
            .child(
                div().pt_2().flex().gap_2().child(div().flex_1().child(Input::new(&self.keyword_input).small())).child(
                    Button::new("kw-add").label(t("追加", "Add")).small().on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        let Some(service) = super::service(cx) else { return };
                        let k = this.keyword_input.read(cx).value().trim().to_owned();
                        if k.is_empty() {
                            return;
                        }
                        this.keyword_input.update(cx, |i, cx| i.set_value("", window, cx));
                        spawn_op(window, cx, async move { service.add_keyword(k).await }, |this, _, window, cx| this.reload(window, cx));
                    })),
                ),
            )
            .child(div().pt_4().text_sm().text_color(theme.muted_foreground).child(t(
                "ルームごとの通知設定は、ルーム情報パネルから変更できます。",
                "Per-room notification settings are in the room info panel.",
            )))
            .into_any_element()
    }

    fn preferences(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let s = super::settings(cx).clone();
        let emit = cx.entity().downgrade();
        let relayout = move |cx: &mut App| {
            if let Some(v) = emit.upgrade() {
                v.update(cx, |_, cx| cx.emit(SettingsEvent::AppearanceChanged));
            }
        };
        let (r1, r2) = (relayout.clone(), relayout.clone());
        div()
            .flex()
            .flex_col()
            .child(setting_row(t("既読通知を送信", "Send read receipts"), t("オフでも未読管理は非公開の既読で行います", "When off, a private receipt is used"), toggle("p-rr", s.send_read_receipts, |v, _, cx| {
                let v = *v;
                update_settings(cx, |s| s.send_read_receipts = v)
            }), cx))
            .child(setting_row(t("入力中通知を送信", "Send typing notifications"), "", toggle("p-typing", s.send_typing, |v, _, cx| {
                let v = *v;
                update_settings(cx, |s| s.send_typing = v)
            }), cx))
            .child(setting_row(t("Ctrl+Enter で送信", "Ctrl+Enter to send"), t("オンにすると Enter は改行になります（ルームを開き直すと反映）", "Enter inserts a newline (applies when the room is reopened)"), toggle("p-ctrl", s.ctrl_enter_to_send, |v, _, cx| {
                let v = *v;
                update_settings(cx, |s| s.ctrl_enter_to_send = v)
            }), cx))
            .child(setting_row("Markdown", t("メッセージを Markdown として送信", "Format messages with Markdown"), toggle("p-md", s.markdown, |v, _, cx| {
                let v = *v;
                update_settings(cx, |s| s.markdown = v)
            }), cx))
            .child(setting_row(t("絵文字の候補", "Emoji suggestions"), t(":smile のように入力すると候補を表示", "Suggest emoji while typing :smile"), toggle("p-emoji", s.emoji_suggestions, |v, _, cx| {
                let v = *v;
                update_settings(cx, |s| s.emoji_suggestions = v)
            }), cx))
            .child(setting_row(t("リンクのプレビュー", "Link previews"), t("ホームサーバー経由でタイトルと説明のみ取得", "Fetched via your homeserver; text only"), toggle("p-lp", s.link_previews, |v, _, cx| {
                let v = *v;
                update_settings(cx, |s| s.link_previews = v)
            }), cx))
            .child(setting_row(t("GIF・動画の自動再生", "Autoplay GIFs and videos"), "", toggle("p-auto", s.autoplay_media, |v, _, cx| {
                let v = *v;
                update_settings(cx, |s| s.autoplay_media = v)
            }), cx))
            .child(setting_row(t("参加・退出を表示", "Show join/leave events"), "", toggle("p-jl", s.show_join_leave, move |v, _, cx| {
                let v = *v;
                update_settings(cx, |s| s.show_join_leave = v);
                r1(cx);
            }), cx))
            .child(setting_row(t("他の人の既読を表示", "Show others' read receipts"), "", toggle("p-rrs", s.show_read_receipts, move |v, _, cx| {
                let v = *v;
                update_settings(cx, |s| s.show_read_receipts = v);
                r2(cx);
            }), cx))
            .into_any_element()
    }

    fn keyboard(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let s = super::settings(cx).clone();
        let shortcuts = [
            ("Ctrl+K", t("ルームを検索", "Search rooms")),
            ("Enter", t("送信（Ctrl+Enter 設定時は改行）", "Send (newline when Ctrl+Enter is on)")),
            ("Shift+Enter", t("改行", "Newline")),
            ("Esc", t("ダイアログを閉じる", "Close dialog")),
        ];
        let mut list = div().flex().flex_col();
        for (k, d) in shortcuts {
            list = list.child(setting_row(d, "", div().px_2().py_0p5().rounded_sm().bg(theme.muted).text_sm().child(k), cx));
        }
        let mut globals = div().flex().flex_col();
        for action in GlobalAction::ALL {
            let binding = s.binding_for(action);
            let capturing = self.capturing == Some(action);
            let label = if capturing {
                t("キーを押してください（Esc で取消）", "Press keys (Esc to cancel)").to_owned()
            } else if binding.is_empty() {
                t("未設定", "Not set").to_owned()
            } else {
                binding.replace("Key", "").replace("Digit", "")
            };
            let problem = self.hotkey_problems.iter().find(|p| p.action == action).map(|p| p.message.clone());
            globals = globals.child(setting_row(
                action_label(action),
                problem.unwrap_or_default(),
                div()
                    .flex()
                    .gap_1()
                    .child(
                        Button::new(SharedString::from(format!("bind-{action:?}")))
                            .label(label)
                            .small()
                            .when(capturing, |b| b.primary())
                            .when(!capturing, |b| b.outline())
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.capturing = Some(action);
                                this.capture_focus.focus(window, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        super::widgets::icon_button(format!("unbind-{action:?}"), "close", t("割り当て解除", "Unbind")).small().on_click(cx.listener(
                            move |_, _: &ClickEvent, _, cx| {
                                update_settings(cx, |s| s.set_binding(action, String::new()));
                                cx.emit(SettingsEvent::HotkeysChanged);
                            },
                        )),
                    ),
                cx,
            ));
        }
        div()
            .flex()
            .flex_col()
            .child(section_title(t("ショートカット", "Shortcuts"), cx))
            .child(list)
            .child(section_title(t("グローバルキーバインド（アプリが非アクティブでも有効）", "Global keybinds (work without focus)"), cx))
            .child(div().text_xs().text_color(theme.muted_foreground).pb_2().child(t(
                "OS のホットキー登録 API のみを使用します。登録したキー以外は監視・記録・送信しません。",
                "Uses the OS hotkey registration API only. No other keys are monitored, recorded or sent.",
            )))
            .child(globals)
            .child(
                div().pt_3().child(Button::new("reset-binds").label(t("既定に戻す", "Reset to defaults")).small().outline().on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        update_settings(cx, |s| s.global_keybindings = default_global_keybindings());
                        this.hotkey_problems.clear();
                        cx.emit(SettingsEvent::HotkeysChanged);
                    },
                ))),
            )
            .into_any_element()
    }

    fn sidebar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let s = super::settings(cx).clone();
        div()
            .flex()
            .flex_col()
            .child(section_title(t("並び順", "Sort"), cx))
            .child(segmented("sort", &[(RoomSort::Recent, t("最近の活動", "Activity")), (RoomSort::Name, t("名前", "Name"))], s.room_sort, |v, _, cx| {
                update_settings(cx, |s| s.room_sort = v)
            }))
            .child(setting_row(t("メッセージのプレビュー", "Message previews"), "", toggle("s-prev", s.room_previews, |v, _, cx| {
                let v = *v;
                update_settings(cx, |s| s.room_previews = v)
            }), cx))
            .child(setting_row(t("未読バッジ", "Unread badges"), "", toggle("s-badge", s.unread_badges, |v, _, cx| {
                let v = *v;
                update_settings(cx, |s| s.unread_badges = v)
            }), cx))
            .into_any_element()
    }

    fn voice_video(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let s = super::settings(cx).clone();
        if self.audio_devices.0.is_empty() && self.audio_devices.1.is_empty() && self.audio_devices.2.is_empty() {
            self.audio_devices = crate::call::CallManager::list_devices();
        }
        let (mics, speakers, cams) = self.audio_devices.clone();
        fn device_list(
            id: &'static str,
            devices: Vec<String>,
            current: Option<String>,
            set: fn(&mut crate::settings::Settings, Option<String>),
            cx: &mut Context<SettingsView>,
        ) -> AnyElement {
            let theme = cx.theme().clone();
            let mut col = div().flex().flex_col().gap_0p5();
            let mut all = vec![(None, t("システムの既定", "System default").to_owned())];
            all.extend(devices.into_iter().map(|d| (Some(d.clone()), d)));
            for (i, (value, label)) in all.into_iter().enumerate() {
                let selected = value == current;
                col = col.child(
                    div()
                        .id(SharedString::from(format!("{id}-{i}")))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .text_sm()
                        .when(selected, |d| d.bg(theme.list_active))
                        .hover(|d| d.bg(theme.list_hover))
                        .child(div().w(px(16.)).child(if selected { icon("check").size_3().into_any_element() } else { div().into_any_element() }))
                        .child(label)
                        .on_click(move |_, _, cx| {
                            let v = value.clone();
                            update_settings(cx, |s| set(s, v));
                        }),
                );
            }
            col.into_any_element()
        }
        div()
            .flex()
            .flex_col()
            .child(section_title(t("マイク", "Microphone"), cx))
            .child(device_list("dev-mic", mics, s.microphone.clone(), |s, v| s.microphone = v, cx))
            .child(section_title(t("スピーカー", "Speaker"), cx))
            .child(device_list("dev-spk", speakers, s.speaker.clone(), |s, v| s.speaker = v, cx))
            .child(section_title(t("カメラ", "Camera"), cx))
            .child(device_list("dev-cam", cams, s.camera.clone(), |s, v| s.camera = v, cx))
            .child(section_title(t("音声処理", "Audio processing"), cx))
            .child(setting_row(t("ノイズ抑制", "Noise suppression"), "", toggle("v-ns", s.noise_suppression, |v, _, cx| {
                let v = *v;
                update_settings(cx, |s| s.noise_suppression = v)
            }), cx))
            .child(setting_row(t("エコーキャンセル", "Echo cancellation"), "", toggle("v-ec", s.echo_cancellation, |v, _, cx| {
                let v = *v;
                update_settings(cx, |s| s.echo_cancellation = v)
            }), cx))
            .child(div().pt_2().text_xs().text_color(theme.muted_foreground).child(t(
                "変更は次に参加する通話から反映されます。",
                "Changes apply from the next call you join.",
            )))
            .into_any_element()
    }

    fn security(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let mut list = div().flex().flex_col();
        for user in self.ignored.clone() {
            let u = user.clone();
            list = list.child(setting_row(
                user.to_string(),
                "",
                Button::new(SharedString::from(format!("unignore-{user}"))).label(t("解除", "Unignore")).small().outline().on_click(cx.listener(
                    move |_, _: &ClickEvent, window, cx| {
                        let Some(service) = super::service(cx) else { return };
                        let u = u.clone();
                        spawn_op(window, cx, async move { service.unignore_user(u).await }, |this: &mut SettingsView, _, window, cx| {
                            this.reload(window, cx)
                        });
                    },
                )),
                cx,
            ));
        }
        if self.ignored.is_empty() {
            list = list.child(div().text_sm().text_color(theme.muted_foreground).child(t("無視しているユーザーはいません", "No ignored users")));
        }
        div()
            .flex()
            .flex_col()
            .child(section_title(t("無視しているユーザー", "Ignored users"), cx))
            .child(list)
            .child(
                div().pt_3().flex().gap_2().child(div().flex_1().child(Input::new(&self.ignore_input).small())).child(
                    Button::new("ignore-add").label(t("無視する", "Ignore")).small().on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        let Some(service) = super::service(cx) else { return };
                        let user = this.ignore_input.read(cx).value().trim().to_owned();
                        if user.is_empty() {
                            return;
                        }
                        this.ignore_input.update(cx, |i, cx| i.set_value("", window, cx));
                        spawn_op(window, cx, async move { service.ignore_user(user).await }, |this, _, window, cx| this.reload(window, cx));
                    })),
                ),
            )
            .child(section_title(t("プライバシー", "Privacy"), cx))
            .child(div().text_sm().text_color(theme.muted_foreground).child(t(
                "Muse はクラッシュレポートや利用統計を送信しません。アクセストークンと暗号鍵は OS の資格情報ストアにのみ保存されます。",
                "Muse never sends crash reports or analytics. Access tokens and keys are stored only in the OS credential store.",
            )))
            .into_any_element()
    }

    fn encryption(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let Some(enc) = self.encryption.clone() else {
            return div().text_color(theme.muted_foreground).child(t("読み込み中…", "Loading…")).into_any_element();
        };
        let status_row = |label: &'static str, ok: bool, detail: String, cx: &App| {
            setting_row(
                label,
                detail,
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_sm()
                    .text_color(if ok { cx.theme().success } else { cx.theme().warning })
                    .child(icon(if ok { "shield-check" } else { "shield" }).size_4())
                    .child(if ok { "OK" } else { "—" }),
                cx,
            )
        };
        let mut col = div()
            .flex()
            .flex_col()
            .child(section_title(t("状態", "Status"), cx))
            .child(status_row(t("このデバイスの検証", "This device verified"), enc.device_verified, String::new(), cx))
            .child(status_row(t("クロス署名", "Cross-signing"), enc.cross_signing_ready, String::new(), cx))
            .child(status_row(t("回復（リカバリー）", "Recovery"), enc.recovery_enabled, enc.recovery_state.clone(), cx))
            .child(status_row(t("鍵のバックアップ", "Key backup"), enc.backup_enabled, enc.backup_state.clone(), cx));

        if let Some(key) = &self.shown_key {
            let k = key.to_string();
            col = col.child(
                div()
                    .mt_3()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.warning)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(t(
                        "リカバリーキー（この画面を閉じると二度と表示されません。安全な場所に保管してください）",
                        "Recovery key (shown only once — store it somewhere safe)",
                    )))
                    .child(div().font_family(cx.theme().mono_font_family.clone()).text_lg().child(k.clone()))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(Button::new("copy-key").label(t("コピー", "Copy")).small().on_click(move |_, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(k.clone()));
                            }))
                            .child(Button::new("hide-key").label(t("保管しました", "I've saved it")).small().primary().on_click(cx.listener(
                                |this, _: &ClickEvent, _, cx| {
                                    this.shown_key = None;
                                    cx.notify();
                                },
                            ))),
                    ),
            );
        }

        col = col
            .child(section_title(t("リカバリーキー", "Recovery key"), cx))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .when(!enc.recovery_enabled, |d| {
                        d.child(Button::new("enable-recovery").label(t("回復を設定", "Set up recovery")).small().primary().on_click(cx.listener(
                            |_, _: &ClickEvent, window, cx| {
                                let Some(service) = super::service(cx) else { return };
                                spawn_op(window, cx, async move { service.enable_recovery().await }, |this, key, window, cx| {
                                    this.shown_key = Some(key);
                                    this.reload(window, cx);
                                });
                            },
                        )))
                    })
                    .when(enc.recovery_enabled, |d| {
                        d.child(Button::new("reset-key").label(t("リカバリーキーを再発行", "Reset recovery key")).small().outline().on_click(cx.listener(
                            |_, _: &ClickEvent, window, cx| {
                                let Some(service) = super::service(cx) else { return };
                                spawn_op(window, cx, async move { service.reset_recovery_key().await }, |this, key, window, cx| {
                                    this.shown_key = Some(key);
                                    this.reload(window, cx);
                                });
                            },
                        )))
                    }),
            )
            .child(div().pt_2().text_sm().child(t("リカバリーキーで鍵を復元（入力したキーは保存されません）", "Restore keys with a recovery key (never stored)")))
            .child(
                div().pt_1().flex().gap_2().child(div().flex_1().child(Input::new(&self.recovery_input).small())).child(
                    Button::new("recover").label(t("復元", "Restore")).small().on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        let Some(service) = super::service(cx) else { return };
                        let key = Zeroizing::new(this.recovery_input.read(cx).value().to_string());
                        this.recovery_input.update(cx, |i, cx| i.set_value("", window, cx));
                        spawn_op(window, cx, async move { service.recover(key).await }, |this, _, window, cx| {
                            window.push_notification(Notification::success(t("復元しました", "Restored")), cx);
                            this.reload(window, cx);
                        });
                    })),
                ),
            )
            .child(section_title(t("暗号化アイデンティティのリセット", "Reset cryptographic identity"), cx))
            .child(div().text_sm().text_color(theme.danger).child(t(
                "他のデバイスの検証がすべて解除され、バックアップのない過去のメッセージは読めなくなります。他に方法がない場合のみ実行してください。",
                "All other devices become unverified and history without a backup becomes unreadable. Only do this as a last resort.",
            )))
            .child(
                div().pt_1().flex().gap_2().child(div().flex_1().child(Input::new(&self.reset_password).small())).child(
                    Button::new("reset-identity").label(t("リセット", "Reset")).small().danger().on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            let Some(service) = super::service(cx) else { return };
                            let pw = Zeroizing::new(this.reset_password.read(cx).value().to_string());
                            this.reset_password.update(cx, |i, cx| i.set_value("", window, cx));
                            spawn_op(window, cx, async move { service.reset_identity(pw).await }, |this, key, window, cx| {
                                this.shown_key = Some(key);
                                this.reload(window, cx);
                            });
                        },
                    )),
                ),
            );
        col.into_any_element()
    }

    fn help(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let hs = super::service(cx).map(|s| s.homeserver()).unwrap_or_default();
        div()
            .flex()
            .flex_col()
            .child(setting_row(t("バージョン", "Version"), "", div().child(env!("CARGO_PKG_VERSION")), cx))
            .child(setting_row(t("ホームサーバー", "Homeserver"), self.server_versions.join(", "), div().text_sm().child(hs), cx))
            .child(setting_row(
                t("キャッシュを消去", "Clear cache"),
                t("画像キャッシュを消去します（暗号化DBは保持）", "Clears the media cache (the encrypted store is kept)"),
                Button::new("clear-cache").label(t("消去", "Clear")).small().outline().on_click(|_, window, cx| {
                    super::state(cx).media.clone().update(cx, |m, cx| {
                        m.clear();
                        cx.notify();
                    });
                    let dir = crate::paths::cache_dir();
                    let _ = std::fs::remove_dir_all(&dir);
                    window.push_notification(Notification::success(t("消去しました", "Cleared")), cx);
                }),
                cx,
            ))
            .child(div().pt_4().text_xs().text_color(theme.muted_foreground).child(
                "Muse — Matrix client. Licensed under Apache-2.0. Built with GPUI, gpui-component, matrix-rust-sdk and the LiveKit Rust SDK.",
            ))
            .into_any_element()
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mut nav = div().flex().flex_col().gap_0p5().w(px(220.)).flex_none().pr_3().border_r_1().border_color(theme.border);
        for (section, icon_name, ja, en) in SECTIONS {
            let selected = self.section == section;
            nav = nav.child(
                div()
                    .id(SharedString::from(format!("nav-{en}")))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1p5()
                    .rounded_md()
                    .cursor_pointer()
                    .text_sm()
                    .when(selected, |d| d.bg(theme.list_active))
                    .hover(|d| d.bg(theme.list_hover))
                    .child(icon(icon_name).size_4())
                    .child(t(ja, en))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.section = section;
                        this.capturing = None;
                        cx.notify();
                    })),
            );
        }
        let title = SECTIONS.iter().find(|(s, ..)| *s == self.section).map(|(_, _, ja, en)| t(ja, en)).unwrap_or_default();
        let content = match self.section {
            Section::Account => self.account(cx),
            Section::Sessions => self.sessions(cx),
            Section::Appearance => self.appearance(cx),
            Section::Notifications => self.notifications(cx),
            Section::Preferences => self.preferences(cx),
            Section::Keyboard => self.keyboard(cx),
            Section::Sidebar => self.sidebar(cx),
            Section::VoiceVideo => self.voice_video(cx),
            Section::Security => self.security(cx),
            Section::Encryption => self.encryption(cx),
            Section::Help => self.help(cx),
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .h(px(620.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_xl().font_weight(gpui::FontWeight::BOLD).child(t("設定", "Settings")))
                    .child(super::widgets::icon_button("settings-close", "close", t("閉じる", "Close")).on_click(cx.listener(
                        |_, _: &ClickEvent, _, cx| cx.emit(SettingsEvent::Close),
                    ))),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(nav)
                    .child(
                        div()
                            .id("settings-content")
                            .track_focus(&self.capture_focus)
                            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.on_capture_key(ev, window, cx)))
                            .flex_1()
                            .min_w_0()
                            .pl_4()
                            .overflow_y_scroll()
                            .child(div().text_lg().font_weight(gpui::FontWeight::SEMIBOLD).pb_2().child(title))
                            .child(content),
                    ),
            )
    }
}

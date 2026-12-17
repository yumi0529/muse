//! Main client layout: space rail | room list | room (timeline or call) | room info.

use std::collections::{HashMap, HashSet};

use gpui::{
    App, ClickEvent, Context, Entity, FocusHandle, Focusable, IntoElement, KeyBinding, ParentElement, Render,
    SharedString, Styled, Subscription, WeakEntity, Window, actions, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Selectable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    input::{Input, InputState},
    notification::Notification,
};
use matrix_sdk::ruma::{OwnedRoomId, OwnedUserId, UserId};

use super::{
    app::MuseApp,
    call_view::{CallView, CallViewEvent},
    i18n::t,
    settings_view::{SettingsEvent, SettingsView},
    spawn_op,
    timeline_view::RoomView,
    widgets::{avatar, icon, icon_button, modal, toggle},
};
use crate::call::{CallEvent, MediaPrefs};
use crate::hotkeys::HotkeyEvent;
use crate::matrix::types::*;
use crate::notifications;
use crate::runtime;
use crate::settings::{GlobalAction, RoomSort};

actions!(muse, [FocusSearch, CloseOverlay]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(if cfg!(target_os = "macos") { "cmd-k" } else { "ctrl-k" }, FocusSearch, None),
        KeyBinding::new("escape", CloseOverlay, Some("MainView")),
    ]);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RoomFilter {
    Unread,
    People,
    Rooms,
    Mentions,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CreateKind {
    Room,
    Dm,
    Join,
}

enum Overlay {
    Settings(Entity<SettingsView>, Subscription),
    Create(CreateKind),
    Verification(VerificationUpdate),
    Recovery,
}

pub struct MainView {
    app: WeakEntity<MuseApp>,
    focus: FocusHandle,
    rooms: Vec<RoomSummary>,
    space_children: HashMap<OwnedRoomId, HashSet<OwnedRoomId>>,
    space_tree_pending: bool,
    known_space_count: usize,
    selected_space: Option<OwnedRoomId>,
    selected_room: Option<OwnedRoomId>,
    room_view: Option<Entity<RoomView>>,
    search: Entity<InputState>,
    filter: Option<RoomFilter>,
    typing: HashMap<OwnedRoomId, Vec<String>>,
    sync_status: SyncStatus,
    show_info: bool,
    details: Option<RoomDetails>,
    invite_input: Entity<InputState>,
    overlay: Option<Overlay>,
    plus_menu_open: bool,
    create_name: Entity<InputState>,
    create_topic: Entity<InputState>,
    create_encrypted: bool,
    target_input: Entity<InputState>,
    recovery_input: Entity<InputState>,
    encryption: Option<EncryptionStatus>,
    call_view: Entity<CallView>,
    in_call_view: bool,
    call_show_chat: bool,
    _subs: Vec<Subscription>,
}

impl MainView {
    pub fn new(app: WeakEntity<MuseApp>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t("検索 (Ctrl+K)", "Search (Ctrl+K)")));
        let invite_input = cx.new(|cx| InputState::new(window, cx).placeholder("@user:example.org"));
        let create_name = cx.new(|cx| InputState::new(window, cx).placeholder(t("ルーム名", "Room name")));
        let create_topic = cx.new(|cx| InputState::new(window, cx).placeholder(t("トピック（任意）", "Topic (optional)")));
        let target_input = cx.new(|cx| InputState::new(window, cx));
        let recovery_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("リカバリーキー", "Recovery key")).masked(true));
        let call_view = cx.new(|cx| CallView::new(window, cx));
        let media = super::state(cx).media.clone();
        let mut subs = vec![
            cx.observe(&search, |_, _, cx| cx.notify()),
            cx.observe(&media, |_, _, cx| cx.notify()),
        ];
        subs.push(cx.subscribe_in(&call_view, window, |this, _, ev: &CallViewEvent, window, cx| match ev {
            CallViewEvent::ToggleChat => {
                this.call_show_chat = !this.call_show_chat;
                cx.notify();
            }
            CallViewEvent::ToggleInfo => this.toggle_info(window, cx),
            CallViewEvent::ShowCall => {
                this.in_call_view = false;
                cx.notify();
            }
            CallViewEvent::OpenSettings => this.open_settings(window, cx),
        }));
        let mut this = Self {
            app,
            focus: cx.focus_handle(),
            rooms: Vec::new(),
            space_children: HashMap::new(),
            space_tree_pending: false,
            known_space_count: usize::MAX,
            selected_space: None,
            selected_room: None,
            room_view: None,
            search,
            filter: None,
            typing: HashMap::new(),
            sync_status: SyncStatus::Starting,
            show_info: false,
            details: None,
            invite_input,
            overlay: None,
            plus_menu_open: false,
            create_name,
            create_topic,
            create_encrypted: true,
            target_input,
            recovery_input,
            encryption: None,
            call_view,
            in_call_view: false,
            call_show_chat: false,
            _subs: subs,
        };
        this.refresh_encryption(window, cx);
        this
    }

    // --- events ------------------------------------------------------------

    pub fn on_matrix_event(&mut self, event: MatrixEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            MatrixEvent::SyncStatus(status) => self.sync_status = status,
            MatrixEvent::Rooms(rooms) => {
                let spaces = rooms.iter().filter(|r| r.is_space).count();
                self.rooms = rooms;
                if spaces != self.known_space_count {
                    self.known_space_count = spaces;
                    self.refresh_space_tree(window, cx);
                }
            }
            MatrixEvent::Typing { room_id, users } => {
                if let (Some(view), Some(sel)) = (&self.room_view, &self.selected_room) {
                    if *sel == room_id {
                        let users = users.clone();
                        view.update(cx, |v, cx| v.set_typing(users, cx));
                    }
                }
                self.typing.insert(room_id, users);
            }
            MatrixEvent::Notification(info) => {
                let settings = super::settings(cx).clone();
                let focused = window.is_window_active() && self.selected_room.as_ref() == Some(&info.room_id);
                if notifications::should_notify(&settings, &info, focused) {
                    notifications::show(&settings, &info);
                }
            }
            MatrixEvent::Verification(update) => {
                self.overlay = Some(Overlay::Verification(update));
                if let Some(Overlay::Verification(u)) = &self.overlay {
                    if matches!(u.phase, VerificationPhase::Done) {
                        self.refresh_encryption(window, cx);
                    }
                }
            }
            MatrixEvent::EncryptionChanged => self.refresh_encryption(window, cx),
            MatrixEvent::ProfileChanged(_) | MatrixEvent::IgnoredUsers(_) => {
                if let Some(Overlay::Settings(view, _)) = &self.overlay {
                    view.update(cx, |v, cx| v.reload(window, cx));
                }
            }
            MatrixEvent::CallMembersChanged { .. } => {}
            MatrixEvent::SessionInvalidated(_) => {}
        }
        cx.notify();
    }

    pub fn on_call_event(&mut self, event: CallEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            CallEvent::Changed => {}
            CallEvent::Ended(reason) => {
                self.in_call_view = false;
                self.call_show_chat = false;
                if let Some(reason) = reason {
                    window.push_notification(Notification::error(reason), cx);
                }
            }
        }
        self.call_view.update(cx, |_, cx| cx.notify());
        cx.notify();
    }

    pub fn on_hotkey(&mut self, event: HotkeyEvent, window: &mut Window, cx: &mut Context<Self>) {
        let call = super::state(cx).call.clone();
        let snapshot = call.snapshot();
        match event {
            HotkeyEvent::Triggered(GlobalAction::JoinLeaveCall) => {
                if call.is_active() {
                    self.leave_call(cx);
                } else if let Some(room) = self.selected_room.clone() {
                    self.join_call(room, window, cx);
                }
            }
            _ if !snapshot.connected => {}
            HotkeyEvent::Triggered(GlobalAction::ToggleMute) => {
                runtime::spawn(async move { call.set_mic_muted(!snapshot.mic_muted).await });
            }
            HotkeyEvent::Triggered(GlobalAction::ToggleDeafen) => {
                runtime::spawn(async move { call.set_deafened(!snapshot.deafened).await });
            }
            HotkeyEvent::Triggered(GlobalAction::ToggleCamera) => {
                let cam = super::settings(cx).camera.clone();
                runtime::spawn(async move { call.set_camera(!snapshot.camera_on, cam).await });
            }
            HotkeyEvent::Triggered(GlobalAction::ToggleScreenShare) => {
                runtime::spawn(async move { call.set_screen_share(!snapshot.screen_on).await });
            }
            HotkeyEvent::HoldStart(GlobalAction::PushToTalk) | HotkeyEvent::HoldEnd(GlobalAction::PushToMute) => {
                runtime::spawn(async move { call.set_mic_muted(false).await });
            }
            HotkeyEvent::HoldEnd(GlobalAction::PushToTalk) | HotkeyEvent::HoldStart(GlobalAction::PushToMute) => {
                runtime::spawn(async move { call.set_mic_muted(true).await });
            }
            _ => {}
        }
    }

    // --- operations --------------------------------------------------------

    fn refresh_space_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.space_tree_pending {
            return;
        }
        let Some(service) = super::service(cx) else { return };
        self.space_tree_pending = true;
        spawn_op(window, cx, async move { Ok(service.space_tree().await) }, |this, tree, _, cx| {
            this.space_tree_pending = false;
            this.space_children = tree.into_iter().map(|(s, c)| (s, c.into_iter().collect())).collect();
            cx.notify();
        });
    }

    fn refresh_encryption(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(service) = super::service(cx) else { return };
        spawn_op(window, cx, async move { Ok(service.encryption_status().await) }, |this, status, _, cx| {
            this.encryption = Some(status);
            cx.notify();
        });
    }

    fn select_room(&mut self, room_id: OwnedRoomId, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_room.as_ref() == Some(&room_id) {
            return;
        }
        let summary = self.rooms.iter().find(|r| r.room_id == room_id).cloned();
        if summary.as_ref().map(|s| s.membership != Membership::Joined).unwrap_or(false) {
            // Invites are handled from the list; nothing to open yet.
            return;
        }
        self.selected_room = Some(room_id.clone());
        let typing = self.typing.get(&room_id).cloned().unwrap_or_default();
        let view = cx.new(|cx| RoomView::new(room_id.clone(), window, cx));
        view.update(cx, |v, cx| v.set_typing(typing, cx));
        self.room_view = Some(view);
        self.details = None;
        let call = super::state(cx).call.snapshot();
        self.in_call_view = call.room_id.as_ref() == Some(&room_id) && (call.connected || call.connecting);
        if self.show_info {
            self.load_details(window, cx);
        }
        cx.notify();
    }

    fn load_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(service), Some(room_id)) = (super::service(cx), self.selected_room.clone()) else { return };
        spawn_op(window, cx, async move { service.room_details(room_id).await }, |this, details, _, cx| {
            if this.selected_room.as_ref() == Some(&details.room_id) {
                this.details = Some(details);
                cx.notify();
            }
        });
    }

    fn toggle_info(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_info = !self.show_info;
        if self.show_info {
            self.load_details(window, cx);
        }
        cx.notify();
    }

    pub fn join_call(&mut self, room_id: OwnedRoomId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(service) = super::service(cx) else { return };
        let s = super::settings(cx);
        let prefs = MediaPrefs {
            microphone: s.microphone.clone(),
            speaker: s.speaker.clone(),
            camera: s.camera.clone(),
            noise_suppression: s.noise_suppression,
            echo_cancellation: s.echo_cancellation,
        };
        let call = super::state(cx).call.clone();
        self.in_call_view = true;
        if self.selected_room.as_ref() != Some(&room_id) {
            self.select_room(room_id.clone(), window, cx);
            self.in_call_view = true;
        }
        spawn_op(window, cx, async move { call.join(service, room_id, prefs).await }, |_, _, _, cx| cx.notify());
        cx.notify();
    }

    fn leave_call(&mut self, cx: &mut Context<Self>) {
        let call = super::state(cx).call.clone();
        runtime::spawn(async move { call.leave().await });
        self.in_call_view = false;
        cx.notify();
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.new(|cx| SettingsView::new(window, cx));
        let sub = cx.subscribe_in(&view, window, |this, view, ev: &SettingsEvent, window, cx| match ev {
            SettingsEvent::Close => {
                this.overlay = None;
                cx.notify();
            }
            SettingsEvent::Logout => {
                this.overlay = None;
                if let Some(app) = this.app.upgrade() {
                    app.update(cx, |app, cx| app.logout(window, cx));
                }
            }
            SettingsEvent::AppearanceChanged => {
                super::app::apply_theme(window, cx);
                if let Some(rv) = &this.room_view {
                    rv.update(cx, |v, cx| v.relayout(cx));
                }
            }
            SettingsEvent::HotkeysChanged => {
                let problems = this
                    .app
                    .upgrade()
                    .map(|app| app.update(cx, |app, cx| app.reapply_hotkeys(cx)))
                    .unwrap_or_default();
                view.update(cx, |v, cx| v.set_hotkey_problems(problems, cx));
            }
            SettingsEvent::StartVerification => {
                let Some(service) = super::service(cx) else { return };
                spawn_op(window, cx, async move { service.request_self_verification().await }, |_, _, _, _| {});
            }
        });
        self.overlay = Some(Overlay::Settings(view, sub));
        cx.notify();
    }

    fn submit_create(&mut self, kind: CreateKind, window: &mut Window, cx: &mut Context<Self>) {
        let Some(service) = super::service(cx) else { return };
        let target = self.target_input.read(cx).value().trim().to_owned();
        match kind {
            CreateKind::Room => {
                let name = self.create_name.read(cx).value().trim().to_owned();
                if name.is_empty() {
                    return;
                }
                let topic = Some(self.create_topic.read(cx).value().to_string());
                let encrypted = self.create_encrypted;
                spawn_op(
                    window,
                    cx,
                    async move { service.create_room(name, topic, encrypted, false, vec![]).await },
                    |this, room_id, window, cx| {
                        this.overlay = None;
                        this.select_room(room_id, window, cx);
                    },
                );
            }
            CreateKind::Dm => {
                let Ok(user) = UserId::parse(&target) else {
                    window.push_notification(
                        Notification::error(t("ユーザーIDの形式が正しくありません (@user:server)", "Invalid user id (@user:server)")),
                        cx,
                    );
                    return;
                };
                spawn_op(window, cx, async move { service.open_dm(user).await }, |this, room_id, window, cx| {
                    this.overlay = None;
                    this.select_room(room_id, window, cx);
                });
            }
            CreateKind::Join => {
                spawn_op(window, cx, async move { service.join(target).await }, |this, room_id, window, cx| {
                    this.overlay = None;
                    this.select_room(room_id, window, cx);
                });
            }
        }
    }

    fn open_create(&mut self, kind: CreateKind, window: &mut Window, cx: &mut Context<Self>) {
        self.plus_menu_open = false;
        let placeholder = match kind {
            CreateKind::Dm => "@user:example.org",
            CreateKind::Join => "#room:example.org",
            CreateKind::Room => "",
        };
        self.target_input.update(cx, |i, cx| {
            i.set_value("", window, cx);
            i.set_placeholder(placeholder, window, cx);
        });
        self.create_name.update(cx, |i, cx| i.set_value("", window, cx));
        self.create_topic.update(cx, |i, cx| i.set_value("", window, cx));
        self.create_encrypted = true;
        self.overlay = Some(Overlay::Create(kind));
        cx.notify();
    }

    // --- room list -----------------------------------------------------------

    fn visible_rooms(&self, cx: &App) -> Vec<RoomSummary> {
        let query = self.search.read(cx).value().to_lowercase();
        let settings = super::settings(cx);
        let mut rooms: Vec<RoomSummary> = self
            .rooms
            .iter()
            .filter(|r| !r.is_space)
            .filter(|r| match &self.selected_space {
                None => true,
                Some(space) => {
                    r.parents.contains(space)
                        || self.space_children.get(space).map(|c| c.contains(&r.room_id)).unwrap_or(false)
                }
            })
            .filter(|r| query.is_empty() || r.name.to_lowercase().contains(&query) || r.room_id.as_str().contains(&query))
            .filter(|r| match self.filter {
                None => true,
                Some(RoomFilter::Unread) => r.unread_messages > 0 || r.unread_notifications > 0 || r.marked_unread,
                Some(RoomFilter::People) => r.is_direct,
                Some(RoomFilter::Rooms) => !r.is_direct,
                Some(RoomFilter::Mentions) => r.unread_mentions > 0,
            })
            .cloned()
            .collect();
        match settings.room_sort {
            RoomSort::Recent => rooms.sort_by(|a, b| b.last_ts.cmp(&a.last_ts)),
            RoomSort::Name => rooms.sort_by_key(|r| r.name.to_lowercase()),
        }
        rooms
    }

    fn render_rail(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let spaces: Vec<RoomSummary> =
            self.rooms.iter().filter(|r| r.is_space && r.membership == Membership::Joined).cloned().collect();
        let mut col = div()
            .id("space-rail")
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .py_3()
            .w(px(64.))
            .h_full()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.sidebar_border);

        let home_selected = self.selected_space.is_none();
        col = col.child(
            div()
                .id("space-home")
                .size(px(40.))
                .rounded_lg()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .when(home_selected, |d| d.bg(theme.sidebar_accent))
                .hover(|d| d.bg(theme.sidebar_accent))
                .child(icon("house").size_5())
                .tooltip(|window, cx| gpui_component::tooltip::Tooltip::new(t("ホーム", "Home")).build(window, cx))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.selected_space = None;
                    cx.notify();
                })),
        );
        let mut list = div().id("space-list").flex().flex_col().items_center().gap_2().flex_1().overflow_y_scroll();
        for space in spaces {
            let selected = self.selected_space.as_ref() == Some(&space.room_id);
            let image = super::avatar_image(space.avatar.as_ref(), cx);
            let id = space.room_id.clone();
            let name = space.name.clone();
            list = list.child(
                div()
                    .id(SharedString::from(format!("space-{}", space.room_id)))
                    .p_0p5()
                    .rounded_lg()
                    .border_2()
                    .border_color(if selected { theme.primary } else { gpui::transparent_black() })
                    .cursor_pointer()
                    .child(avatar(&space.name, space.room_id.as_str(), image, px(36.)))
                    .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(name.clone()).build(window, cx))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.selected_space = Some(id.clone());
                        cx.notify();
                    })),
            );
        }
        col.child(list).child(
            icon_button("open-settings", "settings", t("設定", "Settings"))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_settings(window, cx))),
        )
    }

    fn render_room_row(&mut self, room: &RoomSummary, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let settings = super::settings(cx).clone();
        let selected = self.selected_room.as_ref() == Some(&room.room_id);
        let image = super::avatar_image(room.avatar.as_ref(), cx);
        let unread = room.unread_notifications.max(room.unread_messages);
        let bold = unread > 0 || room.marked_unread;
        let id = room.room_id.clone();
        let typing = self.typing.get(&room.room_id).map(|u| !u.is_empty()).unwrap_or(false);
        let preview = if typing {
            Some(t("入力中…", "typing…").to_owned())
        } else if settings.room_previews {
            room.last_message.clone()
        } else {
            None
        };
        div()
            .id(SharedString::from(format!("room-{}", room.room_id)))
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1p5()
            .mx_1()
            .rounded_md()
            .cursor_pointer()
            .when(selected, |d| d.bg(theme.list_active))
            .hover(|d| d.bg(theme.list_hover))
            .child(avatar(&room.name, room.room_id.as_str(), image, px(32.)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .truncate()
                                    .when(bold, |d| d.font_weight(gpui::FontWeight::SEMIBOLD))
                                    .child(room.name.clone()),
                            )
                            .when(room.has_active_call, |d| {
                                d.child(icon("phone").size_3().text_color(theme.success))
                            }),
                    )
                    .when_some(preview, |d, p| {
                        d.child(div().text_xs().truncate().text_color(theme.muted_foreground).child(p))
                    }),
            )
            .when(settings.unread_badges && (unread > 0 || room.marked_unread), |d| {
                let mention = room.unread_mentions > 0;
                d.child(
                    div()
                        .px_1p5()
                        .min_w(px(18.))
                        .h(px(18.))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .bg(if mention { theme.danger } else { theme.primary })
                        .text_color(if mention { theme.danger_foreground } else { theme.primary_foreground })
                        .child(if unread > 0 { unread.min(999).to_string() } else { "•".into() }),
                )
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.select_room(id.clone(), window, cx)))
    }

    fn render_invite_row(&mut self, room: &RoomSummary, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let image = super::avatar_image(room.avatar.as_ref(), cx);
        let (a, r) = (room.room_id.clone(), room.room_id.clone());
        div()
            .flex()
            .flex_col()
            .gap_1()
            .mx_1()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(avatar(&room.name, room.room_id.as_str(), image, px(28.)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(div().truncate().font_weight(gpui::FontWeight::SEMIBOLD).child(room.name.clone()))
                            .when_some(room.inviter.clone(), |d, inviter| {
                                d.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(format!("{} {}", inviter, t("さんからの招待", "invited you"))),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(
                        Button::new(SharedString::from(format!("accept-{}", room.room_id)))
                            .label(t("参加", "Accept"))
                            .primary()
                            .xsmall()
                            .on_click(cx.listener(move |_, _: &ClickEvent, window, cx| {
                                let Some(service) = super::service(cx) else { return };
                                let id = a.clone();
                                spawn_op(window, cx, async move { service.accept_invite(id).await }, |_, _, _, _| {});
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("reject-{}", room.room_id)))
                            .label(t("拒否", "Decline"))
                            .outline()
                            .xsmall()
                            .on_click(cx.listener(move |_, _: &ClickEvent, window, cx| {
                                let Some(service) = super::service(cx) else { return };
                                let id = r.clone();
                                spawn_op(window, cx, async move { service.reject_invite(id).await }, |_, _, _, _| {});
                            })),
                    ),
            )
    }

    fn render_filter_chip(&self, filter: RoomFilter, label: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.filter == Some(filter);
        let id = match filter {
            RoomFilter::Unread => "f-unread",
            RoomFilter::People => "f-people",
            RoomFilter::Rooms => "f-rooms",
            RoomFilter::Mentions => "f-mentions",
        };
        let b = Button::new(id).label(label).xsmall().rounded(px(999.));
        let b = if active { b.primary() } else { b.outline() };
        b.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.filter = if this.filter == Some(filter) { None } else { Some(filter) };
            cx.notify();
        }))
    }

    fn render_room_list(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let rooms = self.visible_rooms(cx);
        let invites: Vec<RoomSummary> = rooms.iter().filter(|r| r.membership == Membership::Invited).cloned().collect();
        let joined: Vec<RoomSummary> = rooms.into_iter().filter(|r| r.membership == Membership::Joined).collect();
        let people: Vec<RoomSummary> = joined.iter().filter(|r| r.is_direct).cloned().collect();
        let others: Vec<RoomSummary> = joined.iter().filter(|r| !r.is_direct).cloned().collect();

        let title = match &self.selected_space {
            None => t("ホーム", "Home").to_owned(),
            Some(id) => self.rooms.iter().find(|r| &r.room_id == id).map(|r| r.name.clone()).unwrap_or_default(),
        };

        let mut scroll = div().id("room-list").flex().flex_col().gap_0p5().flex_1().overflow_y_scroll().pb_2();

        // Encryption setup banner.
        if let Some(enc) = &self.encryption {
            if !enc.device_verified {
                scroll = scroll.child(
                    div()
                        .m_2()
                        .p_2()
                        .rounded_md()
                        .bg(theme.warning.opacity(0.15))
                        .border_1()
                        .border_color(theme.warning)
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(icon("shield").size_4())
                                .child(div().text_sm().child(t("このデバイスは未検証です", "This device is not verified"))),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(t(
                                    "過去の暗号化メッセージを読むには検証してください",
                                    "Verify to read encrypted history",
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_1()
                                .child(
                                    Button::new("verify-other")
                                        .label(t("別のデバイスで検証", "Verify with another device"))
                                        .xsmall()
                                        .on_click(cx.listener(|_, _: &ClickEvent, window, cx| {
                                            let Some(service) = super::service(cx) else { return };
                                            spawn_op(
                                                window,
                                                cx,
                                                async move { service.request_self_verification().await },
                                                |_, _, _, _| {},
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("use-recovery")
                                        .label(t("リカバリーキー", "Recovery key"))
                                        .xsmall()
                                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                            this.recovery_input.update(cx, |i, cx| i.set_value("", window, cx));
                                            this.overlay = Some(Overlay::Recovery);
                                            cx.notify();
                                        })),
                                ),
                        ),
                );
            }
        }
        if let SyncStatus::Offline(reason) = &self.sync_status {
            scroll = scroll.child(
                div()
                    .mx_2()
                    .my_1()
                    .text_xs()
                    .text_color(theme.danger)
                    .child(format!("{}: {}", t("オフライン", "Offline"), reason)),
            );
        }

        if !invites.is_empty() {
            scroll = scroll.child(super::widgets::section_title(t("招待", "Invites"), cx).into_any_element());
            for r in &invites {
                scroll = scroll.child(self.render_invite_row(r, cx).into_any_element());
            }
        }
        if !people.is_empty() && self.filter != Some(RoomFilter::Rooms) {
            scroll = scroll.child(div().px_3().child(super::widgets::section_title(t("連絡先", "People"), cx)));
            for r in &people {
                scroll = scroll.child(self.render_room_row(r, cx).into_any_element());
            }
        }
        if !others.is_empty() && self.filter != Some(RoomFilter::People) {
            scroll = scroll.child(div().px_3().child(super::widgets::section_title(t("ルーム", "Rooms"), cx)));
            for r in &others {
                scroll = scroll.child(self.render_room_row(r, cx).into_any_element());
            }
        }
        if invites.is_empty() && joined.is_empty() {
            scroll = scroll.child(
                div()
                    .p_4()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(if matches!(self.sync_status, SyncStatus::Starting) {
                        t("同期中…", "Syncing…")
                    } else {
                        t("ルームがありません", "No rooms")
                    }),
            );
        }

        div()
            .relative()
            .flex()
            .flex_col()
            .w(px(288.))
            .h_full()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.sidebar_border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .h(px(52.))
                    .child(div().text_lg().font_weight(gpui::FontWeight::SEMIBOLD).truncate().child(title))
                    .child(
                        icon_button("plus-menu", "plus", t("追加", "Add")).on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.plus_menu_open = !this.plus_menu_open;
                                cx.notify();
                            },
                        )),
                    ),
            )
            .child(div().px_3().pb_2().child(Input::new(&self.search).prefix(icon("search").size_4()).small()))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .px_3()
                    .pb_2()
                    .child(self.render_filter_chip(RoomFilter::Unread, t("未読", "Unread"), cx))
                    .child(self.render_filter_chip(RoomFilter::People, t("連絡先", "People"), cx))
                    .child(self.render_filter_chip(RoomFilter::Rooms, t("ルーム", "Rooms"), cx))
                    .child(self.render_filter_chip(RoomFilter::Mentions, t("メンション", "Mentions"), cx)),
            )
            .child(scroll)
            .when(self.plus_menu_open, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(46.))
                        .right(px(8.))
                        .w(px(220.))
                        .p_1()
                        .rounded_md()
                        .bg(theme.popover)
                        .border_1()
                        .border_color(theme.border)
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .child(menu_item("new-room", "hash", t("ルームを作成", "New room"), cx.listener(|this, _: &ClickEvent, window, cx| this.open_create(CreateKind::Room, window, cx)), cx))
                        .child(menu_item("new-dm", "user-plus", t("ダイレクトメッセージ", "Start chat"), cx.listener(|this, _: &ClickEvent, window, cx| this.open_create(CreateKind::Dm, window, cx)), cx))
                        .child(menu_item("join-room", "door-open", t("ルームに参加", "Join room"), cx.listener(|this, _: &ClickEvent, window, cx| this.open_create(CreateKind::Join, window, cx)), cx)),
                )
            })
    }

    // --- center ----------------------------------------------------------------

    fn render_header(&mut self, room: &RoomSummary, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let image = super::avatar_image(room.avatar.as_ref(), cx);
        let call = super::state(cx).call.snapshot();
        let in_this_call = call.room_id.as_ref() == Some(&room.room_id) && (call.connected || call.connecting);
        let room_id = room.room_id.clone();
        div()
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .h(px(52.))
            .flex_none()
            .border_b_1()
            .border_color(theme.border)
            .child(avatar(&room.name, room.room_id.as_str(), image, px(32.)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(div().font_weight(gpui::FontWeight::SEMIBOLD).truncate().child(room.name.clone()))
                            .when(room.is_encrypted, |d| d.child(icon("lock").size_3().text_color(theme.muted_foreground))),
                    )
                    .when_some(room.topic.clone(), |d, topic| {
                        d.child(div().text_xs().truncate().text_color(theme.muted_foreground).child(topic))
                    }),
            )
            .child(
                icon_button("call-btn", if in_this_call { "phone-off" } else { "phone" }, if in_this_call { t("通話を表示", "Show call") } else { t("通話を開始", "Start call") })
                    .when(room.has_active_call && !in_this_call, |b| b.primary())
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        let call = super::state(cx).call.snapshot();
                        if call.room_id.as_ref() == Some(&room_id) && (call.connected || call.connecting) {
                            this.in_call_view = true;
                            cx.notify();
                        } else {
                            this.join_call(room_id.clone(), window, cx);
                        }
                    })),
            )
            .child(
                icon_button("info-btn", "info", t("ルーム情報", "Room info"))
                    .when(self.show_info, |b| b.selected(true))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_info(window, cx))),
            )
    }

    fn render_center(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let Some(room_id) = self.selected_room.clone() else {
            return div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(theme.muted_foreground)
                .child(icon("message-square").size(px(48.)))
                .child(t("ルームを選択してください", "Select a room"))
                .into_any_element();
        };
        let summary = self.rooms.iter().find(|r| r.room_id == room_id).cloned();
        let call = super::state(cx).call.snapshot();
        let showing_call = self.in_call_view && call.room_id.as_ref() == Some(&room_id);
        let _ = window;

        if showing_call {
            return div()
                .flex_1()
                .flex()
                .h_full()
                .min_w_0()
                .child(div().flex_1().h_full().min_w_0().child(self.call_view.clone()))
                .when(self.call_show_chat, |d| {
                    d.when_some(self.room_view.clone(), |d, v| {
                        d.child(div().w(px(380.)).h_full().border_l_1().border_color(theme.border).child(v))
                    })
                })
                .into_any_element();
        }

        let mut col = div().flex_1().flex().flex_col().h_full().min_w_0();
        if let Some(summary) = &summary {
            col = col.child(self.render_header(summary, cx));
        }
        // Ongoing call in another room: small banner to get back to it.
        if let Some(call_room) = &call.room_id {
            if call.connected && !showing_call {
                let name = self.rooms.iter().find(|r| &r.room_id == call_room).map(|r| r.name.clone()).unwrap_or_default();
                let target = call_room.clone();
                col = col.child(
                    div()
                        .id("call-banner")
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_4()
                        .py_1()
                        .bg(theme.success.opacity(0.15))
                        .cursor_pointer()
                        .child(icon("phone").size_4().text_color(theme.success))
                        .child(div().text_sm().child(format!("{} {}", t("通話中:", "In call:"), name)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.select_room(target.clone(), window, cx);
                            this.in_call_view = true;
                            cx.notify();
                        })),
                );
            }
        }
        if let Some(view) = &self.room_view {
            col = col.child(div().flex_1().min_h_0().child(view.clone()));
        }
        col.into_any_element()
    }

    // --- room info ---------------------------------------------------------------

    fn render_info(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let panel = div()
            .id("room-info")
            .w(px(320.))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(theme.border)
            .bg(theme.background)
            .overflow_y_scroll();
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .h(px(52.))
            .border_b_1()
            .border_color(theme.border)
            .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(t("ルーム情報", "Room info")))
            .child(icon_button("close-info", "close", t("閉じる", "Close")).on_click(cx.listener(
                |this, _: &ClickEvent, _, cx| {
                    this.show_info = false;
                    cx.notify();
                },
            )));
        let Some(details) = self.details.clone() else {
            return panel
                .child(header)
                .child(div().p_4().text_color(theme.muted_foreground).child(t("読み込み中…", "Loading…")));
        };
        let image = super::avatar_image(details.avatar.as_ref(), cx);
        let own = super::service(cx).and_then(|s| s.user_id());
        let can_invite = details.own_power_level >= details.invite_level;
        let room_id = details.room_id.clone();

        let mut members = div().flex().flex_col().gap_0p5();
        let mut sorted = details.members.clone();
        sorted.sort_by(|a, b| b.power_level.cmp(&a.power_level).then(a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase())));
        for m in sorted.iter().filter(|m| matches!(m.membership, Membership::Joined | Membership::Invited)) {
            let img = super::avatar_image(m.avatar.as_ref(), cx);
            let is_self = own.as_ref() == Some(&m.user_id);
            let can_kick = !is_self && details.own_power_level >= details.kick_level && details.own_power_level > m.power_level;
            let can_ban = !is_self && details.own_power_level >= details.ban_level && details.own_power_level > m.power_level;
            let role = if m.power_level >= 100 {
                Some(t("管理者", "Admin"))
            } else if m.power_level >= 50 {
                Some(t("モデレーター", "Moderator"))
            } else {
                None
            };
            let (kr, ku, br, bu) = (room_id.clone(), m.user_id.clone(), room_id.clone(), m.user_id.clone());
            let dm_user = m.user_id.clone();
            members = members.child(
                div()
                    .id(SharedString::from(format!("member-{}", m.user_id)))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .hover(|d| d.bg(theme.list_hover))
                    .child(avatar(&m.display_name, m.user_id.as_str(), img, px(28.)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().truncate().child(m.display_name.clone()))
                            .child(div().text_xs().truncate().text_color(theme.muted_foreground).child(m.user_id.to_string())),
                    )
                    .when_some(role, |d, role| {
                        d.child(div().text_xs().px_1().rounded_sm().bg(theme.accent).text_color(theme.accent_foreground).child(role))
                    })
                    .when(m.membership == Membership::Invited, |d| {
                        d.child(div().text_xs().text_color(theme.muted_foreground).child(t("招待中", "Invited")))
                    })
                    .when(!is_self, |d| {
                        d.child(
                            icon_button(SharedString::from(format!("dm-{}", m.user_id)), "message-circle", t("メッセージ", "Message"))
                                .xsmall()
                                .on_click(cx.listener(move |_, _: &ClickEvent, window, cx| {
                                    let Some(service) = super::service(cx) else { return };
                                    let user = dm_user.clone();
                                    spawn_op(window, cx, async move { service.open_dm(user).await }, |this: &mut MainView, room, window, cx| {
                                        this.select_room(room, window, cx)
                                    });
                                })),
                        )
                    })
                    .when(can_kick, |d| {
                        d.child(
                            icon_button(SharedString::from(format!("kick-{}", m.user_id)), "user-x", t("キック", "Kick"))
                                .xsmall()
                                .on_click(cx.listener(move |_, _: &ClickEvent, window, cx| {
                                    let Some(service) = super::service(cx) else { return };
                                    let (r, u) = (kr.clone(), ku.clone());
                                    spawn_op(window, cx, async move { service.kick(r, u, None).await }, |this: &mut MainView, _, window, cx| {
                                        this.load_details(window, cx)
                                    });
                                })),
                        )
                    })
                    .when(can_ban, |d| {
                        d.child(
                            icon_button(SharedString::from(format!("ban-{}", m.user_id)), "ban", t("BAN", "Ban"))
                                .xsmall()
                                .on_click(cx.listener(move |_, _: &ClickEvent, window, cx| {
                                    let Some(service) = super::service(cx) else { return };
                                    let (r, u) = (br.clone(), bu.clone());
                                    spawn_op(window, cx, async move { service.ban(r, u, None).await }, |this: &mut MainView, _, window, cx| {
                                        this.load_details(window, cx)
                                    });
                                })),
                        )
                    }),
            );
        }

        let mode = details.notification_mode;
        let mode_room = room_id.clone();
        let leave_room = room_id.clone();
        let invite_room = room_id.clone();
        panel
            .child(header)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .p_4()
                    .child(avatar(&details.name, details.room_id.as_str(), image, px(88.)))
                    .child(div().text_lg().font_weight(gpui::FontWeight::SEMIBOLD).child(details.name.clone()))
                    .when_some(details.alias.clone(), |d, a| d.child(div().text_sm().text_color(theme.muted_foreground).child(a)))
                    .when_some(details.topic.clone(), |d, topic| {
                        d.child(div().text_sm().text_center().pt_1().child(topic))
                    })
                    .child(
                        div()
                            .mt_2()
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .py_0p5()
                            .rounded_full()
                            .text_xs()
                            .bg(if details.encrypted { theme.success.opacity(0.15) } else { theme.muted })
                            .child(icon(if details.encrypted { "shield-check" } else { "lock-open" }).size_3())
                            .child(if details.encrypted { t("エンドツーエンド暗号化", "End-to-end encrypted") } else { t("暗号化されていません", "Not encrypted") }),
                    ),
            )
            .child(
                div()
                    .px_3()
                    .child(super::widgets::section_title(t("通知", "Notifications"), cx))
                    .child(super::widgets::segmented(
                        "room-notif",
                        &[
                            (RoomNotificationModeChoice::Default, t("既定", "Default")),
                            (RoomNotificationModeChoice::AllMessages, t("すべて", "All")),
                            (RoomNotificationModeChoice::MentionsAndKeywords, t("メンション", "Mentions")),
                            (RoomNotificationModeChoice::Mute, t("ミュート", "Mute")),
                        ],
                        mode,
                        {
                            let view = cx.entity().downgrade();
                            move |choice, window, cx| {
                                let Some(service) = super::service(cx) else { return };
                                let room = mode_room.clone();
                                if let Some(view) = view.upgrade() {
                                    view.update(cx, |this, cx| {
                                        if let Some(d) = &mut this.details {
                                            d.notification_mode = choice;
                                        }
                                        spawn_op(window, cx, async move { service.set_room_notification_mode(room, choice).await }, |_, _, _, cx| cx.notify());
                                    });
                                }
                            }
                        },
                    )),
            )
            .when(!details.pinned.is_empty(), |d| {
                d.child(
                    div()
                        .px_3()
                        .flex()
                        .items_center()
                        .gap_1()
                        .pt_3()
                        .text_sm()
                        .child(icon("pin").size_4())
                        .child(format!("{} {}", details.pinned.len(), t("件のピン留め", "pinned"))),
                )
            })
            .when(can_invite, |d| {
                d.child(
                    div()
                        .px_3()
                        .child(super::widgets::section_title(t("招待", "Invite"), cx))
                        .child(
                            div()
                                .flex()
                                .gap_1()
                                .child(div().flex_1().child(Input::new(&self.invite_input).small()))
                                .child(Button::new("invite-btn").icon(icon("user-plus")).small().on_click(cx.listener(
                                    move |this, _: &ClickEvent, window, cx| {
                                        let Some(service) = super::service(cx) else { return };
                                        let user = this.invite_input.read(cx).value().trim().to_owned();
                                        if user.is_empty() {
                                            return;
                                        }
                                        this.invite_input.update(cx, |i, cx| i.set_value("", window, cx));
                                        let room = invite_room.clone();
                                        spawn_op(window, cx, async move { service.invite(room, user).await }, |this, _, window, cx| {
                                            this.load_details(window, cx)
                                        });
                                    },
                                ))),
                        ),
                )
            })
            .child(
                div()
                    .px_3()
                    .child(super::widgets::section_title(
                        format!("{} ({})", t("メンバー", "Members"), details.members.iter().filter(|m| m.membership == Membership::Joined).count()),
                        cx,
                    ))
                    .child(members),
            )
            .child(
                div().p_3().child(
                    Button::new("leave-room")
                        .icon(icon("log-out"))
                        .label(t("ルームを退出", "Leave room"))
                        .danger()
                        .w_full()
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            let Some(service) = super::service(cx) else { return };
                            let room = leave_room.clone();
                            spawn_op(window, cx, async move { service.leave(room).await }, |this, _, _, cx| {
                                this.selected_room = None;
                                this.room_view = None;
                                this.show_info = false;
                                cx.notify();
                            });
                            let _ = this;
                        })),
                ),
            )
    }

    // --- overlays ---------------------------------------------------------------

    fn render_overlay(&mut self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let overlay = self.overlay.as_ref()?;
        let close = cx.listener(|this, _: &ClickEvent, _, cx| {
            this.overlay = None;
            cx.notify();
        });
        Some(match overlay {
            Overlay::Settings(view, _) => modal("settings-modal", px(860.), view.clone(), close, cx).into_any_element(),
            Overlay::Create(kind) => {
                let kind = *kind;
                let title = match kind {
                    CreateKind::Room => t("ルームを作成", "Create room"),
                    CreateKind::Dm => t("ダイレクトメッセージを開始", "Start a direct message"),
                    CreateKind::Join => t("ルームに参加", "Join a room"),
                };
                let mut body = div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(div().text_lg().font_weight(gpui::FontWeight::SEMIBOLD).child(title));
                match kind {
                    CreateKind::Room => {
                        let enc = self.create_encrypted;
                        body = body
                            .child(Input::new(&self.create_name))
                            .child(Input::new(&self.create_topic))
                            .child(super::widgets::setting_row(
                                t("エンドツーエンド暗号化", "End-to-end encryption"),
                                t("後から無効にはできません", "Cannot be disabled later"),
                                toggle("create-enc", enc, {
                                    let view = cx.entity().downgrade();
                                    move |v, _, cx| {
                                        let v = *v;
                                        if let Some(view) = view.upgrade() {
                                            view.update(cx, |this, cx| {
                                                this.create_encrypted = v;
                                                cx.notify();
                                            });
                                        }
                                    }
                                }),
                                cx,
                            ));
                    }
                    CreateKind::Dm | CreateKind::Join => body = body.child(Input::new(&self.target_input)),
                }
                body = body.child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(Button::new("create-cancel").label(t("キャンセル", "Cancel")).outline().on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.overlay = None;
                                cx.notify();
                            },
                        )))
                        .child(
                            Button::new("create-ok")
                                .label(match kind {
                                    CreateKind::Room => t("作成", "Create"),
                                    CreateKind::Dm => t("開始", "Start"),
                                    CreateKind::Join => t("参加", "Join"),
                                })
                                .primary()
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.submit_create(kind, window, cx))),
                        ),
                );
                modal("create-modal", px(440.), body, close, cx).into_any_element()
            }
            Overlay::Recovery => {
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(div().text_lg().font_weight(gpui::FontWeight::SEMIBOLD).child(t("リカバリーキーで復元", "Restore with recovery key")))
                    .child(div().text_sm().text_color(cx.theme().muted_foreground).child(t(
                        "キーはこの操作にのみ使用され、保存されません。",
                        "The key is only used for this operation and is never stored.",
                    )))
                    .child(Input::new(&self.recovery_input))
                    .child(
                        div().flex().justify_end().gap_2().child(
                            Button::new("recover-ok").label(t("復元", "Restore")).primary().on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| {
                                    let Some(service) = super::service(cx) else { return };
                                    let key = zeroize::Zeroizing::new(this.recovery_input.read(cx).value().to_string());
                                    this.recovery_input.update(cx, |i, cx| i.set_value("", window, cx));
                                    spawn_op(window, cx, async move { service.recover(key).await }, |this, _, window, cx| {
                                        this.overlay = None;
                                        window.push_notification(Notification::success(t("復元しました", "Restored")), cx);
                                        this.refresh_encryption(window, cx);
                                    });
                                },
                            )),
                        ),
                    );
                modal("recovery-modal", px(440.), body, close, cx).into_any_element()
            }
            Overlay::Verification(update) => {
                let update = update.clone();
                let body = self.render_verification(&update, cx).into_any_element();
                modal("verify-modal", px(480.), body, close, cx).into_any_element()
            }
        })
    }

    fn render_verification(&mut self, update: &VerificationUpdate, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let flow = update.flow_id.clone();
        let title = div().text_lg().font_weight(gpui::FontWeight::SEMIBOLD).child(t("デバイスの検証", "Device verification"));
        let mut body = div().flex().flex_col().gap_3().child(title);
        let close_btn = |id: &'static str, label: &'static str, cx: &mut Context<Self>| {
            Button::new(id).label(label).outline().on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.overlay = None;
                cx.notify();
            }))
        };
        match &update.phase {
            VerificationPhase::Requested { from, own_user } => {
                let (a, c) = (flow.clone(), flow.clone());
                body = body
                    .child(div().child(if *own_user {
                        format!("{} {}", t("別のセッションから検証の要求が届きました:", "Verification requested from your other session:"), from)
                    } else {
                        format!("{} {}", from, t("さんが検証を要求しています", "wants to verify"))
                    }))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(Button::new("verify-decline").label(t("拒否", "Decline")).outline().on_click(cx.listener(
                                move |this, _: &ClickEvent, window, cx| {
                                    let Some(service) = super::service(cx) else { return };
                                    let f = c.clone();
                                    this.overlay = None;
                                    spawn_op(window, cx, async move { service.cancel_verification(f).await }, |_, _, _, _| {});
                                },
                            )))
                            .child(Button::new("verify-accept").label(t("承認", "Accept")).primary().on_click(cx.listener(
                                move |_, _: &ClickEvent, window, cx| {
                                    let Some(service) = super::service(cx) else { return };
                                    let f = a.clone();
                                    spawn_op(window, cx, async move { service.accept_verification(f).await }, |_, _, _, _| {});
                                },
                            ))),
                    );
            }
            VerificationPhase::Waiting => {
                let c = flow.clone();
                body = body
                    .child(div().text_color(theme.muted_foreground).child(t(
                        "もう一方のデバイスで承認してください…",
                        "Accept the request on your other device…",
                    )))
                    .child(div().flex().justify_end().child(Button::new("verify-cancel").label(t("キャンセル", "Cancel")).outline().on_click(
                        cx.listener(move |this, _: &ClickEvent, window, cx| {
                            let Some(service) = super::service(cx) else { return };
                            let f = c.clone();
                            this.overlay = None;
                            spawn_op(window, cx, async move { service.cancel_verification(f).await }, |_, _, _, _| {});
                        }),
                    )));
            }
            VerificationPhase::Emojis(emojis) => {
                let mut grid = div().flex().flex_wrap().justify_center().gap_3();
                for e in emojis {
                    grid = grid.child(
                        div()
                            .w(px(72.))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_1()
                            .child(div().text_3xl().child(e.symbol.clone()))
                            .child(div().text_xs().text_center().text_color(theme.muted_foreground).child(e.description.clone())),
                    );
                }
                let (ok, ng) = (flow.clone(), flow.clone());
                body = body
                    .child(div().text_sm().child(t(
                        "両方のデバイスに同じ絵文字が同じ順番で表示されていることを確認してください。",
                        "Confirm the same emoji appear in the same order on both devices.",
                    )))
                    .child(grid)
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(Button::new("sas-mismatch").label(t("一致しない", "They don't match")).danger().on_click(cx.listener(
                                move |_, _: &ClickEvent, window, cx| {
                                    let Some(service) = super::service(cx) else { return };
                                    let f = ng.clone();
                                    spawn_op(window, cx, async move { service.confirm_sas(f, false).await }, |_, _, _, _| {});
                                },
                            )))
                            .child(Button::new("sas-match").label(t("一致する", "They match")).primary().on_click(cx.listener(
                                move |_, _: &ClickEvent, window, cx| {
                                    let Some(service) = super::service(cx) else { return };
                                    let f = ok.clone();
                                    spawn_op(window, cx, async move { service.confirm_sas(f, true).await }, |_, _, _, _| {});
                                },
                            ))),
                    );
            }
            VerificationPhase::Done => {
                body = body
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(icon("shield-check").size_6().text_color(theme.success))
                            .child(t("検証が完了しました", "Verification complete")),
                    )
                    .child(div().flex().justify_end().child(close_btn("verify-done", t("閉じる", "Close"), cx)));
            }
            VerificationPhase::Cancelled(reason) => {
                body = body
                    .child(div().text_color(theme.danger).child(format!("{}: {}", t("検証は中止されました", "Verification cancelled"), reason)))
                    .child(div().flex().justify_end().child(close_btn("verify-closed", t("閉じる", "Close"), cx)));
            }
        }
        body
    }
}

fn menu_item(
    id: &'static str,
    icon_name: &'static str,
    label: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .py_1p5()
        .rounded_sm()
        .cursor_pointer()
        .hover(|d| d.bg(cx.theme().list_hover))
        .child(icon(icon_name).size_4())
        .child(div().text_sm().child(label))
        .on_click(on_click)
}

impl Focusable for MainView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let rail = self.render_rail(cx).into_any_element();
        let list = self.render_room_list(cx).into_any_element();
        let center = self.render_center(window, cx).into_any_element();
        let info = if self.show_info && self.selected_room.is_some() { Some(self.render_info(cx).into_any_element()) } else { None };
        let overlay = self.render_overlay(cx);
        div()
            .key_context("MainView")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                this.search.update(cx, |s, cx| s.focus(window, cx));
            }))
            .on_action(cx.listener(|this, _: &CloseOverlay, _, cx| {
                this.overlay = None;
                this.plus_menu_open = false;
                cx.notify();
            }))
            .relative()
            .size_full()
            .flex()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(rail)
            .child(list)
            .child(center)
            .children(info)
            .children(overlay)
    }
}

#[allow(dead_code)]
fn _unused(_: OwnedUserId) {}

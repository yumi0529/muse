//! One room: timeline (virtualised list) and composer.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, ExternalPaths, FollowMode, FontStyle, FontWeight, HighlightStyle,
    InteractiveText, IntoElement, ListAlignment, ListState, ParentElement, PathPromptOptions, Render, SharedString,
    StrikethroughStyle, Styled, StyledText, Subscription, UnderlineStyle, Window, div, img, list, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    input::{InputEvent, Textarea, TextareaState},
    notification::Notification,
};
use matrix_sdk::ruma::OwnedRoomId;

use super::{
    i18n::t,
    spawn_op,
    widgets::{avatar, format_date, format_time, human_size, icon, icon_button},
};
use crate::matrix::{
    html::{self, Block, Span},
    timeline::TimelineHandle,
    types::*,
};
use crate::runtime;
use crate::settings::MessageLayout;

const QUICK_REACTIONS: [&str; 8] = ["👍", "❤️", "😂", "😮", "😢", "🎉", "👀", "🙏"];

const EMOJI_SHORTCODES: &[(&str, &str)] = &[
    ("smile", "😄"), ("grin", "😁"), ("joy", "😂"), ("rofl", "🤣"), ("wink", "😉"), ("blush", "😊"),
    ("heart_eyes", "😍"), ("thinking", "🤔"), ("neutral", "😐"), ("sweat", "😅"), ("cry", "😢"),
    ("sob", "😭"), ("angry", "😠"), ("scream", "😱"), ("sleeping", "😴"), ("sunglasses", "😎"),
    ("thumbsup", "👍"), ("+1", "👍"), ("thumbsdown", "👎"), ("-1", "👎"), ("clap", "👏"),
    ("pray", "🙏"), ("wave", "👋"), ("ok_hand", "👌"), ("muscle", "💪"), ("eyes", "👀"),
    ("heart", "❤️"), ("broken_heart", "💔"), ("fire", "🔥"), ("sparkles", "✨"), ("star", "⭐"),
    ("tada", "🎉"), ("rocket", "🚀"), ("100", "💯"), ("check", "✅"), ("x", "❌"), ("warning", "⚠️"),
    ("question", "❓"), ("bulb", "💡"), ("coffee", "☕"), ("beer", "🍺"), ("cake", "🍰"), ("sushi", "🍣"),
    ("cat", "🐱"), ("dog", "🐶"), ("sun", "☀️"), ("moon", "🌙"), ("rain", "🌧️"), ("snow", "❄️"),
];

pub struct RoomView {
    room_id: OwnedRoomId,
    handle: Option<Arc<TimelineHandle>>,
    raw: Vec<TimelineEntry>,
    entries: Vec<TimelineEntry>,
    list: ListState,
    composer: Entity<TextareaState>,
    reply_to: Option<MessageItem>,
    editing: Option<MessageItem>,
    hovered: Option<String>,
    typing: Vec<String>,
    paginating: bool,
    reached_start: bool,
    previews: HashMap<String, Option<LinkPreview>>,
    gifs_playing: HashSet<String>,
    reaction_picker: Option<String>,
    suggestions: Vec<(String, String)>,
    members: Vec<(String, String)>,
    last_typing: Option<Instant>,
    last_read: Option<String>,
    composer_subs: Vec<Subscription>,
    _subs: Vec<Subscription>,
}

impl RoomView {
    pub fn new(room_id: OwnedRoomId, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let list_state = ListState::new(0, ListAlignment::Bottom, px(1000.));
        list_state.set_follow_mode(FollowMode::Tail);
        let weak = cx.entity().downgrade();
        list_state.set_scroll_handler(move |event, _window, cx| {
            if event.visible_range.start < 3 {
                if let Some(view) = weak.upgrade() {
                    view.update(cx, |this, cx| this.paginate(cx));
                }
            }
        });

        let media = super::state(cx).media.clone();
        let subs = vec![cx.observe(&media, |_, _, cx| cx.notify())];
        let mut this = Self {
            room_id: room_id.clone(),
            handle: None,
            raw: Vec::new(),
            entries: Vec::new(),
            list: list_state,
            composer: cx.new(|cx| TextareaState::new(window, cx)),
            reply_to: None,
            editing: None,
            hovered: None,
            typing: Vec::new(),
            paginating: false,
            reached_start: false,
            previews: HashMap::new(),
            gifs_playing: HashSet::new(),
            reaction_picker: None,
            suggestions: Vec::new(),
            members: Vec::new(),
            last_typing: None,
            last_read: None,
            composer_subs: Vec::new(),
            _subs: subs,
        };
        this.build_composer(window, cx);

        // Timeline subscription.
        let Some(service) = super::service(cx) else { return this };
        let (tx, rx) = async_channel::unbounded::<Vec<TimelineEntry>>();
        let svc = service.clone();
        let rid = room_id.clone();
        spawn_op(window, cx, async move { svc.open_timeline(rid, tx).await }, |this, handle, _, cx| {
            this.handle = Some(handle);
            cx.notify();
        });
        cx.spawn(async move |this, cx| {
            while let Ok(snapshot) = rx.recv().await {
                if this.update(cx, |this, cx| this.apply(snapshot, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        // Members for @-mention suggestions.
        let svc = service.clone();
        let rid = room_id.clone();
        spawn_op(window, cx, async move { svc.room_details(rid).await }, |this, details, _, _| {
            this.members = details
                .members
                .into_iter()
                .filter(|m| m.membership == Membership::Joined)
                .map(|m| (m.display_name, m.user_id.to_string()))
                .collect();
        });
        this
    }

    fn build_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ctrl_enter = super::settings(cx).ctrl_enter_to_send;
        let previous = self.composer.read(cx).value().to_string();
        self.composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .submit_on_enter(!ctrl_enter)
                .placeholder(t("メッセージを送信…", "Send a message…"))
                .default_value(previous)
        });
        let sub = cx.subscribe_in(&self.composer, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { secondary, shift } => {
                let ctrl_enter = super::settings(cx).ctrl_enter_to_send;
                if (ctrl_enter && *secondary) || (!ctrl_enter && !*shift) {
                    this.send(window, cx);
                }
            }
            InputEvent::Change => this.on_composer_change(cx),
            _ => {}
        });
        self.composer_subs = vec![sub];
    }

    /// Called when appearance / preference settings change.
    pub fn relayout(&mut self, cx: &mut Context<Self>) {
        let raw = std::mem::take(&mut self.raw);
        self.entries.clear();
        self.list.reset(0);
        self.apply(raw, cx);
    }

    pub fn set_typing(&mut self, users: Vec<String>, cx: &mut Context<Self>) {
        self.typing = users;
        cx.notify();
    }

    fn apply(&mut self, snapshot: Vec<TimelineEntry>, cx: &mut Context<Self>) {
        let show_join_leave = super::settings(cx).show_join_leave;
        self.raw = snapshot;
        self.reached_start = self.raw.iter().any(|e| matches!(e, TimelineEntry::TimelineStart { .. }));
        let new: Vec<TimelineEntry> = self
            .raw
            .iter()
            .filter(|e| show_join_leave || !matches!(e, TimelineEntry::State { kind: StateChangeKind::Membership, .. }))
            .cloned()
            .collect();
        let old_ids: Vec<&str> = self.entries.iter().map(entry_id).collect();
        let new_ids: Vec<&str> = new.iter().map(entry_id).collect();
        let prefix = old_ids.iter().zip(&new_ids).take_while(|(a, b)| a == b).count();
        let max_suffix = old_ids.len().min(new_ids.len()) - prefix;
        let suffix = old_ids
            .iter()
            .rev()
            .zip(new_ids.iter().rev())
            .take(max_suffix)
            .take_while(|(a, b)| a == b)
            .count();
        let old_range: Range<usize> = prefix..old_ids.len() - suffix;
        let inserted = new_ids.len() - prefix - suffix;
        // Items whose id stayed the same may still have changed content
        // (reactions, edits, receipts): remeasure them too.
        self.list.splice(old_range, inserted);
        if !new.is_empty() {
            self.list.remeasure_items(0..new.len());
        }
        self.entries = new;
        self.mark_read(cx);
        // Load more history if the first screen is short.
        let messages = self.entries.iter().filter(|e| matches!(e, TimelineEntry::Message(_))).count();
        if messages < 20 && !self.reached_start {
            self.paginate(cx);
        }
        cx.notify();
    }

    fn mark_read(&mut self, cx: &mut Context<Self>) {
        let Some(handle) = self.handle.clone() else { return };
        let last = self.entries.iter().rev().find_map(|e| match e {
            TimelineEntry::Message(m) => Some(m.unique_id.clone()),
            _ => None,
        });
        if last.is_none() || last == self.last_read {
            return;
        }
        self.last_read = last;
        let public = super::settings(cx).send_read_receipts;
        runtime::spawn(async move {
            if let Err(err) = handle.mark_as_read(public).await {
                tracing::debug!("read receipt failed: {err}");
            }
        });
    }

    fn paginate(&mut self, cx: &mut Context<Self>) {
        if self.paginating || self.reached_start {
            return;
        }
        let Some(handle) = self.handle.clone() else { return };
        self.paginating = true;
        cx.spawn(async move |this, cx| {
            let result = runtime::run(async move { handle.paginate_back().await }).await;
            let _ = this.update(cx, |this, cx| {
                this.paginating = false;
                if let Ok(true) = result {
                    this.reached_start = true;
                }
                cx.notify();
            });
        })
        .detach();
    }

    // --- composer ----------------------------------------------------------

    fn on_composer_change(&mut self, cx: &mut Context<Self>) {
        let value = self.composer.read(cx).value().to_string();
        let settings = super::settings(cx).clone();
        // Typing notifications, at most every 4 seconds.
        if settings.send_typing && !value.is_empty() {
            let due = self.last_typing.map(|t| t.elapsed() > Duration::from_secs(4)).unwrap_or(true);
            if due {
                self.last_typing = Some(Instant::now());
                if let Some(service) = super::service(cx) {
                    let room = self.room_id.clone();
                    runtime::spawn(async move { service.set_typing(room, true).await });
                }
            }
        }
        // Suggestions for the token under the (end) cursor.
        let token = value.rsplit(char::is_whitespace).next().unwrap_or("").to_owned();
        self.suggestions.clear();
        if settings.emoji_suggestions && token.starts_with(':') && token.chars().count() >= 3 {
            let q = token[1..].to_lowercase();
            self.suggestions = EMOJI_SHORTCODES
                .iter()
                .filter(|(code, _)| code.starts_with(&q))
                .take(8)
                .map(|(code, emoji)| (format!("{emoji} :{code}:"), emoji.to_string()))
                .collect();
        } else if token.starts_with('@') && token.chars().count() >= 2 {
            let q = token[1..].to_lowercase();
            self.suggestions = self
                .members
                .iter()
                .filter(|(name, id)| name.to_lowercase().contains(&q) || id.to_lowercase().contains(&q))
                .take(8)
                .map(|(name, id)| (format!("{name} ({id})"), id.clone()))
                .collect();
        }
        cx.notify();
    }

    fn apply_suggestion(&mut self, insert: String, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.composer.read(cx).value().to_string();
        let token_len = value.rsplit(char::is_whitespace).next().map(|t| t.len()).unwrap_or(0);
        let new_value = format!("{}{} ", &value[..value.len() - token_len], insert);
        self.composer.update(cx, |c, cx| {
            c.set_value(new_value, window, cx);
            c.focus(window, cx);
        });
        self.suggestions.clear();
        cx.notify();
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = self.composer.read(cx).value().trim().to_owned();
        if body.is_empty() {
            return;
        }
        let Some(handle) = self.handle.clone() else { return };
        let markdown = super::settings(cx).markdown;
        self.composer.update(cx, |c, cx| c.set_value("", window, cx));
        self.suggestions.clear();
        let editing = self.editing.take();
        let reply = self.reply_to.take().and_then(|m| m.event_id);
        if let Some(service) = super::service(cx) {
            let room = self.room_id.clone();
            self.last_typing = None;
            runtime::spawn(async move { service.set_typing(room, false).await });
        }
        self.list.scroll_to_end();
        spawn_op(
            window,
            cx,
            async move {
                if let Some(edit) = editing {
                    handle.edit(edit.unique_id, body, markdown).await
                } else if let Some(rest) = body.strip_prefix("/me ") {
                    handle.send_emote(rest.to_owned(), markdown).await
                } else {
                    handle.send_text(body, markdown, reply).await
                }
            },
            |_, _, _, cx| cx.notify(),
        );
        cx.notify();
    }

    fn attach(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t("送信", "Send").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await {
                let _ = this.update_in(cx, |this, window, cx| this.send_files(paths, window, cx));
            }
        })
        .detach();
    }

    fn send_files(&mut self, paths: Vec<std::path::PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(handle) = self.handle.clone() else { return };
        for path in paths {
            let handle = handle.clone();
            spawn_op(window, cx, async move { handle.send_file(path).await }, |_, _, _, _| {});
        }
    }

    fn save_media(&mut self, source: MediaRef, filename: String, window: &mut Window, cx: &mut Context<Self>) {
        let dir = directories::UserDirs::new()
            .and_then(|d| d.download_dir().map(|p| p.to_path_buf()))
            .unwrap_or_else(std::env::temp_dir);
        let safe_name: String = filename
            .chars()
            .map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c })
            .collect();
        let target = cx.prompt_for_new_path(&dir, Some(&safe_name));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(path))) = target.await {
                let _ = this.update_in(cx, |_, window, cx| {
                    let Some(service) = super::service(cx) else { return };
                    spawn_op(window, cx, async move { service.save_media(source, path).await }, |_, _, window, cx| {
                        window.push_notification(Notification::success(t("保存しました", "Saved")), cx);
                    });
                });
            }
        })
        .detach();
    }

    fn react(&mut self, unique_id: String, key: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(handle) = self.handle.clone() else { return };
        self.reaction_picker = None;
        spawn_op(window, cx, async move { handle.toggle_reaction(unique_id, key).await }, |_, _, _, _| {});
    }

    // --- rendering ------------------------------------------------------------

    fn render_entry(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(entry) = self.entries.get(ix).cloned() else { return div().into_any_element() };
        let theme = cx.theme().clone();
        let use_24h = super::settings(cx).use_24h_clock;
        match entry {
            TimelineEntry::DateDivider { ts, .. } => div()
                .flex()
                .items_center()
                .gap_3()
                .px_4()
                .py_2()
                .child(div().flex_1().h(px(1.)).bg(theme.border))
                .child(div().text_xs().text_color(theme.muted_foreground).child(format_date(ts)))
                .child(div().flex_1().h(px(1.)).bg(theme.border))
                .into_any_element(),
            TimelineEntry::ReadMarker { .. } => div()
                .flex()
                .items_center()
                .gap_2()
                .px_4()
                .py_1()
                .child(div().flex_1().h(px(1.)).bg(theme.primary))
                .child(div().text_xs().text_color(theme.primary).child(t("ここから未読", "New")))
                .into_any_element(),
            TimelineEntry::TimelineStart { .. } => div()
                .px_4()
                .py_4()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(t("ルームの始まり", "Beginning of the room"))
                .into_any_element(),
            TimelineEntry::State { text, ts, .. } => div()
                .flex()
                .justify_center()
                .gap_2()
                .px_4()
                .py_0p5()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(text)
                .child(format_time(ts, use_24h))
                .into_any_element(),
            TimelineEntry::Message(m) => {
                let continued = match ix.checked_sub(1).and_then(|p| self.entries.get(p)) {
                    Some(TimelineEntry::Message(prev)) => {
                        prev.sender == m.sender && m.ts.saturating_sub(prev.ts) < 5 * 60 * 1000 && m.reply_to.is_none()
                    }
                    _ => false,
                };
                self.render_message(&m, continued, window, cx)
            }
        }
    }

    fn render_message(&mut self, m: &MessageItem, continued: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let settings = super::settings(cx).clone();
        let theme = cx.theme().clone();
        let layout = settings.message_layout;
        let hovered = self.hovered.as_deref() == Some(m.unique_id.as_str());
        let avatar_img = super::avatar_image(m.sender_avatar.as_ref(), cx);
        let time = format_time(m.ts, settings.use_24h_clock);
        let body = self.render_body(m, window, cx);
        let extras = self.render_extras(m, cx);
        let actions = if hovered { Some(self.render_actions(m, cx)) } else { None };
        let uid = m.unique_id.clone();

        let name_el = div()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(name_color(m.sender.as_str()))
            .child(m.sender_name.clone());

        let content: AnyElement = match layout {
            MessageLayout::Irc => div()
                .flex()
                .gap_2()
                .px_4()
                .py_0p5()
                .child(div().w(px(52.)).flex_none().text_xs().pt_0p5().text_color(theme.muted_foreground).child(time.clone()))
                .child(div().w(px(120.)).flex_none().truncate().child(name_el))
                .child(div().flex_1().min_w_0().child(body).child(extras))
                .into_any_element(),
            MessageLayout::Bubble => {
                let own = m.own;
                let bubble = div()
                    .max_w(gpui::relative(0.75))
                    .px_3()
                    .py_2()
                    .rounded_xl()
                    .bg(if own { theme.primary.opacity(0.18) } else { theme.muted })
                    .when(!continued && !own, |d| d.child(name_el))
                    .child(body)
                    .child(div().flex().justify_end().text_xs().text_color(theme.muted_foreground).child(time.clone()));
                div()
                    .flex()
                    .gap_2()
                    .px_4()
                    .py_0p5()
                    .when(own, |d| d.flex_row_reverse())
                    .child(if !own && !continued {
                        avatar(&m.sender_name, m.sender.as_str(), avatar_img, px(28.))
                    } else {
                        div().w(px(28.)).flex_none().into_any_element()
                    })
                    .child(div().flex().flex_col().when(own, |d| d.items_end()).child(bubble).child(extras))
                    .into_any_element()
            }
            MessageLayout::Modern => div()
                .flex()
                .gap_3()
                .px_4()
                .when(!continued, |d| d.pt_2())
                .pb_0p5()
                .child(if continued {
                    div()
                        .w(px(36.))
                        .flex_none()
                        .text_xs()
                        .text_color(if hovered { theme.muted_foreground } else { gpui::transparent_black() })
                        .pt_0p5()
                        .child(time.clone())
                        .into_any_element()
                } else {
                    avatar(&m.sender_name, m.sender.as_str(), avatar_img, px(36.))
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .when(!continued, |d| {
                            d.child(
                                div()
                                    .flex()
                                    .items_baseline()
                                    .gap_2()
                                    .child(name_el)
                                    .child(div().text_xs().text_color(theme.muted_foreground).child(time.clone())),
                            )
                        })
                        .child(body)
                        .child(extras),
                )
                .into_any_element(),
        };

        div()
            .id(SharedString::from(format!("msg-{uid}")))
            .relative()
            .when(m.highlighted, |d| d.bg(theme.warning.opacity(0.08)))
            .hover(|d| d.bg(theme.list_hover.opacity(0.5)))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered {
                    this.hovered = Some(uid.clone());
                } else if this.hovered.as_deref() == Some(uid.as_str()) {
                    this.hovered = None;
                }
                cx.notify();
            }))
            .child(content)
            .children(actions)
            .into_any_element()
    }

    fn render_actions(&mut self, m: &MessageItem, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let uid = m.unique_id.clone();
        let mut bar = div()
            .absolute()
            .top(px(-10.))
            .right(px(16.))
            .flex()
            .gap_0p5()
            .p_0p5()
            .rounded_md()
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .shadow_md();
        let id_react = uid.clone();
        bar = bar.child(icon_button(format!("react-{uid}"), "face-slightly-smiling-plus", t("リアクション", "React")).xsmall().on_click(
            cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.reaction_picker = if this.reaction_picker.as_deref() == Some(id_react.as_str()) { None } else { Some(id_react.clone()) };
                cx.notify();
            }),
        ));
        if m.can_reply {
            let item = m.clone();
            bar = bar.child(icon_button(format!("reply-{uid}"), "reply", t("返信", "Reply")).xsmall().on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| {
                    this.editing = None;
                    this.reply_to = Some(item.clone());
                    this.composer.update(cx, |c, cx| c.focus(window, cx));
                    cx.notify();
                },
            )));
        }
        if m.editable {
            let item = m.clone();
            bar = bar.child(icon_button(format!("edit-{uid}"), "pencil", t("編集", "Edit")).xsmall().on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| {
                    let text = match &item.body {
                        MessageBody::Text { body, .. } => body.clone(),
                        _ => return,
                    };
                    this.reply_to = None;
                    this.editing = Some(item.clone());
                    this.composer.update(cx, |c, cx| {
                        c.set_value(text, window, cx);
                        c.focus(window, cx);
                    });
                    cx.notify();
                },
            )));
        }
        if let Some(event_id) = m.event_id.clone() {
            let room = self.room_id.clone();
            bar = bar.child(icon_button(format!("pin-{uid}"), "pin", t("ピン留め", "Pin")).xsmall().on_click(cx.listener(
                move |_, _: &ClickEvent, window, cx| {
                    let Some(service) = super::service(cx) else { return };
                    let (r, e) = (room.clone(), event_id.to_string());
                    spawn_op(window, cx, async move { service.pin(r, e, true).await }, |_, _, window, cx| {
                        window.push_notification(Notification::success(t("ピン留めしました", "Pinned")), cx);
                    });
                },
            )));
        }
        if m.own && !matches!(m.body, MessageBody::Redacted) {
            let id = uid.clone();
            bar = bar.child(icon_button(format!("del-{uid}"), "trash", t("削除", "Delete")).xsmall().on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| {
                    let Some(handle) = this.handle.clone() else { return };
                    let id = id.clone();
                    spawn_op(window, cx, async move { handle.redact(id, None).await }, |_, _, _, _| {});
                },
            )));
        }
        bar.into_any_element()
    }

    fn render_extras(&mut self, m: &MessageItem, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let settings = super::settings(cx).clone();
        let mut col = div().flex().flex_col().gap_1();

        if m.edited {
            col = col.child(div().text_xs().text_color(theme.muted_foreground).child(t("(編集済み)", "(edited)")));
        }
        match &m.send_state {
            SendState::Sending => {
                col = col.child(
                    div().flex().items_center().gap_1().text_xs().text_color(theme.muted_foreground).child(icon("clock").size_3()).child(t("送信中", "Sending")),
                )
            }
            SendState::Failed(err) => {
                col = col.child(div().text_xs().text_color(theme.danger).child(format!("{}: {err}", t("送信失敗", "Failed to send"))))
            }
            SendState::Sent => {}
        }
        if let Some(text) = shield_text(&m.shield) {
            col = col.child(
                div().flex().items_center().gap_1().text_xs().text_color(theme.warning).child(icon("shield").size_3()).child(text),
            );
        }

        // Link previews (text metadata only; no remote images are loaded).
        if settings.link_previews {
            if let Some(url) = m.links.first().cloned() {
                match self.previews.get(&url) {
                    Some(Some(p)) => {
                        let link = p.url.clone();
                        col = col.child(
                            div()
                                .id(SharedString::from(format!("lp-{}", m.unique_id)))
                                .max_w(px(420.))
                                .pl_3()
                                .py_1()
                                .border_l_2()
                                .border_color(theme.primary)
                                .cursor_pointer()
                                .when_some(p.site_name.clone(), |d, s| d.child(div().text_xs().text_color(theme.muted_foreground).child(s)))
                                .when_some(p.title.clone(), |d, s| d.child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(s)))
                                .when_some(p.description.clone(), |d, s| {
                                    d.child(div().text_xs().text_color(theme.muted_foreground).line_clamp(3).child(s))
                                })
                                .on_click(move |_, _, cx| open_link(&link, cx)),
                        );
                    }
                    Some(None) => {}
                    None => {
                        self.previews.insert(url.clone(), None);
                        if let Some(service) = super::service(cx) {
                            let u = url.clone();
                            cx.spawn(async move |this, cx| {
                                let result = runtime::run(async move { service.link_preview(u).await }).await;
                                let _ = this.update(cx, |this, cx| {
                                    this.previews.insert(url, result.ok().filter(|p| p.title.is_some() || p.description.is_some()));
                                    cx.notify();
                                });
                            })
                            .detach();
                        }
                    }
                }
            }
        }

        // Reactions.
        if !m.reactions.is_empty() || self.reaction_picker.as_deref() == Some(m.unique_id.as_str()) {
            let mut row = div().flex().flex_wrap().gap_1();
            for (i, r) in m.reactions.iter().enumerate() {
                let (uid, key) = (m.unique_id.clone(), r.key.clone());
                let tip = r.senders.join(", ");
                row = row.child(
                    div()
                        .id(SharedString::from(format!("rx-{}-{i}", m.unique_id)))
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_1p5()
                        .py_0p5()
                        .rounded_full()
                        .border_1()
                        .border_color(if r.mine { theme.primary } else { theme.border })
                        .bg(if r.mine { theme.primary.opacity(0.15) } else { theme.background })
                        .cursor_pointer()
                        .text_sm()
                        .child(r.key.clone())
                        .child(div().text_xs().child(r.count.to_string()))
                        .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.react(uid.clone(), key.clone(), window, cx))),
                );
            }
            if self.reaction_picker.as_deref() == Some(m.unique_id.as_str()) {
                for (i, e) in QUICK_REACTIONS.iter().enumerate() {
                    let (uid, key) = (m.unique_id.clone(), e.to_string());
                    row = row.child(
                        div()
                            .id(SharedString::from(format!("qr-{}-{i}", m.unique_id)))
                            .px_1()
                            .rounded_md()
                            .cursor_pointer()
                            .text_lg()
                            .hover(|d| d.bg(theme.list_hover))
                            .child(*e)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.react(uid.clone(), key.clone(), window, cx))),
                    );
                }
            }
            col = col.child(row);
        }

        // Read receipts of others.
        if settings.show_read_receipts && !m.read_by.is_empty() {
            let names = m.read_by.join(", ");
            col = col.child(
                div()
                    .flex()
                    .justify_end()
                    .gap_1()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(icon("eye").size_3())
                    .child(div().truncate().max_w(px(320.)).child(names)),
            );
        }
        col.into_any_element()
    }

    fn render_body(&mut self, m: &MessageItem, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let settings = super::settings(cx).clone();
        let mut col = div().flex().flex_col().gap_1().min_w_0();
        if let Some(reply) = &m.reply_to {
            col = col.child(
                div()
                    .pl_2()
                    .border_l_2()
                    .border_color(theme.muted_foreground)
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(reply.sender.clone()))
                    .child(div().line_clamp(2).child(reply.body.clone())),
            );
        }
        let muted = theme.muted_foreground;
        let body: AnyElement = match &m.body {
            MessageBody::Text { body, html, emote, notice } => {
                let blocks = match html {
                    Some(h) => html::parse(h),
                    None => html::plain_to_blocks(body),
                };
                let mut el = render_blocks(&m.unique_id, &blocks, cx);
                if *emote {
                    el = div().flex().gap_1().child(div().child(format!("* {}", m.sender_name))).child(el).into_any_element();
                }
                if *notice {
                    el = div().text_color(muted).child(el).into_any_element();
                }
                el
            }
            MessageBody::Image { body, source, width, height, is_gif } => {
                let max = settings.image_size.max_px();
                let (w, h) = match (width, height) {
                    (Some(w), Some(h)) if *w > 0 && *h > 0 => {
                        let scale = (max / *w as f32).min(max / *h as f32).min(1.0);
                        (*w as f32 * scale, *h as f32 * scale)
                    }
                    _ => (max, max * 0.75),
                };
                let paused = *is_gif && !settings.autoplay_media && !self.gifs_playing.contains(&m.unique_id);
                let media = super::state(cx).media.clone();
                let image = if paused { None } else { media.update(cx, |c, cx| c.thumbnail(&m.unique_id, source, cx)) };
                let (src, name, uid) = (source.clone(), body.clone(), m.unique_id.clone());
                div()
                    .id(SharedString::from(format!("img-{}", m.unique_id)))
                    .w(px(w))
                    .h(px(h))
                    .rounded_md()
                    .overflow_hidden()
                    .bg(theme.muted)
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .child(match image {
                        Some(image) => img(image).w(px(w)).h(px(h)).into_any_element(),
                        None if paused => div().flex().items_center().gap_1().child(icon("image")).child("GIF").into_any_element(),
                        None => icon("image").text_color(muted).into_any_element(),
                    })
                    .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                        if paused {
                            this.gifs_playing.insert(uid.clone());
                            cx.notify();
                        } else if ev.click_count() >= 2 {
                            this.save_media(src.clone(), name.clone(), window, cx);
                        }
                    }))
                    .into_any_element()
            }
            MessageBody::File { body, source, size, .. } => self.file_card(&m.unique_id, "file", body, *size, source.clone(), cx),
            MessageBody::Video { body, source } => self.file_card(&m.unique_id, "video", body, None, source.clone(), cx),
            MessageBody::Audio { body, source } => self.file_card(&m.unique_id, "volume-2", body, None, source.clone(), cx),
            MessageBody::Location { body } => div().text_color(muted).child(format!("📍 {body}")).into_any_element(),
            MessageBody::Sticker { body } => div().text_color(muted).child(format!("[{}] {body}", t("ステッカー", "Sticker"))).into_any_element(),
            MessageBody::Poll { question } => div().text_color(muted).child(format!("📊 {question}")).into_any_element(),
            MessageBody::Redacted => div().italic().text_color(muted).child(t("メッセージは削除されました", "Message deleted")).into_any_element(),
            MessageBody::Encrypted => div()
                .flex()
                .items_center()
                .gap_1()
                .italic()
                .text_color(muted)
                .child(icon("lock").size_3())
                .child(t("復号できないメッセージ（鍵の到着待ち）", "Unable to decrypt (waiting for keys)"))
                .into_any_element(),
            MessageBody::Unsupported(kind) => div().italic().text_color(muted).child(format!("{}: {kind}", t("未対応のイベント", "Unsupported event"))).into_any_element(),
        };
        col.child(body).into_any_element()
    }

    fn file_card(&mut self, uid: &str, icon_name: &str, name: &str, size: Option<u64>, source: MediaRef, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let filename = name.to_owned();
        div()
            .flex()
            .items_center()
            .gap_2()
            .p_2()
            .max_w(px(360.))
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .child(icon(icon_name).size_5())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().truncate().child(name.to_owned()))
                    .when_some(size, |d, s| d.child(div().text_xs().text_color(theme.muted_foreground).child(human_size(s)))),
            )
            .child(icon_button(format!("save-{uid}"), "download", t("保存", "Save")).xsmall().on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| this.save_media(source.clone(), filename.clone(), window, cx),
            )))
            .into_any_element()
    }

    fn render_composer(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mut col = div().flex().flex_col().px_4().pb_3().pt_1().gap_1().flex_none();

        if !self.typing.is_empty() {
            col = col.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("{} {}", self.typing.join(", "), t("が入力中…", "typing…"))),
            );
        }
        if !self.suggestions.is_empty() {
            let mut s = div().flex().flex_col().p_1().rounded_md().border_1().border_color(theme.border).bg(theme.popover);
            for (i, (label, insert)) in self.suggestions.clone().into_iter().enumerate() {
                s = s.child(
                    div()
                        .id(SharedString::from(format!("sugg-{i}")))
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .text_sm()
                        .hover(|d| d.bg(theme.list_hover))
                        .child(label)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.apply_suggestion(insert.clone(), window, cx))),
                );
            }
            col = col.child(s);
        }
        let banner = match (&self.editing, &self.reply_to) {
            (Some(_), _) => Some(("pencil", t("メッセージを編集中", "Editing message").to_owned())),
            (None, Some(r)) => Some(("reply", format!("{} {}", r.sender_name, t("に返信", "— replying")))),
            _ => None,
        };
        if let Some((icon_name, text)) = banner {
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(theme.muted)
                    .text_sm()
                    .child(icon(icon_name).size_4())
                    .child(div().flex_1().truncate().child(text))
                    .child(icon_button("cancel-compose", "close", t("キャンセル", "Cancel")).xsmall().on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            if this.editing.take().is_some() {
                                this.composer.update(cx, |c, cx| c.set_value("", window, cx));
                            }
                            this.reply_to = None;
                            cx.notify();
                        },
                    ))),
            );
        }
        col.child(
            div()
                .flex()
                .items_end()
                .gap_1()
                .p_1()
                .rounded_lg()
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .child(div().flex_1().min_w_0().child(Textarea::new(&self.composer).appearance(false)))
                .child(
                    icon_button("attach", "paperclip", t("ファイルを添付", "Attach file"))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.attach(window, cx))),
                )
                .child(
                    Button::new("send")
                        .icon(icon("send-horizontal"))
                        .primary()
                        .tooltip(t("送信", "Send"))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.send(window, cx))),
                ),
        )
    }
}

impl Render for RoomView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let pinned_banner = None::<AnyElement>;
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.send_files(paths.paths().to_vec(), window, cx);
            }))
            .children(pinned_banner)
            .when(self.paginating, |d| {
                d.child(div().flex().justify_center().py_1().text_xs().text_color(theme.muted_foreground).child(t("読み込み中…", "Loading…")))
            })
            .child(
                list(self.list.clone(), cx.processor(|this, ix: usize, window, cx| this.render_entry(ix, window, cx)))
                    .flex_1()
                    .min_h_0(),
            )
            .child(self.render_composer(cx))
    }
}

fn entry_id(e: &TimelineEntry) -> &str {
    match e {
        TimelineEntry::Message(m) => &m.unique_id,
        TimelineEntry::State { unique_id, .. }
        | TimelineEntry::DateDivider { unique_id, .. }
        | TimelineEntry::ReadMarker { unique_id }
        | TimelineEntry::TimelineStart { unique_id } => unique_id,
    }
}

fn shield_text(s: &Shield) -> Option<String> {
    match s {
        Shield::None => None,
        Shield::Unverified => Some(t("未検証のデバイスから送信", "Sent from an unverified device").to_owned()),
        Shield::Warning(w) => Some(w.clone()),
    }
}

fn name_color(seed: &str) -> gpui::Hsla {
    let hash = seed.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32);
    gpui::hsla((hash % 360) as f32 / 360.0, 0.55, 0.55, 1.0)
}

fn open_link(url: &str, cx: &mut App) {
    if html::is_safe_url(url) {
        cx.open_url(url);
    }
}

fn styled_spans(id: String, spans: &[Span], cx: &App) -> AnyElement {
    let theme = cx.theme();
    let mut text = String::new();
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let mut links: Vec<(Range<usize>, String)> = Vec::new();
    for span in spans {
        let start = text.len();
        text.push_str(&span.text);
        let range = start..text.len();
        if range.is_empty() {
            continue;
        }
        let mut style = HighlightStyle::default();
        let mut styled = false;
        if span.bold {
            style.font_weight = Some(FontWeight::BOLD);
            styled = true;
        }
        if span.italic {
            style.font_style = Some(FontStyle::Italic);
            styled = true;
        }
        if span.strike {
            style.strikethrough = Some(StrikethroughStyle { thickness: px(1.), color: None });
            styled = true;
        }
        if span.code {
            style.background_color = Some(theme.muted);
            styled = true;
        }
        if let Some(link) = &span.link {
            style.color = Some(theme.primary);
            style.underline = Some(UnderlineStyle { thickness: px(1.), color: None, wavy: false });
            styled = true;
            links.push((range.clone(), link.clone()));
        }
        if styled {
            highlights.push((range, style));
        }
    }
    let styled = StyledText::new(text).with_highlights(highlights);
    if links.is_empty() {
        return div().child(styled).into_any_element();
    }
    let ranges: Vec<Range<usize>> = links.iter().map(|(r, _)| r.clone()).collect();
    let urls: Vec<String> = links.into_iter().map(|(_, u)| u).collect();
    InteractiveText::new(SharedString::from(id), styled)
        .on_click(ranges, move |ix, _, cx| {
            if let Some(url) = urls.get(ix) {
                open_link(url, cx);
            }
        })
        .into_any_element()
}

fn render_blocks(uid: &str, blocks: &[Block], cx: &App) -> AnyElement {
    let theme = cx.theme();
    let mut col = div().flex().flex_col().gap_1().min_w_0();
    for (i, block) in blocks.iter().enumerate() {
        let id = format!("txt-{uid}-{i}");
        col = col.child(match block {
            Block::Paragraph(spans) => styled_spans(id, spans, cx),
            Block::Heading(spans) => div().text_lg().font_weight(FontWeight::BOLD).child(styled_spans(id, spans, cx)).into_any_element(),
            Block::Quote(spans) => div()
                .pl_2()
                .border_l_2()
                .border_color(theme.border)
                .text_color(theme.muted_foreground)
                .child(styled_spans(id, spans, cx))
                .into_any_element(),
            Block::ListItem { ordered, spans } => div()
                .flex()
                .gap_2()
                .pl_2()
                .child(match ordered {
                    Some(n) => format!("{n}."),
                    None => "•".to_owned(),
                })
                .child(div().flex_1().min_w_0().child(styled_spans(id, spans, cx)))
                .into_any_element(),
            Block::Code(code) => div()
                .p_2()
                .rounded_md()
                .bg(theme.muted)
                .font_family(cx.theme().mono_font_family.clone())
                .text_sm()
                .child(code.clone())
                .into_any_element(),
            Block::Rule => div().h(px(1.)).my_1().bg(theme.border).into_any_element(),
        });
    }
    col.into_any_element()
}

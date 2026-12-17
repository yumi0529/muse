//! A room timeline (matrix-sdk-ui) mapped to UI view models.

use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use futures::StreamExt as _;
use matrix_sdk::ruma::{
    OwnedEventId, OwnedRoomId, OwnedUserId,
    api::client::receipt::create_receipt::v3::ReceiptType,
    events::{
        Mentions,
        room::message::{MessageType, RoomMessageEventContent, RoomMessageEventContentWithoutRelation},
    },
};
use matrix_sdk::room::edit::EditedContent;
use matrix_sdk_ui::timeline::{
    AttachmentConfig, AttachmentSource, EventTimelineItem, MsgLikeKind, RoomExt as _, Timeline, TimelineDetails,
    TimelineEventItemId, TimelineEventShieldState, TimelineItem, TimelineItemContent,
    TimelineItemKind, VirtualTimelineItem, MembershipChange, EventSendState,
};
use tokio::sync::Mutex;

use super::{MatrixService, html, types::*};

/// Live handle to one room's timeline.
pub struct TimelineHandle {
    pub room_id: OwnedRoomId,
    timeline: Arc<Timeline>,
    task: tokio::task::JoinHandle<()>,
    items: Arc<Mutex<Vec<Arc<TimelineItem>>>>,
}

impl Drop for TimelineHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl std::fmt::Debug for TimelineHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TimelineHandle").field("room_id", &self.room_id).finish()
    }
}

pub type TimelineSender = async_channel::Sender<Vec<TimelineEntry>>;

impl MatrixService {
    /// Subscribe to a room timeline. Every change produces a full snapshot of
    /// view models on `updates`.
    pub async fn open_timeline(&self, room_id: OwnedRoomId, updates: TimelineSender) -> Result<Arc<TimelineHandle>> {
        let room = self.room(&room_id)?;
        let timeline = Arc::new(room.timeline().await.map_err(|e| anyhow!("{e}"))?);
        let (initial, mut stream) = timeline.subscribe().await;
        let items: Arc<Mutex<Vec<Arc<TimelineItem>>>> = Arc::new(Mutex::new(initial.into_iter().collect()));

        let me = self.clone();
        let items_task = items.clone();
        let own = self.user_id();
        let task = tokio::spawn(async move {
            let snapshot = {
                let items = items_task.lock().await;
                map_items(&me, &items, own.as_ref())
            };
            let _ = updates.send(snapshot).await;

            while let Some(diffs) = stream.next().await {
                let snapshot = {
                    let mut items = items_task.lock().await;
                    let mut vector: imbl::Vector<Arc<TimelineItem>> = items.iter().cloned().collect();
                    for diff in diffs {
                        diff.apply(&mut vector);
                    }
                    *items = vector.into_iter().collect();
                    map_items(&me, &items, own.as_ref())
                };
                if updates.send(snapshot).await.is_err() {
                    break;
                }
            }
        });

        Ok(Arc::new(TimelineHandle { room_id, timeline, task, items }))
    }
}

impl TimelineHandle {
    pub async fn paginate_back(&self) -> Result<bool> {
        Ok(self.timeline.paginate_backwards(30).await?)
    }

    /// Send a text message. `markdown` controls whether the body is parsed as
    /// Markdown. Mentions are detected from `@user:server` ids in the text.
    pub async fn send_text(&self, body: String, markdown: bool, reply_to: Option<OwnedEventId>) -> Result<()> {
        let (content, _) = build_text_content(&body, markdown);
        match reply_to {
            Some(event_id) => {
                self.timeline.send_reply(content, event_id).await?;
            }
            None => {
                let full: RoomMessageEventContent = content.into();
                self.timeline.send(full.into()).await?;
            }
        }
        Ok(())
    }

    pub async fn send_emote(&self, body: String, markdown: bool) -> Result<()> {
        let content = if markdown {
            RoomMessageEventContent::emote_markdown(body)
        } else {
            RoomMessageEventContent::emote_plain(body)
        };
        self.timeline.send(content.into()).await?;
        Ok(())
    }

    pub async fn edit(&self, unique_id: String, body: String, markdown: bool) -> Result<()> {
        let id = self.item_id(&unique_id).await.context("message not found")?;
        let (content, _) = build_text_content(&body, markdown);
        self.timeline.edit(&id, EditedContent::RoomMessage(content)).await?;
        Ok(())
    }

    pub async fn redact(&self, unique_id: String, reason: Option<String>) -> Result<()> {
        let id = self.item_id(&unique_id).await.context("message not found")?;
        self.timeline.redact(&id, reason.as_deref()).await?;
        Ok(())
    }

    pub async fn toggle_reaction(&self, unique_id: String, key: String) -> Result<()> {
        let id = self.item_id(&unique_id).await.context("message not found")?;
        self.timeline.toggle_reaction(&id, &key).await?;
        Ok(())
    }

    pub async fn send_file(&self, path: std::path::PathBuf) -> Result<()> {
        let mime = mime_guess::from_path(&path).first_or_octet_stream();
        let config = AttachmentConfig::default();
        self.timeline
            .send_attachment(AttachmentSource::File(path), mime, config)
            .await?;
        Ok(())
    }

    pub async fn send_bytes(&self, bytes: Vec<u8>, filename: String) -> Result<()> {
        let mime = mime_guess::from_path(&filename).first_or_octet_stream();
        self.timeline
            .send_attachment(AttachmentSource::Data { bytes, filename }, mime, AttachmentConfig::default())
            .await?;
        Ok(())
    }

    /// Move the read receipt. Private receipts keep "read" hidden from others
    /// when the user turned off "send read receipts".
    pub async fn mark_as_read(&self, public: bool) -> Result<()> {
        let receipt = if public { ReceiptType::Read } else { ReceiptType::ReadPrivate };
        self.timeline.mark_as_read(receipt).await?;
        Ok(())
    }

    async fn item_id(&self, unique_id: &str) -> Option<TimelineEventItemId> {
        let items = self.items.lock().await;
        items.iter().find_map(|item| {
            let ev = item.as_event()?;
            if item.unique_id().0 == unique_id {
                Some(ev.identifier())
            } else {
                None
            }
        })
    }
}

/// Build message content, turning `@user:server` mentions into pills and the
/// `m.mentions` field (intentional mentions).
pub fn build_text_content(body: &str, markdown: bool) -> (RoomMessageEventContentWithoutRelation, Vec<OwnedUserId>) {
    let mut mentioned: Vec<OwnedUserId> = Vec::new();
    let mut md = String::with_capacity(body.len());
    let mut room_mention = false;
    for (i, word) in body.split_inclusive(char::is_whitespace).enumerate() {
        let trimmed = word.trim_end();
        let tail = &word[trimmed.len()..];
        let candidate = trimmed.trim_end_matches(|c: char| matches!(c, ',' | '.' | '!' | '?' | ':' | ';'));
        let punct = &trimmed[candidate.len()..];
        if candidate == "@room" {
            room_mention = true;
        }
        if let Ok(uid) = matrix_sdk::ruma::UserId::parse(candidate) {
            if markdown {
                md.push_str(&format!("[{}](https://matrix.to/#/{})", uid, uid));
            } else {
                md.push_str(candidate);
            }
            md.push_str(punct);
            md.push_str(tail);
            if !mentioned.contains(&uid) {
                mentioned.push(uid);
            }
            continue;
        }
        let _ = i;
        md.push_str(word);
    }
    let content = if markdown {
        RoomMessageEventContentWithoutRelation::text_markdown(md)
    } else {
        RoomMessageEventContentWithoutRelation::text_plain(body)
    };
    let mut mentions = Mentions::with_user_ids(mentioned.clone());
    mentions.room = room_mention;
    let content = content.add_mentions(mentions);
    (content, mentioned)
}

fn profile_name(details: &TimelineDetails<matrix_sdk_ui::timeline::Profile>, fallback: &OwnedUserId) -> String {
    match details {
        TimelineDetails::Ready(p) => p.display_name.clone().unwrap_or_else(|| fallback.localpart().to_owned()),
        _ => fallback.localpart().to_owned(),
    }
}

fn profile_avatar(details: &TimelineDetails<matrix_sdk_ui::timeline::Profile>) -> Option<matrix_sdk::ruma::OwnedMxcUri> {
    match details {
        TimelineDetails::Ready(p) => p.avatar_url.clone(),
        _ => None,
    }
}

fn map_items(service: &MatrixService, items: &[Arc<TimelineItem>], own: Option<&OwnedUserId>) -> Vec<TimelineEntry> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let unique_id = item.unique_id().0.to_string();
        match item.kind() {
            TimelineItemKind::Virtual(v) => match v {
                VirtualTimelineItem::DateDivider(ts) => {
                    out.push(TimelineEntry::DateDivider { unique_id, ts: ts.0.into() })
                }
                VirtualTimelineItem::ReadMarker => out.push(TimelineEntry::ReadMarker { unique_id }),
                VirtualTimelineItem::TimelineStart => out.push(TimelineEntry::TimelineStart { unique_id }),
            },
            TimelineItemKind::Event(ev) => {
                if let Some(entry) = map_event(service, unique_id, ev, own) {
                    out.push(entry);
                }
            }
        }
    }
    out
}

fn map_event(
    _service: &MatrixService,
    unique_id: String,
    ev: &EventTimelineItem,
    own: Option<&OwnedUserId>,
) -> Option<TimelineEntry> {
    let sender = ev.sender().to_owned();
    let sender_name = profile_name(ev.sender_profile(), &sender);
    let ts: u64 = ev.timestamp().0.into();

    let state_text = |text: String, kind: StateChangeKind| TimelineEntry::State {
        unique_id: unique_id.clone(),
        kind,
        text,
        ts,
    };

    let content = ev.content();
    let (body, reply_to, edited, links) = match content {
        TimelineItemContent::MsgLike(msg) => {
            let reply_to = msg.in_reply_to.as_ref().map(|r| {
                let (sender, body) = match &r.event {
                    TimelineDetails::Ready(e) => (
                        profile_name(&e.sender_profile, &e.sender),
                        e.content
                            .as_message()
                            .map(|m| m.body().lines().next().unwrap_or_default().to_owned())
                            .unwrap_or_else(|| "…".to_owned()),
                    ),
                    _ => (String::new(), "…".to_owned()),
                };
                ReplyPreview { event_id: r.event_id.clone(), sender, body }
            });
            match &msg.kind {
                MsgLikeKind::Message(m) => {
                    let (body, links) = map_message(m.msgtype());
                    (body, reply_to, m.is_edited(), links)
                }
                MsgLikeKind::Sticker(s) => (
                    MessageBody::Sticker { body: s.content().body.clone() },
                    reply_to,
                    false,
                    vec![],
                ),
                MsgLikeKind::Poll(p) => (
                    MessageBody::Poll {
                        question: p.fallback_text().unwrap_or_default().lines().next().unwrap_or_default().to_owned(),
                    },
                    reply_to,
                    false,
                    vec![],
                ),
                MsgLikeKind::Redacted => (MessageBody::Redacted, None, false, vec![]),
                MsgLikeKind::UnableToDecrypt(_) => (MessageBody::Encrypted, None, false, vec![]),
                MsgLikeKind::Other(o) => (MessageBody::Unsupported(o.event_type().to_string()), None, false, vec![]),
                _ => (MessageBody::Unsupported("location".into()), None, false, vec![]),
            }
        }
        TimelineItemContent::MembershipChange(change) => {
            let target = change.display_name().unwrap_or_else(|| change.user_id().localpart().to_owned());
            let text = match change.change() {
                Some(MembershipChange::Joined) => format!("{target} が参加しました"),
                Some(MembershipChange::Left) => format!("{target} が退出しました"),
                Some(MembershipChange::Invited) => format!("{sender_name} が {target} を招待しました"),
                Some(MembershipChange::Kicked) => format!("{sender_name} が {target} をキックしました"),
                Some(MembershipChange::Banned) => format!("{sender_name} が {target} をBANしました"),
                Some(MembershipChange::KickedAndBanned) => format!("{sender_name} が {target} をキックしBANしました"),
                Some(MembershipChange::Unbanned) => format!("{sender_name} が {target} のBANを解除しました"),
                Some(MembershipChange::InvitationAccepted) => format!("{target} が招待を受け入れました"),
                Some(MembershipChange::InvitationRejected) => format!("{target} が招待を断りました"),
                Some(MembershipChange::InvitationRevoked) => format!("{target} への招待が取り消されました"),
                _ => format!("{target} のメンバー状態が変わりました"),
            };
            return Some(state_text(text, StateChangeKind::Membership));
        }
        TimelineItemContent::ProfileChange(change) => {
            let text = if let Some(name) = change.displayname_change() {
                format!(
                    "{} が表示名を {} に変更しました",
                    name.old.clone().unwrap_or_else(|| change.user_id().localpart().to_owned()),
                    name.new.clone().unwrap_or_default()
                )
            } else {
                format!("{sender_name} がアバターを変更しました")
            };
            return Some(state_text(text, StateChangeKind::Profile));
        }
        TimelineItemContent::OtherState(state) => {
            use matrix_sdk_ui::timeline::AnyOtherStateEventContentChange as C;
            let text = match state.content() {
                C::RoomName(_) => format!("{sender_name} が部屋名を変更しました"),
                C::RoomTopic(_) => format!("{sender_name} がトピックを変更しました"),
                C::RoomAvatar(_) => format!("{sender_name} が部屋のアバターを変更しました"),
                C::RoomEncryption(_) => "この部屋ではエンドツーエンド暗号化が有効です".to_owned(),
                C::RoomCreate(_) => format!("{sender_name} が部屋を作成しました"),
                C::RoomPinnedEvents(_) => format!("{sender_name} がピン留めを変更しました"),
                C::RoomPowerLevels(_) => format!("{sender_name} が権限を変更しました"),
                _ => return None,
            };
            return Some(state_text(text, StateChangeKind::Other));
        }
        TimelineItemContent::CallInvite => {
            return Some(state_text(format!("{sender_name} が通話を開始しました"), StateChangeKind::Other));
        }
        TimelineItemContent::RtcNotification { .. } => {
            return Some(state_text(format!("{sender_name} が通話を開始しました"), StateChangeKind::Other));
        }
        _ => return None,
    };

    let own_user = own.is_some_and(|o| *o == sender);
    let mut reactions = Vec::new();
    for (key, by_sender) in ev.reactions().iter() {
        let senders: Vec<String> = by_sender.keys().map(|u| u.localpart().to_owned()).collect();
        let mine = own.is_some_and(|o| by_sender.contains_key(o));
        reactions.push(ReactionGroup { key: key.clone(), count: by_sender.len(), senders, mine });
    }
    let read_by: Vec<String> = ev
        .read_receipts()
        .keys()
        .filter(|u| Some(*u) != own)
        .map(|u| u.localpart().to_owned())
        .collect();
    let send_state = match ev.send_state() {
        None | Some(EventSendState::Sent { .. }) => SendState::Sent,
        Some(EventSendState::NotSentYet { .. }) => SendState::Sending,
        Some(EventSendState::SendingFailed { error, .. }) => SendState::Failed(error.to_string()),
    };
    let shield = match ev.get_shield(false) {
        TimelineEventShieldState::None => Shield::None,
        TimelineEventShieldState::Grey { .. } => Shield::Unverified,
        TimelineEventShieldState::Red { .. } => Shield::Warning("未検証のデバイスから送信されました".into()),
    };

    Some(TimelineEntry::Message(MessageItem {
        unique_id,
        event_id: ev.event_id().map(ToOwned::to_owned),
        sender_avatar: profile_avatar(ev.sender_profile()),
        sender,
        sender_name,
        ts,
        body,
        edited,
        own: own_user,
        editable: ev.is_editable(),
        can_reply: ev.can_be_replied_to(),
        highlighted: ev.is_highlighted(),
        reactions,
        reply_to,
        read_by,
        send_state,
        shield,
        links,
    }))
}

fn map_message(msgtype: &MessageType) -> (MessageBody, Vec<String>) {
    match msgtype {
        MessageType::Text(t) => {
            let html = t.formatted.as_ref().filter(|f| f.format == matrix_sdk::ruma::events::room::message::MessageFormat::Html).map(|f| f.body.clone());
            let links = html::safe_links(&t.body);
            (MessageBody::Text { body: t.body.clone(), html, emote: false, notice: false }, links)
        }
        MessageType::Notice(t) => {
            let html = t.formatted.as_ref().map(|f| f.body.clone());
            let links = html::safe_links(&t.body);
            (MessageBody::Text { body: t.body.clone(), html, emote: false, notice: true }, links)
        }
        MessageType::Emote(t) => {
            let html = t.formatted.as_ref().map(|f| f.body.clone());
            let links = html::safe_links(&t.body);
            (MessageBody::Text { body: t.body.clone(), html, emote: true, notice: false }, links)
        }
        MessageType::Image(img) => {
            let (w, h) = img
                .info
                .as_ref()
                .map(|i| (i.width.map(|v| u64::from(v) as u32), i.height.map(|v| u64::from(v) as u32)))
                .unwrap_or((None, None));
            let is_gif = img.info.as_ref().and_then(|i| i.mimetype.as_deref()) == Some("image/gif");
            (
                MessageBody::Image {
                    body: img.body.clone(),
                    source: MediaRef(Arc::new(img.source.clone())),
                    width: w,
                    height: h,
                    is_gif,
                },
                vec![],
            )
        }
        MessageType::Video(v) => (MessageBody::Video { body: v.body.clone(), source: MediaRef(Arc::new(v.source.clone())) }, vec![]),
        MessageType::Audio(a) => (MessageBody::Audio { body: a.body.clone(), source: MediaRef(Arc::new(a.source.clone())) }, vec![]),
        MessageType::File(f) => (
            MessageBody::File {
                body: f.filename.clone().unwrap_or_else(|| f.body.clone()),
                source: MediaRef(Arc::new(f.source.clone())),
                size: f.info.as_ref().and_then(|i| i.size).map(u64::from),
                mimetype: f.info.as_ref().and_then(|i| i.mimetype.clone()),
            },
            vec![],
        ),
        MessageType::Location(l) => (MessageBody::Location { body: l.body.clone() }, vec![]),
        other => (MessageBody::Unsupported(other.msgtype().to_owned()), vec![]),
    }
}

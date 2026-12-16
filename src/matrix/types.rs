//! Plain, `Send` view models handed from the network side to the UI.
//! Nothing here holds a reference into matrix-sdk, so the UI can keep them
//! freely and the network side never blocks on the UI.

use std::sync::Arc;

use matrix_sdk::ruma::{OwnedEventId, OwnedMxcUri, OwnedRoomId, OwnedUserId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Membership {
    Joined,
    Invited,
    Left,
    Knocked,
    Banned,
}

#[derive(Clone, Debug)]
pub struct RoomSummary {
    pub room_id: OwnedRoomId,
    pub name: String,
    pub avatar: Option<OwnedMxcUri>,
    pub topic: Option<String>,
    pub alias: Option<String>,
    pub is_direct: bool,
    pub is_space: bool,
    pub is_encrypted: bool,
    pub membership: Membership,
    pub unread_messages: u64,
    pub unread_notifications: u64,
    pub unread_mentions: u64,
    pub marked_unread: bool,
    /// Space ids this room belongs to (from m.space.child / m.space.parent).
    pub parents: Vec<OwnedRoomId>,
    pub inviter: Option<String>,
    pub last_message: Option<String>,
    pub last_ts: u64,
    pub has_active_call: bool,
    pub member_count: u64,
}

#[derive(Clone, Debug)]
pub enum SyncStatus {
    Starting,
    Running,
    Offline(String),
    Stopped,
}

#[derive(Clone, Debug)]
pub struct ReactionGroup {
    pub key: String,
    pub count: usize,
    pub senders: Vec<String>,
    pub mine: bool,
}

#[derive(Clone, Debug)]
pub enum MessageBody {
    Text { body: String, html: Option<String>, emote: bool, notice: bool },
    Image { body: String, source: MediaRef, width: Option<u32>, height: Option<u32>, is_gif: bool },
    Video { body: String, source: MediaRef },
    Audio { body: String, source: MediaRef },
    File { body: String, source: MediaRef, size: Option<u64>, mimetype: Option<String> },
    Location { body: String },
    Sticker { body: String },
    Poll { question: String },
    Redacted,
    Encrypted,
    Unsupported(String),
}

/// Serialised `MediaSource` so the UI can ask for it later.
#[derive(Clone, Debug)]
pub struct MediaRef(pub Arc<matrix_sdk::ruma::events::room::MediaSource>);

#[derive(Clone, Debug)]
pub struct ReplyPreview {
    pub event_id: OwnedEventId,
    pub sender: String,
    pub body: String,
}

#[derive(Clone, Debug)]
pub enum SendState {
    Sent,
    Sending,
    Failed(String),
}

#[derive(Clone, Debug)]
pub enum Shield {
    None,
    Unverified,
    Warning(String),
}

#[derive(Clone, Debug)]
pub struct MessageItem {
    /// Stable id inside the timeline (transaction id or event id).
    pub unique_id: String,
    pub event_id: Option<OwnedEventId>,
    pub sender: OwnedUserId,
    pub sender_name: String,
    pub sender_avatar: Option<OwnedMxcUri>,
    pub ts: u64,
    pub body: MessageBody,
    pub edited: bool,
    pub own: bool,
    pub editable: bool,
    pub can_reply: bool,
    pub highlighted: bool,
    pub reactions: Vec<ReactionGroup>,
    pub reply_to: Option<ReplyPreview>,
    pub read_by: Vec<String>,
    pub send_state: SendState,
    pub shield: Shield,
    pub links: Vec<String>,
}

#[derive(Clone, Debug)]
pub enum StateChangeKind {
    Membership,
    Profile,
    Other,
}

#[derive(Clone, Debug)]
pub enum TimelineEntry {
    Message(MessageItem),
    /// Membership / profile / room state change, rendered as a small line.
    State { unique_id: String, kind: StateChangeKind, text: String, ts: u64 },
    DateDivider { unique_id: String, ts: u64 },
    ReadMarker { unique_id: String },
    TimelineStart { unique_id: String },
}

#[derive(Clone, Debug)]
pub struct MemberInfo {
    pub user_id: OwnedUserId,
    pub display_name: String,
    pub avatar: Option<OwnedMxcUri>,
    pub power_level: i64,
    pub membership: Membership,
}

#[derive(Clone, Debug)]
pub struct RoomDetails {
    pub room_id: OwnedRoomId,
    pub name: String,
    pub alias: Option<String>,
    pub topic: Option<String>,
    pub avatar: Option<OwnedMxcUri>,
    pub encrypted: bool,
    pub members: Vec<MemberInfo>,
    pub own_power_level: i64,
    pub kick_level: i64,
    pub ban_level: i64,
    pub invite_level: i64,
    pub pinned: Vec<OwnedEventId>,
    pub notification_mode: RoomNotificationModeChoice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoomNotificationModeChoice {
    Default,
    AllMessages,
    MentionsAndKeywords,
    Mute,
}

#[derive(Clone, Debug)]
pub struct DeviceInfo {
    pub device_id: String,
    pub display_name: Option<String>,
    pub last_seen_ip: Option<String>,
    pub last_seen_ts: Option<u64>,
    pub is_current: bool,
    pub verified: bool,
}

#[derive(Clone, Debug, Default)]
pub struct EncryptionStatus {
    pub device_verified: bool,
    pub cross_signing_ready: bool,
    pub recovery_enabled: bool,
    pub recovery_state: String,
    pub backup_enabled: bool,
    pub backup_state: String,
}

#[derive(Clone, Debug)]
pub struct VerificationEmoji {
    pub symbol: String,
    pub description: String,
}

#[derive(Clone, Debug)]
pub enum VerificationPhase {
    /// Someone asked us to verify; waiting for the user to accept.
    Requested { from: String, own_user: bool },
    /// We sent the request; waiting for the other side.
    Waiting,
    /// SAS started; show emojis and ask the user to compare.
    Emojis(Vec<VerificationEmoji>),
    Done,
    Cancelled(String),
}

#[derive(Clone, Debug)]
pub struct VerificationUpdate {
    pub flow_id: String,
    pub user_id: OwnedUserId,
    pub phase: VerificationPhase,
}

#[derive(Clone, Debug)]
pub struct NotificationInfo {
    pub room_id: OwnedRoomId,
    pub room_name: String,
    pub sender: String,
    pub body: String,
    pub is_mention: bool,
    pub is_highlight: bool,
}

#[derive(Clone, Debug)]
pub struct Profile {
    pub user_id: OwnedUserId,
    pub display_name: Option<String>,
    pub avatar: Option<OwnedMxcUri>,
}

#[derive(Clone, Debug)]
pub struct LinkPreview {
    pub url: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub site_name: Option<String>,
}

/// Events pushed from the network side to the UI.
#[derive(Clone, Debug)]
pub enum MatrixEvent {
    SyncStatus(SyncStatus),
    Rooms(Vec<RoomSummary>),
    Typing { room_id: OwnedRoomId, users: Vec<String> },
    Notification(NotificationInfo),
    Verification(VerificationUpdate),
    EncryptionChanged,
    ProfileChanged(Profile),
    IgnoredUsers(Vec<OwnedUserId>),
    /// The server rejected our token (logged out elsewhere, etc.)
    SessionInvalidated(String),
    CallMembersChanged { room_id: OwnedRoomId },
}

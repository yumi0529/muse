//! Room-level operations: create / join / leave, invites, moderation,
//! membership lists, pins and per-room notification modes.

use anyhow::{Context as _, Result, anyhow};
use matrix_sdk::{
    Room, RoomMemberships,
    notification_settings::RoomNotificationMode,
    ruma::{
        EventId, OwnedRoomId, OwnedRoomOrAliasId, OwnedUserId, RoomId, UserId,
        api::client::room::{Visibility, create_room::v3::Request as CreateRoomRequest},
        events::{
            StateEventType,
            room::encryption::RoomEncryptionEventContent,
            InitialStateEvent,
        },
    },
};

use super::{MatrixService, types::*};

/// Room ids of the spaces that list this room as a child, or that this room
/// claims as a parent.
pub(crate) async fn parent_spaces(room: &Room) -> Vec<OwnedRoomId> {
    let mut parents = Vec::new();
    if let Ok(events) = room.get_state_events(StateEventType::SpaceParent).await {
        for ev in events {
            if let Some(key) = raw_state_key(&ev) {
                if let Ok(id) = RoomId::parse(&key) {
                    parents.push(id);
                }
            }
        }
    }
    parents
}

/// Room ids listed as m.space.child of a space (with a non-empty content).
pub(crate) async fn space_children(space: &Room) -> Vec<OwnedRoomId> {
    let mut children = Vec::new();
    if let Ok(events) = space.get_state_events(StateEventType::SpaceChild).await {
        for ev in events {
            let has_via = match &ev {
                matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState::Sync(raw) => raw
                    .get_field::<serde_json::Value>("content")
                    .ok()
                    .flatten()
                    .and_then(|c| c.get("via").cloned())
                    .is_some_and(|v| v.as_array().is_some_and(|a| !a.is_empty())),
                matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState::Stripped(raw) => raw
                    .get_field::<serde_json::Value>("content")
                    .ok()
                    .flatten()
                    .and_then(|c| c.get("via").cloned())
                    .is_some_and(|v| v.as_array().is_some_and(|a| !a.is_empty())),
            };
            if !has_via {
                continue;
            }
            if let Some(key) = raw_state_key(&ev) {
                if let Ok(id) = RoomId::parse(&key) {
                    children.push(id);
                }
            }
        }
    }
    children
}

fn raw_state_key(ev: &matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState) -> Option<String> {
    match ev {
        matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState::Sync(raw) => {
            raw.get_field::<String>("state_key").ok().flatten()
        }
        matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState::Stripped(raw) => {
            raw.get_field::<String>("state_key").ok().flatten()
        }
    }
}

fn power_to_i64(level: matrix_sdk::ruma::events::room::power_levels::UserPowerLevel) -> i64 {
    use matrix_sdk::ruma::events::room::power_levels::UserPowerLevel;
    match level {
        UserPowerLevel::Infinite => i64::MAX,
        UserPowerLevel::Int(v) => v.into(),
        _ => 0,
    }
}

impl MatrixService {
    pub fn room(&self, room_id: &RoomId) -> Result<Room> {
        self.client.get_room(room_id).ok_or_else(|| anyhow!("部屋が見つかりません"))
    }

    pub async fn create_room(
        &self,
        name: String,
        topic: Option<String>,
        encrypted: bool,
        public: bool,
        invite: Vec<OwnedUserId>,
    ) -> Result<OwnedRoomId> {
        let mut request = CreateRoomRequest::new();
        request.name = Some(name);
        request.topic = topic.filter(|t| !t.trim().is_empty());
        request.invite = invite;
        request.visibility = if public { Visibility::Public } else { Visibility::Private };
        if encrypted {
            let content = RoomEncryptionEventContent::with_recommended_defaults();
            request.initial_state =
                vec![InitialStateEvent::with_empty_state_key(content).to_raw_any()];
        }
        let room = self.client.create_room(request).await?;
        Ok(room.room_id().to_owned())
    }

    /// Open (or create) a 1:1 encrypted DM with a user.
    pub async fn open_dm(&self, user_id: OwnedUserId) -> Result<OwnedRoomId> {
        if let Some(room) = self.client.get_dm_room(&user_id) {
            return Ok(room.room_id().to_owned());
        }
        let room = self.client.create_dm(&user_id).await?;
        Ok(room.room_id().to_owned())
    }

    pub async fn join(&self, id_or_alias: String) -> Result<OwnedRoomId> {
        let id = OwnedRoomOrAliasId::try_from(id_or_alias.trim())
            .map_err(|_| anyhow!("部屋IDまたはエイリアスの形式が正しくありません"))?;
        let room = self.client.join_room_by_id_or_alias(&id, &[]).await?;
        Ok(room.room_id().to_owned())
    }

    pub async fn accept_invite(&self, room_id: OwnedRoomId) -> Result<()> {
        self.room(&room_id)?.join().await?;
        self.publish_rooms().await;
        Ok(())
    }

    pub async fn reject_invite(&self, room_id: OwnedRoomId) -> Result<()> {
        self.room(&room_id)?.leave().await?;
        self.publish_rooms().await;
        Ok(())
    }

    pub async fn leave(&self, room_id: OwnedRoomId) -> Result<()> {
        self.room(&room_id)?.leave().await?;
        self.publish_rooms().await;
        Ok(())
    }

    pub async fn invite(&self, room_id: OwnedRoomId, user: String) -> Result<()> {
        let user = UserId::parse(user.trim()).map_err(|_| anyhow!("ユーザーIDの形式が正しくありません（例: @alice:example.org）"))?;
        self.room(&room_id)?.invite_user_by_id(&user).await?;
        Ok(())
    }

    pub async fn kick(&self, room_id: OwnedRoomId, user: OwnedUserId, reason: Option<String>) -> Result<()> {
        self.room(&room_id)?.kick_user(&user, reason.as_deref()).await?;
        Ok(())
    }

    pub async fn ban(&self, room_id: OwnedRoomId, user: OwnedUserId, reason: Option<String>) -> Result<()> {
        self.room(&room_id)?.ban_user(&user, reason.as_deref()).await?;
        Ok(())
    }

    pub async fn set_typing(&self, room_id: OwnedRoomId, typing: bool) -> Result<()> {
        self.room(&room_id)?.typing_notice(typing).await?;
        Ok(())
    }

    pub async fn pin(&self, room_id: OwnedRoomId, event_id: String, pin: bool) -> Result<()> {
        let room = self.room(&room_id)?;
        let event_id = EventId::parse(&event_id).context("invalid event id")?;
        if pin {
            room.pin_event(&event_id).await?;
        } else {
            room.unpin_event(&event_id).await?;
        }
        Ok(())
    }

    pub async fn room_details(&self, room_id: OwnedRoomId) -> Result<RoomDetails> {
        let room = self.room(&room_id)?;
        let own = self.client.user_id().map(ToOwned::to_owned).context("not logged in")?;
        let name = room.display_name().await.map(|n| n.to_string()).unwrap_or_else(|_| room_id.to_string());

        let power_levels = room.power_levels().await.ok();
        let mut members = Vec::new();
        for member in room.members(RoomMemberships::JOIN | RoomMemberships::INVITE).await? {
            let power = power_levels
                .as_ref()
                .map(|pl| power_to_i64(pl.for_user(member.user_id())))
                .unwrap_or(0);
            members.push(MemberInfo {
                user_id: member.user_id().to_owned(),
                display_name: member.name().to_owned(),
                avatar: member.avatar_url().map(ToOwned::to_owned),
                power_level: power,
                membership: match member.membership() {
                    matrix_sdk::ruma::events::room::member::MembershipState::Invite => Membership::Invited,
                    _ => Membership::Joined,
                },
            });
        }
        members.sort_by(|a, b| {
            b.power_level.cmp(&a.power_level).then_with(|| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()))
        });

        let (own_pl, kick, ban, invite) = match &power_levels {
            Some(pl) => (
                power_to_i64(pl.for_user(&own)),
                i64::from(pl.kick),
                i64::from(pl.ban),
                i64::from(pl.invite),
            ),
            None => (0, 50, 50, 0),
        };

        let settings = self.client.notification_settings().await;
        let mode = match settings.get_user_defined_room_notification_mode(&room_id).await {
            None => RoomNotificationModeChoice::Default,
            Some(RoomNotificationMode::AllMessages) => RoomNotificationModeChoice::AllMessages,
            Some(RoomNotificationMode::MentionsAndKeywordsOnly) => RoomNotificationModeChoice::MentionsAndKeywords,
            Some(RoomNotificationMode::Mute) => RoomNotificationModeChoice::Mute,
        };

        Ok(RoomDetails {
            room_id: room_id.clone(),
            name,
            alias: room.canonical_alias().map(|a| a.to_string()),
            topic: room.topic(),
            avatar: room.avatar_url(),
            encrypted: room.encryption_state().is_encrypted(),
            members,
            own_power_level: own_pl,
            kick_level: kick,
            ban_level: ban,
            invite_level: invite,
            pinned: room.pinned_event_ids().unwrap_or_default(),
            notification_mode: mode,
        })
    }

    pub async fn set_room_notification_mode(
        &self,
        room_id: OwnedRoomId,
        mode: RoomNotificationModeChoice,
    ) -> Result<()> {
        let settings = self.client.notification_settings().await;
        match mode {
            RoomNotificationModeChoice::Default => {
                settings.delete_user_defined_room_rules(&room_id).await?;
            }
            RoomNotificationModeChoice::AllMessages => {
                settings.set_room_notification_mode(&room_id, RoomNotificationMode::AllMessages).await?
            }
            RoomNotificationModeChoice::MentionsAndKeywords => {
                settings
                    .set_room_notification_mode(&room_id, RoomNotificationMode::MentionsAndKeywordsOnly)
                    .await?
            }
            RoomNotificationModeChoice::Mute => {
                settings.set_room_notification_mode(&room_id, RoomNotificationMode::Mute).await?
            }
        }
        Ok(())
    }

    /// Children of every joined space, for building the space rail filter.
    pub async fn space_tree(&self) -> Vec<(OwnedRoomId, Vec<OwnedRoomId>)> {
        let mut out = Vec::new();
        for space in self.client.joined_space_rooms() {
            out.push((space.room_id().to_owned(), space_children(&space).await));
        }
        out
    }
}

//! Everything that talks to the homeserver.
//!
//! `MatrixService` is cheap to clone and every method is meant to be called
//! from the tokio runtime (`runtime::run`). Results are plain view models from
//! [`types`]; long-lived updates are pushed through the `MatrixEvent` channel.

pub mod account;
pub mod encryption;
pub mod html;
pub mod media;
pub mod rooms;
pub mod timeline;
pub mod types;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use matrix_sdk::{
    AuthSession, Client, LoopCtrl, SessionChange,
    authentication::matrix::MatrixSession,
    config::SyncSettings,
    encryption::{BackupDownloadStrategy, EncryptionSettings},
    ruma::{
        OwnedRoomId, OwnedUserId, UserId,
        api::client::{
            filter::FilterDefinition,
            uiaa::{AuthData, MatrixUserIdentifier, Password, UserIdentifier},
        },
        events::{
            AnySyncMessageLikeEvent, AnySyncTimelineEvent, SyncMessageLikeEvent,
            room::message::MessageType,
            typing::SyncTypingEvent,
        },
    },
    store::RoomLoadSettings,
    SessionMeta, SessionTokens,
};
use matrix_sdk_base::crypto::CollectStrategy;
use tokio::sync::Mutex;

use crate::paths;
use crate::secure_store::{self, StoredSession};
use types::*;

pub type EventSender = async_channel::Sender<MatrixEvent>;

#[derive(Default)]
struct Previews {
    /// room -> (preview text, timestamp ms)
    last: HashMap<OwnedRoomId, (String, u64)>,
}

#[derive(Clone)]
pub struct MatrixService {
    pub client: Client,
    events: EventSender,
    previews: Arc<Mutex<Previews>>,
    sync_task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    pub(crate) verifications: Arc<encryption::VerificationRegistry>,
    store_dir: PathBuf,
}

impl std::fmt::Debug for MatrixService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MatrixService").finish_non_exhaustive()
    }
}

fn device_display_name() -> String {
    let os = if cfg!(target_os = "windows") {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else {
        "Linux"
    };
    format!("Muse ({os})")
}

async fn build_client(server: &str, store_dir: &PathBuf, passphrase: &str) -> Result<Client> {
    std::fs::create_dir_all(store_dir).context("could not create local store directory")?;
    let client = Client::builder()
        // Accepts either a server name (discovered through .well-known) or a URL.
        .server_name_or_homeserver_url(server)
        // Encrypted SQLite state + crypto + event cache store.
        .sqlite_store(store_dir, Some(passphrase))
        .handle_refresh_tokens()
        .with_encryption_settings(EncryptionSettings {
            // We bootstrap cross-signing ourselves, and only when the server has
            // no identity for this account yet (never overwrite an existing one).
            auto_enable_cross_signing: false,
            backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
            auto_enable_backups: false,
        })
        // Do not share room keys with devices their owner has not signed (MSC4153).
        .with_room_key_recipient_strategy(CollectStrategy::IdentityBasedStrategy)
        .build()
        .await
        .map_err(|err| anyhow!("ホームサーバーに接続できません: {err}"))?;
    Ok(client)
}

impl MatrixService {
    fn new(client: Client, events: EventSender, store_dir: PathBuf) -> Self {
        Self {
            client,
            events,
            previews: Default::default(),
            sync_task: Default::default(),
            verifications: Default::default(),
            store_dir,
        }
    }

    pub fn user_id(&self) -> Option<OwnedUserId> {
        self.client.user_id().map(ToOwned::to_owned)
    }

    pub fn device_id(&self) -> Option<String> {
        self.client.device_id().map(|d| d.to_string())
    }

    pub fn homeserver(&self) -> String {
        self.client.homeserver().to_string()
    }

    pub(crate) fn emit(&self, event: MatrixEvent) {
        let _ = self.events.try_send(event);
    }

    /// Password login. The password is used once and never stored.
    pub async fn login(
        server: String,
        username: String,
        password: zeroize::Zeroizing<String>,
        events: EventSender,
    ) -> Result<Self> {
        secure_store::check_available()?;
        let server = server.trim().to_owned();
        let username = username.trim().to_owned();
        if server.is_empty() {
            bail!("ホームサーバーを入力してください");
        }
        if username.is_empty() || password.is_empty() {
            bail!("ユーザー名とパスワードを入力してください");
        }

        // A fresh, random store directory per login. Its passphrase lives in the
        // OS credential store only.
        let store_id = {
            use rand::RngCore as _;
            let mut b = [0u8; 12];
            rand::rng().fill_bytes(&mut b);
            b.iter().map(|x| format!("{x:02x}")).collect::<String>()
        };
        let store_dir = paths::data_dir().join("accounts").join(&store_id);
        let passphrase = secure_store::store_passphrase(&store_id, true)?;

        let result: Result<Self> = async {
            let client = build_client(&server, &store_dir, &passphrase).await?;
            let response = client
                .matrix_auth()
                .login_username(&username, &password)
                .initial_device_display_name(&device_display_name())
                .request_refresh_token()
                .send()
                .await
                .map_err(|err| anyhow!("ログインに失敗しました: {err}"))?;

            let session = StoredSession {
                homeserver: client.homeserver().to_string(),
                user_id: response.user_id.to_string(),
                device_id: response.device_id.to_string(),
                access_token: response.access_token.clone(),
                refresh_token: response.refresh_token.clone(),
                store_id: store_id.clone(),
            };
            secure_store::save_session(&session)?;

            let service = Self::new(client, events, store_dir.clone());

            // Initialise cross-signing only if the account has no identity on the
            // server yet. Existing identities are never overwritten.
            let enc = service.client.encryption();
            if let Err(err) = enc.bootstrap_cross_signing_if_needed(None).await {
                if let Some(uiaa) = err.as_uiaa_response() {
                    let mut pw = Password::new(
                        UserIdentifier::Matrix(MatrixUserIdentifier::new(response.user_id.to_string())),
                        password.to_string(),
                    );
                    pw.session = uiaa.session.clone();
                    // Still the "if needed" variant: it re-checks the server and
                    // never replaces an existing cross-signing identity.
                    if let Err(err) = enc.bootstrap_cross_signing_if_needed(Some(AuthData::Password(pw))).await {
                        tracing::warn!("cross-signing bootstrap failed: {err}");
                    }
                } else {
                    tracing::warn!("cross-signing check failed: {err}");
                }
            }
            Ok(service)
        }
        .await;

        if result.is_err() {
            let _ = std::fs::remove_dir_all(&store_dir);
            let _ = secure_store::delete_store_passphrase(&store_id);
        }
        result
    }

    /// Restore the saved session from the OS credential store, if any.
    pub async fn restore(events: EventSender) -> Result<Option<Self>> {
        secure_store::check_available()?;
        let Some(saved) = secure_store::load_session()? else {
            return Ok(None);
        };
        let store_dir = paths::data_dir().join("accounts").join(&saved.store_id);
        let passphrase = secure_store::store_passphrase(&saved.store_id, false)?;
        let client = build_client(&saved.homeserver, &store_dir, &passphrase).await?;

        let session = MatrixSession {
            meta: SessionMeta {
                user_id: saved.user_id.parse().context("invalid stored user id")?,
                device_id: saved.device_id.as_str().into(),
            },
            tokens: SessionTokens {
                access_token: saved.access_token.clone(),
                refresh_token: saved.refresh_token.clone(),
            },
        };
        client
            .matrix_auth()
            .restore_session(session, RoomLoadSettings::default())
            .await
            .map_err(|err| anyhow!("セッションを復元できません: {err}"))?;
        Ok(Some(Self::new(client, events, store_dir)))
    }

    /// Log out on the server and remove every local trace of the session.
    pub async fn logout(&self) -> Result<()> {
        self.stop_sync().await;
        if let Err(err) = self.client.matrix_auth().logout().await {
            tracing::warn!("server logout failed: {err}");
        }
        self.forget_local().await
    }

    /// Remove the local store, the store passphrase and the saved tokens.
    pub async fn forget_local(&self) -> Result<()> {
        let saved = secure_store::load_session().ok().flatten();
        secure_store::delete_session()?;
        if let Some(saved) = saved {
            let _ = secure_store::delete_store_passphrase(&saved.store_id);
        }
        let dir = self.store_dir.clone();
        // The sqlite files may still be open; retry briefly.
        for _ in 0..10 {
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => break,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
                Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
            }
        }
        Ok(())
    }

    /// Start the background sync loop and the event handlers.
    pub async fn start(&self) -> Result<()> {
        self.install_handlers();
        self.watch_session_changes();
        self.emit(MatrixEvent::SyncStatus(SyncStatus::Starting));

        // Rooms already in the store are shown immediately.
        self.publish_rooms().await;
        let me = self.clone();
        tokio::spawn(async move { me.backfill_previews().await });

        let me = self.clone();
        let task = tokio::spawn(async move {
            let filter = FilterDefinition::with_lazy_loading();
            let settings = SyncSettings::default()
                .filter(filter.into())
                .timeout(Duration::from_secs(30));
            let callback_service = me.clone();
            let result = me
                .client
                .sync_with_result_callback(settings, move |response| {
                    let me = callback_service.clone();
                    async move {
                        match response {
                            Ok(response) => {
                                me.emit(MatrixEvent::SyncStatus(SyncStatus::Running));
                                me.on_sync_response(&response).await;
                            }
                            Err(err) => {
                                if let Some(kind) = err.client_api_error_kind() {
                                    use matrix_sdk::ruma::api::error::ErrorKind;
                                    if matches!(kind, ErrorKind::UnknownToken(_)) {
                                        me.emit(MatrixEvent::SessionInvalidated(
                                            "このセッションは無効になりました".into(),
                                        ));
                                        return Ok(LoopCtrl::Break);
                                    }
                                }
                                me.emit(MatrixEvent::SyncStatus(SyncStatus::Offline(
                                    err.to_string(),
                                )));
                                tokio::time::sleep(Duration::from_secs(5)).await;
                            }
                        }
                        Ok(LoopCtrl::Continue)
                    }
                })
                .await;
            if let Err(err) = result {
                me.emit(MatrixEvent::SyncStatus(SyncStatus::Offline(err.to_string())));
            }
            me.emit(MatrixEvent::SyncStatus(SyncStatus::Stopped));
        });
        *self.sync_task.lock().await = Some(task);

        // Account level state the UI needs on start.
        let me = self.clone();
        tokio::spawn(async move {
            if let Ok(profile) = me.own_profile().await {
                me.emit(MatrixEvent::ProfileChanged(profile));
            }
            me.emit(MatrixEvent::IgnoredUsers(me.ignored_users().await));
            me.emit(MatrixEvent::EncryptionChanged);
        });
        Ok(())
    }

    pub async fn stop_sync(&self) {
        if let Some(task) = self.sync_task.lock().await.take() {
            task.abort();
        }
    }

    fn watch_session_changes(&self) {
        let me = self.clone();
        let mut changes = self.client.subscribe_to_session_changes();
        tokio::spawn(async move {
            while let Ok(change) = changes.recv().await {
                match change {
                    SessionChange::TokensRefreshed => {
                        // Keep the credential store in step with refreshed tokens.
                        if let (Some(AuthSession::Matrix(session)), Ok(Some(mut saved))) =
                            (me.client.session(), secure_store::load_session())
                        {
                            saved.access_token = session.tokens.access_token.clone();
                            saved.refresh_token = session.tokens.refresh_token.clone();
                            if let Err(err) = secure_store::save_session(&saved) {
                                tracing::error!("could not persist refreshed tokens: {err}");
                            }
                        }
                    }
                    SessionChange::UnknownToken(_) => {
                        me.emit(MatrixEvent::SessionInvalidated(
                            "このセッションはサーバー側で無効になりました".into(),
                        ));
                    }
                }
            }
        });
    }

    fn install_handlers(&self) {
        let me = self.clone();
        self.client.add_event_handler(move |ev: SyncTypingEvent, room: matrix_sdk::Room| {
            let me = me.clone();
            async move {
                let own = me.client.user_id().map(ToOwned::to_owned);
                let mut names = Vec::new();
                for user in ev.content.user_ids.iter() {
                    if Some(user) == own.as_ref() {
                        continue;
                    }
                    let name = match room.get_member_no_sync(user).await {
                        Ok(Some(m)) => m.name().to_owned(),
                        _ => user.localpart().to_owned(),
                    };
                    names.push(name);
                }
                me.emit(MatrixEvent::Typing { room_id: room.room_id().to_owned(), users: names });
            }
        });

        encryption::install_verification_handlers(self);
    }

    async fn on_sync_response(&self, response: &matrix_sdk::sync::SyncResponse) {
        let own = self.client.user_id().map(ToOwned::to_owned);
        let mut changed = false;
        {
            let mut previews = self.previews.lock().await;
            for (room_id, update) in &response.rooms.joined {
                for event in update.timeline.events.iter() {
                    let Ok(ev) = event.raw().deserialize() else { continue };
                    if let Some((text, ts)) = preview_of(&ev) {
                        previews.last.insert(room_id.clone(), (text, ts));
                        changed = true;
                    }
                }
            }
        }
        if changed || !response.rooms.joined.is_empty() || !response.rooms.invited.is_empty()
            || !response.rooms.left.is_empty()
        {
            self.publish_rooms().await;
        }

        // Desktop notifications: decide from the server's push rule evaluation.
        for (room_id, notifications) in &response.notifications {
            let Some(room) = self.client.get_room(room_id) else { continue };
            for n in notifications {
                let matrix_sdk::deserialized_responses::RawAnySyncOrStrippedTimelineEvent::Sync(raw) = &n.event else {
                    continue;
                };
                let Ok(ev) = raw.deserialize() else { continue };
                if Some(ev.sender()) == own.as_deref() {
                    continue;
                }
                let Some((body, _)) = preview_of(&ev) else { continue };
                let sender = match room.get_member_no_sync(ev.sender()).await {
                    Ok(Some(m)) => m.name().to_owned(),
                    _ => ev.sender().localpart().to_owned(),
                };
                let is_highlight = n.actions.iter().any(|a| a.is_highlight());
                let room_name = room
                    .display_name()
                    .await
                    .map(|n| n.to_string())
                    .unwrap_or_else(|_| room_id.to_string());
                self.emit(MatrixEvent::Notification(NotificationInfo {
                    room_id: room_id.clone(),
                    room_name,
                    sender,
                    body,
                    is_mention: is_highlight,
                    is_highlight,
                }));
            }
        }

        // Account data updates we surface.
        for raw in &response.account_data {
            if let Ok(Some(ty)) = raw.get_field::<String>("type") {
                if ty == "m.ignored_user_list" {
                    self.emit(MatrixEvent::IgnoredUsers(self.ignored_users().await));
                }
            }
        }
    }

    /// Fill room previews from the encrypted local event cache.
    async fn backfill_previews(&self) {
        let Some(event_cache) = self.client.event_cache() else { return };
        for room in self.client.joined_rooms() {
            let Ok((cache, _drop)) = event_cache.room(room.room_id()).await else { continue };
            let Ok(events) = cache.events().await else { continue };
            for event in events.iter().rev() {
                let Ok(ev) = event.raw().deserialize() else { continue };
                if let Some((text, ts)) = preview_of(&ev) {
                    self.previews.lock().await.last.entry(room.room_id().to_owned()).or_insert((text, ts));
                    break;
                }
            }
        }
        self.publish_rooms().await;
    }

    pub(crate) async fn publish_rooms(&self) {
        let rooms = self.room_summaries().await;
        self.emit(MatrixEvent::Rooms(rooms));
    }

    async fn room_summaries(&self) -> Vec<RoomSummary> {
        use matrix_sdk::RoomState;
        let previews = self.previews.lock().await.last.clone();
        let mut out = Vec::new();
        for room in self.client.rooms() {
            let membership = match room.state() {
                RoomState::Joined => Membership::Joined,
                RoomState::Invited => Membership::Invited,
                RoomState::Left => continue,
                RoomState::Knocked => Membership::Knocked,
                RoomState::Banned => continue,
            };
            let name = room
                .display_name()
                .await
                .map(|n| n.to_string())
                .unwrap_or_else(|_| room.room_id().to_string());
            let is_direct = room.is_direct().await.unwrap_or(false);
            let parents = rooms::parent_spaces(&room).await;
            let inviter = if membership == Membership::Invited {
                match room.invite_details().await {
                    Ok(details) => details.inviter.map(|m| m.name().to_owned()),
                    Err(_) => None,
                }
            } else {
                None
            };
            let counts = room.unread_notification_counts();
            let (last_message, last_ts) = previews
                .get(room.room_id())
                .map(|(t, ts)| (Some(t.clone()), *ts))
                .unwrap_or_else(|| {
                    let ts = room
                        .recency_stamp()
                        .map(|_| 0)
                        .unwrap_or(0);
                    (None, ts)
                });
            out.push(RoomSummary {
                room_id: room.room_id().to_owned(),
                name,
                avatar: room.avatar_url(),
                topic: room.topic(),
                alias: room.canonical_alias().map(|a| a.to_string()),
                is_direct,
                is_space: room.is_space(),
                is_encrypted: room.encryption_state().is_encrypted(),
                membership,
                unread_messages: room.num_unread_messages().max(counts.notification_count),
                unread_notifications: room.num_unread_notifications().max(counts.notification_count),
                unread_mentions: room.num_unread_mentions().max(counts.highlight_count),
                marked_unread: room.is_marked_unread(),
                parents,
                inviter,
                last_message,
                last_ts,
                has_active_call: room.has_active_room_call(),
                member_count: room.joined_members_count(),
            });
        }
        out
    }

    pub fn is_own_user(&self, user: &UserId) -> bool {
        self.client.user_id() == Some(user)
    }
}

/// Short text used for the room list preview and notifications.
fn preview_of(ev: &AnySyncTimelineEvent) -> Option<(String, u64)> {
    let ts: u64 = ev.origin_server_ts().0.into();
    match ev {
        AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(
            SyncMessageLikeEvent::Original(m),
        )) => {
            // Ignore edits: they replace an existing message.
            if m.content.relates_to.as_ref().is_some_and(|r| {
                matches!(r, matrix_sdk::ruma::events::room::message::Relation::Replacement(_))
            }) {
                return None;
            }
            let text = match &m.content.msgtype {
                MessageType::Text(t) => t.body.clone(),
                MessageType::Notice(t) => t.body.clone(),
                MessageType::Emote(t) => format!("* {}", t.body),
                MessageType::Image(_) => "🖼 画像".to_owned(),
                MessageType::Video(_) => "🎞 動画".to_owned(),
                MessageType::Audio(_) => "🔊 音声".to_owned(),
                MessageType::File(f) => format!("📎 {}", f.body),
                MessageType::Location(_) => "📍 位置情報".to_owned(),
                other => other.body().to_owned(),
            };
            Some((text.lines().next().unwrap_or_default().chars().take(120).collect(), ts))
        }
        AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomEncrypted(_)) => {
            Some(("🔒 暗号化されたメッセージ".to_owned(), ts))
        }
        AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::Sticker(_)) => {
            Some(("ステッカー".to_owned(), ts))
        }
        _ => None,
    }
}

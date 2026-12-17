//! MatrixRTC signalling: focus discovery, call membership state events,
//! LiveKit token acquisition and encrypted media-key exchange.
//!
//! Interop target is Element Call. Membership uses the per-device
//! `org.matrix.msc3401.call.member` state event (session format), media keys
//! are exchanged as Olm-encrypted `io.element.call.encryption_keys` to-device
//! messages and the LiveKit participant identity is `@user:server:DEVICE`.

use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use base64::Engine as _;
use matrix_sdk::{
    Client, Room,
    ruma::{
        MilliSecondsSinceUnixEpoch, OwnedDeviceId, OwnedRoomId, OwnedUserId, UserId,
        api::client::{account::request_openid_token, rtc::RtcTransport},
        events::{
            StateEventType,
            call::member::{
                ActiveFocus, ActiveLivekitFocus, Application, CallApplicationContent,
                CallMemberEventContent, CallMemberStateKey, CallScope, Focus, LivekitFocus,
            },
        },
        serde::Raw,
    },
};
use serde::{Deserialize, Serialize};

pub const KEY_EVENT_TYPE: &str = "io.element.call.encryption_keys";

/// Where to get LiveKit credentials from.
#[derive(Clone, Debug)]
pub enum FocusInfo {
    /// Legacy lk-jwt-service (`livekit_service_url`, `/sfu/get` with OpenID).
    JwtService { service_url: String },
    /// MSC4195: homeserver `/rtc/livekit/get_token` for a given SFU URL.
    HomeserverToken { sfu_url: String },
}

#[derive(Clone, Debug)]
pub struct LiveKitCredentials {
    pub url: String,
    pub jwt: String,
}

pub async fn discover_focus(client: &Client) -> Result<FocusInfo> {
    let transports = client
        .discover_rtc_transports()
        .await
        .map_err(|e| anyhow!("通話サーバー(MatrixRTC)の検出に失敗しました: {e}"))?
        .unwrap_or_default();
    // Prefer the legacy JWT service: it is what deployed Element Call uses for
    // the state-event based membership we send.
    for t in &transports {
        if let RtcTransport::LegacyLiveKit(info) = t {
            if let Some(url) = info.service_url.clone() {
                return Ok(FocusInfo::JwtService { service_url: url });
            }
        }
    }
    for t in &transports {
        if let RtcTransport::LiveKit(info) = t {
            return Ok(FocusInfo::HomeserverToken { sfu_url: info.url.clone() });
        }
    }
    bail!("このホームサーバーは通話（MatrixRTC / LiveKit）を案内していません")
}

pub fn livekit_identity(user: &UserId, device: &str) -> String {
    format!("{user}:{device}")
}

pub fn state_key(user: &UserId, device: &str) -> String {
    // Element Call format: `_@user:server_DEVICE_m.call`
    CallMemberStateKey::new(user.to_owned(), Some(format!("{device}_m.call")), true)
        .as_ref()
        .to_owned()
}

pub async fn send_membership(room: &Room, device: &OwnedDeviceId, focus: &FocusInfo, created_ts: Option<MilliSecondsSinceUnixEpoch>) -> Result<()> {
    let user = room.own_user_id().to_owned();
    #[allow(deprecated)]
    let preferred = match focus {
        FocusInfo::JwtService { service_url } => {
            let mut f = LivekitFocus::with_service_url(service_url.clone());
            f.alias = Some(room.room_id().to_string());
            Focus::Livekit(f)
        }
        FocusInfo::HomeserverToken { sfu_url } => Focus::Livekit(LivekitFocus::new(sfu_url.clone())),
    };
    let content = CallMemberEventContent::new(
        Application::Call(CallApplicationContent::new(String::new(), CallScope::Room)),
        device.clone(),
        ActiveFocus::Livekit(ActiveLivekitFocus::new()),
        vec![preferred],
        created_ts,
        Some(Duration::from_secs(4 * 60 * 60)),
    );
    let key = state_key(&user, device.as_str());
    room.send_state_event_raw("org.matrix.msc3401.call.member", &key, Raw::new(&content)?.cast_unchecked())
        .await
        .context("通話への参加状態を送信できません")?;
    Ok(())
}

pub async fn send_leave(room: &Room, device: &OwnedDeviceId) -> Result<()> {
    let user = room.own_user_id().to_owned();
    let content = CallMemberEventContent::new_empty(None);
    let key = state_key(&user, device.as_str());
    room.send_state_event_raw("org.matrix.msc3401.call.member", &key, Raw::new(&content)?.cast_unchecked())
        .await?;
    Ok(())
}

/// Current call members (user, device), excluding expired memberships.
pub async fn call_members(room: &Room) -> Vec<(OwnedUserId, OwnedDeviceId)> {
    let mut out = Vec::new();
    let Ok(events) = room.get_state_events(StateEventType::CallMember).await else {
        return out;
    };
    for raw in events {
        let matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState::Sync(raw) = raw else { continue };
        let Ok(ev) = raw.deserialize() else { continue };
        let matrix_sdk::ruma::events::AnySyncStateEvent::CallMember(
            matrix_sdk::ruma::events::SyncStateEvent::Original(ev),
        ) = ev
        else {
            continue;
        };
        for m in ev.content.active_memberships(Some(ev.origin_server_ts)) {
            if m.is_room_call() {
                out.push((ev.sender.clone(), m.device_id().to_owned()));
            }
        }
    }
    out
}

#[derive(Serialize)]
struct OpenIdToken {
    access_token: String,
    token_type: String,
    matrix_server_name: String,
    expires_in: u64,
}

#[derive(Serialize)]
struct SfuGetRequest<'a> {
    room: &'a str,
    openid_token: OpenIdToken,
    device_id: &'a str,
}

#[derive(Deserialize)]
struct SfuGetResponse {
    url: String,
    jwt: String,
}

pub async fn get_credentials(client: &Client, room_id: &OwnedRoomId, device: &str, focus: &FocusInfo, member_id: &str) -> Result<LiveKitCredentials> {
    match focus {
        FocusInfo::JwtService { service_url } => {
            let user = client.user_id().context("not logged in")?.to_owned();
            let token = client
                .send(request_openid_token::v3::Request::new(user))
                .await
                .context("OpenIDトークンを取得できません")?;
            let body = SfuGetRequest {
                room: room_id.as_str(),
                openid_token: OpenIdToken {
                    access_token: token.access_token.clone(),
                    token_type: token.token_type.to_string(),
                    matrix_server_name: token.matrix_server_name.to_string(),
                    expires_in: token.expires_in.as_secs(),
                },
                device_id: device,
            };
            let url = format!("{}/sfu/get", service_url.trim_end_matches('/'));
            if !url.starts_with("https://") {
                bail!("通話サーバーのURLがhttpsではありません");
            }
            let http = matrix_sdk::reqwest::Client::new();
            let response = http
                .post(&url)
                .header("content-type", "application/json")
                .body(serde_json::to_vec(&body)?)
                .send()
                .await
                .context("通話サーバーに接続できません")?;
            if !response.status().is_success() {
                bail!("通話サーバーが拒否しました: {}", response.status());
            }
            let bytes = response.bytes().await?;
            let parsed: SfuGetResponse = serde_json::from_slice(&bytes).context("通話サーバーの応答が不正です")?;
            Ok(LiveKitCredentials { url: parsed.url, jwt: parsed.jwt })
        }
        FocusInfo::HomeserverToken { sfu_url } => {
            let slot_id = "m.call#ROOM".to_owned();
            let response = client
                .rtc_livekit_get_token(sfu_url.clone(), room_id.clone(), slot_id, member_id.to_owned(), None)
                .await
                .context("LiveKitトークンを取得できません")?;
            Ok(LiveKitCredentials { url: sfu_url.clone(), jwt: response.jwt })
        }
    }
}

// --- media keys -------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct EncryptionKeyEntry {
    pub index: i32,
    pub key: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct KeyMember {
    pub claimed_device_id: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct KeySession {
    pub application: String,
    pub call_id: String,
    pub scope: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct EncryptionKeysContent {
    pub keys: EncryptionKeyEntry,
    pub room_id: String,
    pub member: KeyMember,
    pub session: KeySession,
    pub sent_ts: u64,
}

pub fn new_media_key() -> Vec<u8> {
    use rand::RngCore as _;
    let mut key = vec![0u8; 16];
    rand::rng().fill_bytes(&mut key);
    key
}

pub fn encode_key(key: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(key)
}

pub fn decode_key(key: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(key)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(key))
        .ok()
}

/// Send our current media key, Olm-encrypted, to every device in the call.
pub async fn send_key(
    client: &Client,
    room_id: &OwnedRoomId,
    own_device: &str,
    recipients: &[(OwnedUserId, OwnedDeviceId)],
    index: i32,
    key: &[u8],
) -> Result<()> {
    let content = EncryptionKeysContent {
        keys: EncryptionKeyEntry { index, key: encode_key(key) },
        room_id: room_id.to_string(),
        member: KeyMember { claimed_device_id: own_device.to_owned() },
        session: KeySession { application: "m.call".into(), call_id: String::new(), scope: "m.room".into() },
        sent_ts: MilliSecondsSinceUnixEpoch::now().0.into(),
    };
    let enc = client.encryption();
    let mut devices = Vec::new();
    for (user, device) in recipients {
        if let Ok(Some(d)) = enc.get_device(user, device).await {
            devices.push(d);
        }
    }
    if devices.is_empty() {
        return Ok(());
    }
    let refs: Vec<&matrix_sdk::encryption::identities::Device> = devices.iter().collect();
    let raw = Raw::new(&content)?.cast_unchecked();
    let failures = enc
        .encrypt_and_send_raw_to_device(refs, KEY_EVENT_TYPE, raw, matrix_sdk_base::crypto::CollectStrategy::IdentityBasedStrategy)
        .await?;
    if !failures.is_empty() {
        tracing::warn!("media key could not be delivered to {} device(s)", failures.len());
    }
    Ok(())
}

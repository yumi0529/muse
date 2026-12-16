//! Voice/video calls: MatrixRTC membership + LiveKit media with E2EE.

pub mod capture;
pub mod rtc;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use futures::StreamExt as _;
use livekit::{
    PlatformAudio, AudioProcessingOptions, Room as LkRoom, RoomEvent, RoomOptions,
    e2ee::{E2eeOptions, EncryptionType, key_provider::{KeyProvider, KeyProviderOptions}},
    id::ParticipantIdentity,
    options::TrackPublishOptions,
    track::{LocalAudioTrack, LocalTrack, LocalVideoTrack, RemoteTrack, TrackSource},
    webrtc::video_source::{RtcVideoSource, VideoResolution, native::NativeVideoSource},
};
use matrix_sdk::ruma::{OwnedDeviceId, OwnedRoomId, OwnedUserId, UserId, events::ToDeviceEventType};
use tokio::sync::Mutex;

use crate::matrix::MatrixService;
use capture::{FrameSlot, VideoFrameRgba};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallLayout {
    Spotlight,
    Grid,
}

#[derive(Clone, Debug)]
pub struct ParticipantView {
    pub identity: String,
    pub user_id: Option<OwnedUserId>,
    pub name: String,
    pub is_local: bool,
    pub speaking: bool,
    pub audio_muted: bool,
    pub video: Option<FrameSlot>,
    pub screen: Option<FrameSlot>,
}

#[derive(Clone, Debug, Default)]
pub struct CallSnapshot {
    pub room_id: Option<OwnedRoomId>,
    pub connecting: bool,
    pub connected: bool,
    pub mic_muted: bool,
    pub deafened: bool,
    pub camera_on: bool,
    pub screen_on: bool,
    pub e2ee: bool,
    pub participants: Vec<ParticipantView>,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub enum CallEvent {
    Changed,
    Ended(Option<String>),
}

#[derive(Clone, Debug, Default)]
pub struct MediaPrefs {
    pub microphone: Option<String>,
    pub speaker: Option<String>,
    pub camera: Option<String>,
    pub noise_suppression: bool,
    pub echo_cancellation: bool,
}

struct Active {
    service: MatrixService,
    room_id: OwnedRoomId,
    device_id: OwnedDeviceId,
    lk: Arc<LkRoom>,
    key_provider: KeyProvider,
    own_identity: ParticipantIdentity,
    key_index: i32,
    key: Vec<u8>,
    known_members: HashSet<(OwnedUserId, OwnedDeviceId)>,
    audio: Option<PlatformAudio>,
    mic: Option<LocalAudioTrack>,
    camera: Option<(LocalVideoTrack, capture::CaptureHandle)>,
    screen: Option<(LocalVideoTrack, capture::CaptureHandle)>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

/// Shared between the network side and the UI.
#[derive(Clone)]
pub struct CallManager {
    active: Arc<Mutex<Option<Active>>>,
    snapshot: Arc<StdMutex<CallSnapshot>>,
    frames: Arc<StdMutex<HashMap<String, (Option<FrameSlot>, Option<FrameSlot>)>>>,
    events: async_channel::Sender<CallEvent>,
}

impl CallManager {
    pub fn new(events: async_channel::Sender<CallEvent>) -> Self {
        Self {
            active: Default::default(),
            snapshot: Default::default(),
            frames: Default::default(),
            events,
        }
    }

    /// Cheap copy of the current state for rendering.
    pub fn snapshot(&self) -> CallSnapshot {
        self.snapshot.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn update(&self, f: impl FnOnce(&mut CallSnapshot)) {
        if let Ok(mut s) = self.snapshot.lock() {
            f(&mut s);
        }
        let _ = self.events.try_send(CallEvent::Changed);
    }

    pub fn list_devices() -> (Vec<String>, Vec<String>, Vec<String>) {
        let (mics, speakers) = match PlatformAudio::new() {
            Ok(a) => (
                a.recording_devices().map(|d| d.name.clone()).collect(),
                a.playout_devices().map(|d| d.name.clone()).collect(),
            ),
            Err(_) => (vec![], vec![]),
        };
        (mics, speakers, capture::list_cameras())
    }

    pub async fn join(&self, service: MatrixService, room_id: OwnedRoomId, prefs: MediaPrefs) -> Result<()> {
        if self.active.lock().await.is_some() {
            self.leave().await?;
        }
        self.update(|s| {
            *s = CallSnapshot { room_id: Some(room_id.clone()), connecting: true, ..Default::default() };
        });
        match self.join_inner(service, room_id, prefs).await {
            Ok(()) => Ok(()),
            Err(err) => {
                self.update(|s| {
                    s.connecting = false;
                    s.connected = false;
                    s.error = Some(err.to_string());
                });
                let _ = self.events.try_send(CallEvent::Ended(Some(err.to_string())));
                Err(err)
            }
        }
    }

    async fn join_inner(&self, service: MatrixService, room_id: OwnedRoomId, prefs: MediaPrefs) -> Result<()> {
        let client = service.client.clone();
        let room = service.room(&room_id)?;
        let user = client.user_id().context("not logged in")?.to_owned();
        let device: OwnedDeviceId = client.device_id().context("no device")?.to_owned();

        let focus = rtc::discover_focus(&client).await?;
        rtc::send_membership(&room, &device, &focus, None).await?;
        let member_id = {
            use rand::RngCore as _;
            let mut b = [0u8; 16];
            rand::rng().fill_bytes(&mut b);
            b.iter().map(|x| format!("{x:02x}")).collect::<String>()
        };
        let creds = match rtc::get_credentials(&client, &room_id, device.as_str(), &focus, &member_id).await {
            Ok(c) => c,
            Err(err) => {
                let _ = rtc::send_leave(&room, &device).await;
                return Err(err);
            }
        };

        // Media E2EE: per-participant keys (SFrame via LiveKit's key provider).
        let mut opts = KeyProviderOptions::default();
        opts.ratchet_salt = b"LKFrameEncryptionKey".to_vec();
        opts.key_ring_size = 16;
        let key_provider = KeyProvider::new(opts);
        let own_identity = ParticipantIdentity(rtc::livekit_identity(&user, device.as_str()));
        let key = rtc::new_media_key();
        key_provider.set_key(&own_identity, 0, key.clone());

        let mut room_opts = RoomOptions::default();
        room_opts.auto_subscribe = true;
        room_opts.adaptive_stream = true;
        room_opts.dynacast = true;
        room_opts.encryption = Some(E2eeOptions {
            encryption_type: EncryptionType::Gcm,
            key_provider: key_provider.clone(),
        });

        let (lk, mut lk_events) = LkRoom::connect(&creds.url, &creds.jwt, room_opts)
            .await
            .map_err(|e| anyhow!("LiveKitに接続できません: {e}"))?;
        let lk = Arc::new(lk);
        lk.e2ee_manager().set_enabled(true);

        // Microphone through the platform audio device module.
        let audio = PlatformAudio::new().ok();
        let mut mic = None;
        if let Some(audio) = &audio {
            if let Some(name) = &prefs.microphone {
                if let Some(d) = audio.recording_devices().find(|d| &d.name == name) {
                    let _ = audio.set_recording_device(&d.id);
                }
            }
            if let Some(name) = &prefs.speaker {
                if let Some(d) = audio.playout_devices().find(|d| &d.name == name) {
                    let _ = audio.set_playout_device(&d.id);
                }
            }
            let _ = audio.configure_audio_processing(AudioProcessingOptions {
                echo_cancellation: prefs.echo_cancellation,
                noise_suppression: prefs.noise_suppression,
                auto_gain_control: true,
                prefer_hardware_processing: true,
            });
            let track = LocalAudioTrack::create_audio_track("microphone", audio.rtc_source());
            let mut publish = TrackPublishOptions::default();
            publish.source = TrackSource::Microphone;
            lk.local_participant()
                .publish_track(LocalTrack::Audio(track.clone()), publish)
                .await
                .map_err(|e| anyhow!("マイクを公開できません: {e}"))?;
            mic = Some(track);
        }

        let mut active = Active {
            service: service.clone(),
            room_id: room_id.clone(),
            device_id: device.clone(),
            lk: lk.clone(),
            key_provider: key_provider.clone(),
            own_identity: own_identity.clone(),
            key_index: 0,
            key,
            known_members: HashSet::new(),
            audio,
            mic,
            camera: None,
            screen: None,
            tasks: Vec::new(),
        };

        // Incoming media keys. Plaintext (unencrypted) key messages are rejected.
        let kp = key_provider.clone();
        let room_for_keys = room_id.clone();
        let client_for_keys = client.clone();
        active.tasks.push(tokio::spawn(async move {
            let stream = client_for_keys
                .subscribe_to_custom_to_device_messages(vec![ToDeviceEventType::from(rtc::KEY_EVENT_TYPE)]);
            let mut stream = std::pin::pin!(stream);
            while let Some(message) = stream.next().await {
                let Some(info) = &message.encryption_info else {
                    tracing::warn!("rejected a plaintext call media key");
                    continue;
                };
                let Ok(Some(content)) = message.raw.get_field::<rtc::EncryptionKeysContent>("content") else {
                    continue;
                };
                if content.room_id != room_for_keys.as_str() {
                    continue;
                }
                let sender_device = info.sender_device.as_ref().map(|d| d.to_string());
                if sender_device.as_deref() != Some(content.member.claimed_device_id.as_str()) {
                    tracing::warn!("rejected a media key whose claimed device does not match the sender");
                    continue;
                }
                let Some(key) = rtc::decode_key(&content.keys.key) else { continue };
                let identity = ParticipantIdentity(rtc::livekit_identity(&info.sender, &content.member.claimed_device_id));
                kp.set_key(&identity, content.keys.index, key);
            }
        }));

        // Member tracking + key distribution / rotation.
        let me = self.clone();
        active.tasks.push(tokio::spawn(async move {
            loop {
                me.sync_members().await;
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        }));

        // LiveKit room events.
        let me = self.clone();
        active.tasks.push(tokio::spawn(async move {
            while let Some(event) = lk_events.recv().await {
                me.on_room_event(event).await;
            }
        }));

        *self.active.lock().await = Some(active);
        self.update(|s| {
            s.connecting = false;
            s.connected = true;
            s.e2ee = true;
            s.error = None;
        });
        self.refresh_participants().await;
        Ok(())
    }

    async fn sync_members(&self) {
        let mut guard = self.active.lock().await;
        let Some(active) = guard.as_mut() else { return };
        let Ok(room) = active.service.room(&active.room_id) else { return };
        let own_user = active.service.user_id();
        let members: HashSet<(OwnedUserId, OwnedDeviceId)> = rtc::call_members(&room)
            .await
            .into_iter()
            .filter(|(u, d)| !(Some(u) == own_user.as_ref() && *d == active.device_id))
            .collect();
        let joined: Vec<_> = members.difference(&active.known_members).cloned().collect();
        let left = active.known_members.difference(&members).count() > 0;

        if left {
            // Someone left: rotate so they cannot decrypt what follows.
            active.key_index = (active.key_index + 1) % 16;
            active.key = rtc::new_media_key();
            let all: Vec<_> = members.iter().cloned().collect();
            let client = active.service.client.clone();
            let room_id = active.room_id.clone();
            let device = active.device_id.to_string();
            let (idx, key) = (active.key_index, active.key.clone());
            let kp = active.key_provider.clone();
            let own = active.own_identity.clone();
            tokio::spawn(async move {
                if let Err(err) = rtc::send_key(&client, &room_id, &device, &all, idx, &key).await {
                    tracing::warn!("key rotation failed: {err}");
                }
                // Give the others a moment to install the new key.
                tokio::time::sleep(Duration::from_secs(5)).await;
                kp.set_key(&own, idx, key);
            });
        } else if !joined.is_empty() {
            let client = active.service.client.clone();
            let room_id = active.room_id.clone();
            let device = active.device_id.to_string();
            let (idx, key) = (active.key_index, active.key.clone());
            tokio::spawn(async move {
                if let Err(err) = rtc::send_key(&client, &room_id, &device, &joined, idx, &key).await {
                    tracing::warn!("sending media key failed: {err}");
                }
            });
        }
        active.known_members = members;
        drop(guard);
        self.refresh_participants().await;
    }

    async fn on_room_event(&self, event: RoomEvent) {
        match event {
            RoomEvent::TrackSubscribed { track, participant, .. } => {
                let identity = participant.identity().0.clone();
                match track {
                    RemoteTrack::Video(video) => {
                        let slot = capture::spawn_remote_video(video.rtc_track());
                        let is_screen = video.source() == TrackSource::Screenshare;
                        if let Ok(mut frames) = self.frames.lock() {
                            let entry = frames.entry(identity).or_default();
                            if is_screen {
                                entry.1 = Some(slot);
                            } else {
                                entry.0 = Some(slot);
                            }
                        }
                    }
                    RemoteTrack::Audio(audio) => {
                        if self.snapshot().deafened {
                            audio.disable();
                        }
                    }
                }
                self.refresh_participants().await;
            }
            RoomEvent::TrackUnsubscribed { track, participant, .. } => {
                if let RemoteTrack::Video(video) = track {
                    if let Ok(mut frames) = self.frames.lock() {
                        if let Some(entry) = frames.get_mut(&participant.identity().0) {
                            if video.source() == TrackSource::Screenshare {
                                entry.1 = None;
                            } else {
                                entry.0 = None;
                            }
                        }
                    }
                }
                self.refresh_participants().await;
            }
            RoomEvent::Disconnected { reason } => {
                self.teardown().await;
                let _ = self.events.try_send(CallEvent::Ended(Some(format!("切断されました: {reason:?}"))));
            }
            RoomEvent::ParticipantConnected(_)
            | RoomEvent::ParticipantDisconnected(_)
            | RoomEvent::ActiveSpeakersChanged { .. }
            | RoomEvent::TrackMuted { .. }
            | RoomEvent::TrackUnmuted { .. } => self.refresh_participants().await,
            _ => {}
        }
    }

    async fn refresh_participants(&self) {
        let guard = self.active.lock().await;
        let Some(active) = guard.as_ref() else { return };
        let lk = active.lk.clone();
        let service = active.service.clone();
        let room_id = active.room_id.clone();
        let local_identity = active.own_identity.0.clone();
        let mic_muted = active.mic.as_ref().map(|m| m.is_muted()).unwrap_or(true);
        drop(guard);

        let room = service.room(&room_id).ok();
        let name_of = |identity: &str| {
            let user = identity.rsplitn(2, ':').nth(1).unwrap_or(identity).to_owned();
            (UserId::parse(&user).ok(), user)
        };
        let frames = self.frames.lock().map(|f| f.clone()).unwrap_or_default();
        let mut views = Vec::new();

        let local = lk.local_participant();
        let (uid, fallback) = name_of(&local_identity);
        let mut local_name = fallback;
        if let (Some(room), Some(uid)) = (&room, &uid) {
            if let Ok(Some(m)) = room.get_member_no_sync(uid).await {
                local_name = m.name().to_owned();
            }
        }
        let local_frames = frames.get(&local_identity).cloned().unwrap_or_default();
        views.push(ParticipantView {
            identity: local_identity.clone(),
            user_id: uid,
            name: format!("{local_name}（自分）"),
            is_local: true,
            speaking: local.is_speaking(),
            audio_muted: mic_muted,
            video: local_frames.0,
            screen: local_frames.1,
        });

        for (identity, p) in lk.remote_participants() {
            let (uid, fallback) = name_of(&identity.0);
            let mut name = fallback;
            if let (Some(room), Some(uid)) = (&room, &uid) {
                if let Ok(Some(m)) = room.get_member_no_sync(uid).await {
                    name = m.name().to_owned();
                }
            }
            let audio_muted = p
                .track_publications()
                .values()
                .filter(|t| t.source() == TrackSource::Microphone)
                .all(|t| t.is_muted());
            let f = frames.get(&identity.0).cloned().unwrap_or_default();
            views.push(ParticipantView {
                identity: identity.0.clone(),
                user_id: uid,
                name,
                is_local: false,
                speaking: p.is_speaking(),
                audio_muted,
                video: f.0,
                screen: f.1,
            });
        }
        self.update(|s| s.participants = views);
    }

    pub async fn leave(&self) -> Result<()> {
        let active = self.active.lock().await.take();
        if let Some(active) = active {
            if let Ok(room) = active.service.room(&active.room_id) {
                if let Err(err) = rtc::send_leave(&room, &active.device_id).await {
                    tracing::warn!("could not send call leave: {err}");
                }
            }
            for t in &active.tasks {
                t.abort();
            }
            let _ = active.lk.close().await;
        }
        self.teardown().await;
        let _ = self.events.try_send(CallEvent::Ended(None));
        Ok(())
    }

    async fn teardown(&self) {
        if let Some(active) = self.active.lock().await.take() {
            for t in &active.tasks {
                t.abort();
            }
            let _ = active.lk.close().await;
        }
        if let Ok(mut f) = self.frames.lock() {
            f.clear();
        }
        self.update(|s| *s = CallSnapshot::default());
    }

    pub fn is_active(&self) -> bool {
        let s = self.snapshot();
        s.connected || s.connecting
    }

    pub async fn set_mic_muted(&self, muted: bool) {
        let guard = self.active.lock().await;
        if let Some(mic) = guard.as_ref().and_then(|a| a.mic.as_ref()) {
            if muted {
                mic.mute();
            } else {
                mic.unmute();
            }
        }
        drop(guard);
        self.update(|s| s.mic_muted = muted);
        self.refresh_participants().await;
    }

    pub async fn set_deafened(&self, deafened: bool) {
        let guard = self.active.lock().await;
        if let Some(active) = guard.as_ref() {
            for (_, p) in active.lk.remote_participants() {
                for publication in p.track_publications().values() {
                    if let Some(RemoteTrack::Audio(track)) = publication.track() {
                        if deafened {
                            track.disable();
                        } else {
                            track.enable();
                        }
                    }
                }
            }
        }
        drop(guard);
        self.update(|s| s.deafened = deafened);
    }

    pub async fn set_camera(&self, on: bool, camera_name: Option<String>) -> Result<()> {
        let mut guard = self.active.lock().await;
        let active = guard.as_mut().context("通話中ではありません")?;
        if on && active.camera.is_none() {
            let source = NativeVideoSource::new(VideoResolution { width: 1280, height: 720 }, false);
            let own = active.own_identity.0.clone();
            let preview = FrameSlot::default();
            let handle = capture::start_camera(camera_name, source.clone(), preview.clone())?;
            let track = LocalVideoTrack::create_video_track("camera", RtcVideoSource::Native(source));
            let mut publish = TrackPublishOptions::default();
            publish.source = TrackSource::Camera;
            active
                .lk
                .local_participant()
                .publish_track(LocalTrack::Video(track.clone()), publish)
                .await
                .map_err(|e| anyhow!("カメラを公開できません: {e}"))?;
            active.camera = Some((track, handle));
            if let Ok(mut f) = self.frames.lock() {
                f.entry(own).or_default().0 = Some(preview);
            }
        } else if !on {
            if let Some((track, handle)) = active.camera.take() {
                handle.stop();
                let _ = active.lk.local_participant().unpublish_track(&track.sid()).await;
            }
            if let Ok(mut f) = self.frames.lock() {
                if let Some(e) = f.get_mut(&active.own_identity.0) {
                    e.0 = None;
                }
            }
        }
        drop(guard);
        self.update(|s| s.camera_on = on);
        self.refresh_participants().await;
        Ok(())
    }

    pub async fn set_screen_share(&self, on: bool) -> Result<()> {
        let mut guard = self.active.lock().await;
        let active = guard.as_mut().context("通話中ではありません")?;
        if on && active.screen.is_none() {
            let source = NativeVideoSource::new(VideoResolution { width: 1920, height: 1080 }, true);
            let preview = FrameSlot::default();
            let handle = capture::start_screen(source.clone(), preview.clone())?;
            let track = LocalVideoTrack::create_video_track("screen", RtcVideoSource::Native(source));
            let mut publish = TrackPublishOptions::default();
            publish.source = TrackSource::Screenshare;
            active
                .lk
                .local_participant()
                .publish_track(LocalTrack::Video(track.clone()), publish)
                .await
                .map_err(|e| anyhow!("画面共有を開始できません: {e}"))?;
            active.screen = Some((track, handle));
            if let Ok(mut f) = self.frames.lock() {
                f.entry(active.own_identity.0.clone()).or_default().1 = Some(preview);
            }
        } else if !on {
            if let Some((track, handle)) = active.screen.take() {
                handle.stop();
                let _ = active.lk.local_participant().unpublish_track(&track.sid()).await;
            }
            if let Ok(mut f) = self.frames.lock() {
                if let Some(e) = f.get_mut(&active.own_identity.0) {
                    e.1 = None;
                }
            }
        }
        drop(guard);
        self.update(|s| s.screen_on = on);
        self.refresh_participants().await;
        Ok(())
    }

    /// Send a reaction emoji to the call room as a normal reaction-like message.
    pub async fn send_reaction(&self, emoji: String) -> Result<()> {
        let guard = self.active.lock().await;
        let active = guard.as_ref().context("通話中ではありません")?;
        let room = active.service.room(&active.room_id)?;
        let content = matrix_sdk::ruma::events::room::message::RoomMessageEventContent::text_plain(emoji);
        room.send(content).await?;
        Ok(())
    }
}

#[allow(unused)]
fn _assert_frame_type(_: VideoFrameRgba) {}

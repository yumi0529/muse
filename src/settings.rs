//! User preferences. Only non-secret values live here: tokens and keys go to
//! the OS credential store (see `secure_store`).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::paths;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeChoice {
    Dark,
    Light,
    #[default]
    System,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageLayout {
    #[default]
    Modern,
    Bubble,
    Irc,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl ImageSize {
    pub fn max_px(self) -> f32 {
        match self {
            ImageSize::Small => 200.0,
            ImageSize::Medium => 320.0,
            ImageSize::Large => 480.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomSort {
    #[default]
    Recent,
    Name,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    #[default]
    Japanese,
    English,
}

/// Actions that can be bound to a global (system-wide) hotkey.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GlobalAction {
    ToggleMute,
    ToggleDeafen,
    PushToTalk,
    PushToMute,
    ToggleCamera,
    ToggleScreenShare,
    JoinLeaveCall,
    ToggleWindow,
}

impl GlobalAction {
    pub const ALL: [GlobalAction; 8] = [
        GlobalAction::ToggleMute,
        GlobalAction::ToggleDeafen,
        GlobalAction::PushToTalk,
        GlobalAction::PushToMute,
        GlobalAction::ToggleCamera,
        GlobalAction::ToggleScreenShare,
        GlobalAction::JoinLeaveCall,
        GlobalAction::ToggleWindow,
    ];

    /// Hold-type actions look at key up/down state of a single registered key.
    pub fn is_hold(self) -> bool {
        matches!(self, GlobalAction::PushToTalk | GlobalAction::PushToMute)
    }

    /// Default bindings, written in `global-hotkey`'s accelerator syntax.
    pub fn default_binding(self) -> Option<&'static str> {
        match self {
            GlobalAction::ToggleMute => Some("ctrl+shift+KeyM"),
            GlobalAction::ToggleDeafen => Some("ctrl+shift+KeyD"),
            GlobalAction::PushToTalk => None,
            GlobalAction::PushToMute => None,
            GlobalAction::ToggleCamera => Some("ctrl+shift+KeyV"),
            GlobalAction::ToggleScreenShare => Some("ctrl+shift+KeyS"),
            GlobalAction::JoinLeaveCall => Some("ctrl+shift+KeyJ"),
            GlobalAction::ToggleWindow => Some("ctrl+shift+KeyH"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    // Account
    pub language: Language,

    // Appearance
    pub theme: ThemeChoice,
    pub font_size: f32,
    pub message_layout: MessageLayout,
    pub image_size: ImageSize,
    pub use_24h_clock: bool,

    // Notifications
    pub desktop_notifications: bool,
    pub notification_show_body: bool,
    pub notification_sound: bool,
    pub mentions_only: bool,

    // Preferences
    pub send_read_receipts: bool,
    pub send_typing: bool,
    pub ctrl_enter_to_send: bool,
    pub markdown: bool,
    pub emoji_suggestions: bool,
    pub link_previews: bool,
    pub autoplay_media: bool,
    pub show_join_leave: bool,
    pub show_read_receipts: bool,

    // Sidebar
    pub room_sort: RoomSort,
    pub room_previews: bool,
    pub unread_badges: bool,

    // Voice & video (device names, as reported by the platform)
    pub microphone: Option<String>,
    pub speaker: Option<String>,
    pub camera: Option<String>,
    pub noise_suppression: bool,
    pub echo_cancellation: bool,

    // Keyboard: global action -> accelerator string ("" = unbound)
    pub global_keybindings: Vec<(GlobalAction, String)>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: Language::default(),
            theme: ThemeChoice::System,
            font_size: 14.0,
            message_layout: MessageLayout::Modern,
            image_size: ImageSize::Medium,
            use_24h_clock: true,
            desktop_notifications: true,
            notification_show_body: true,
            notification_sound: true,
            mentions_only: false,
            send_read_receipts: true,
            send_typing: true,
            ctrl_enter_to_send: false,
            markdown: true,
            emoji_suggestions: true,
            link_previews: true,
            autoplay_media: true,
            show_join_leave: true,
            show_read_receipts: true,
            room_sort: RoomSort::Recent,
            room_previews: true,
            unread_badges: true,
            microphone: None,
            speaker: None,
            camera: None,
            noise_suppression: true,
            echo_cancellation: true,
            global_keybindings: default_global_keybindings(),
        }
    }
}

pub fn default_global_keybindings() -> Vec<(GlobalAction, String)> {
    GlobalAction::ALL
        .iter()
        .map(|a| (*a, a.default_binding().unwrap_or_default().to_string()))
        .collect()
}

impl Settings {
    fn path() -> PathBuf {
        paths::config_dir().join("settings.json")
    }

    pub fn load() -> Self {
        let path = Self::path();
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|err| {
                tracing::warn!("settings file is invalid, using defaults: {err}");
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match serde_json::to_string_pretty(self) {
            Ok(text) => {
                if let Err(err) = std::fs::write(&path, text) {
                    tracing::warn!("could not save settings: {err}");
                }
            }
            Err(err) => tracing::warn!("could not serialise settings: {err}"),
        }
    }

    pub fn binding_for(&self, action: GlobalAction) -> String {
        self.global_keybindings
            .iter()
            .find(|(a, _)| *a == action)
            .map(|(_, b)| b.clone())
            .unwrap_or_default()
    }

    pub fn set_binding(&mut self, action: GlobalAction, binding: String) {
        if let Some(entry) = self.global_keybindings.iter_mut().find(|(a, _)| *a == action) {
            entry.1 = binding;
        } else {
            self.global_keybindings.push((action, binding));
        }
    }
}

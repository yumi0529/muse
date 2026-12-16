//! System-wide hotkeys (work without window focus).
//!
//! Only the OS hotkey registration API is used (`RegisterHotKey` on Windows,
//! Carbon hotkeys on macOS, `XGrabKey` on X11): the app receives exactly the
//! combinations it registered and never observes other keystrokes. For
//! push-to-talk / push-to-mute the single registered key's down/up state is
//! read; nothing is recorded, stored or sent.

use std::collections::HashMap;
use std::str::FromStr as _;

use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};

use crate::settings::{GlobalAction, Settings};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyEvent {
    Triggered(GlobalAction),
    HoldStart(GlobalAction),
    HoldEnd(GlobalAction),
}

pub struct Hotkeys {
    manager: Option<GlobalHotKeyManager>,
    registered: HashMap<u32, (GlobalAction, HotKey)>,
}

#[derive(Clone, Debug)]
pub struct BindingProblem {
    pub action: GlobalAction,
    pub message: String,
}

impl Hotkeys {
    /// Must be created on the main (UI) thread: the OS delivers hotkey
    /// messages to the thread that registered them and GPUI pumps that loop.
    pub fn new(events: async_channel::Sender<HotkeyEvent>) -> Self {
        let manager = match GlobalHotKeyManager::new() {
            Ok(m) => Some(m),
            Err(err) => {
                tracing::warn!("global hotkeys unavailable: {err}");
                None
            }
        };
        let this = Self { manager, registered: HashMap::new() };
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            let action = ACTIONS.lock().ok().and_then(|m| m.get(&event.id).copied());
            let Some(action) = action else { return };
            let ev = match (action.is_hold(), event.state) {
                (true, HotKeyState::Pressed) => HotkeyEvent::HoldStart(action),
                (true, HotKeyState::Released) => HotkeyEvent::HoldEnd(action),
                (false, HotKeyState::Pressed) => HotkeyEvent::Triggered(action),
                (false, HotKeyState::Released) => return,
            };
            let _ = events.try_send(ev);
        }));
        this
    }

    /// (Re)register all bindings from settings. Returns problems such as
    /// duplicates or combinations already taken by another application.
    pub fn apply(&mut self, settings: &Settings) -> Vec<BindingProblem> {
        let mut problems = Vec::new();
        let Some(manager) = &self.manager else {
            return vec![BindingProblem {
                action: GlobalAction::ToggleMute,
                message: "この環境ではグローバルキーバインドを利用できません".into(),
            }];
        };
        for (_, (_, hk)) in self.registered.drain() {
            let _ = manager.unregister(hk);
        }
        let mut seen: HashMap<u32, GlobalAction> = HashMap::new();
        let mut actions = HashMap::new();
        for (action, binding) in &settings.global_keybindings {
            if binding.trim().is_empty() {
                continue;
            }
            let hotkey = match HotKey::from_str(binding) {
                Ok(h) => h,
                Err(err) => {
                    problems.push(BindingProblem { action: *action, message: format!("キーの形式が正しくありません: {err}") });
                    continue;
                }
            };
            if let Some(other) = seen.get(&hotkey.id()) {
                problems.push(BindingProblem {
                    action: *action,
                    message: format!("{} と同じキーです", action_label(*other)),
                });
                continue;
            }
            match manager.register(hotkey) {
                Ok(()) => {
                    seen.insert(hotkey.id(), *action);
                    actions.insert(hotkey.id(), *action);
                    self.registered.insert(hotkey.id(), (*action, hotkey));
                }
                Err(err) => problems.push(BindingProblem {
                    action: *action,
                    message: format!("他のアプリが使用中か登録できません: {err}"),
                }),
            }
        }
        if let Ok(mut m) = ACTIONS.lock() {
            *m = actions;
        }
        problems
    }
}

static ACTIONS: std::sync::LazyLock<std::sync::Mutex<HashMap<u32, GlobalAction>>> =
    std::sync::LazyLock::new(Default::default);

pub fn action_label(action: GlobalAction) -> &'static str {
    match action {
        GlobalAction::ToggleMute => "マイクミュート切り替え",
        GlobalAction::ToggleDeafen => "スピーカーミュート切り替え",
        GlobalAction::PushToTalk => "プッシュトゥトーク",
        GlobalAction::PushToMute => "プッシュトゥミュート",
        GlobalAction::ToggleCamera => "カメラ切り替え",
        GlobalAction::ToggleScreenShare => "画面共有切り替え",
        GlobalAction::JoinLeaveCall => "通話参加／退出",
        GlobalAction::ToggleWindow => "ウィンドウ表示／非表示",
    }
}

/// Convert a GPUI keystroke (e.g. "ctrl-shift-m") to the accelerator syntax
/// used by `global-hotkey` (e.g. "ctrl+shift+KeyM").
pub fn keystroke_to_accelerator(modifiers: &[&str], key: &str) -> Option<String> {
    let code = match key {
        k if k.len() == 1 && k.chars().all(|c| c.is_ascii_alphabetic()) => format!("Key{}", k.to_ascii_uppercase()),
        k if k.len() == 1 && k.chars().all(|c| c.is_ascii_digit()) => format!("Digit{k}"),
        k if k.starts_with('f') && k[1..].parse::<u8>().is_ok() => k.to_ascii_uppercase(),
        "space" => "Space".into(),
        "pause" => "Pause".into(),
        "insert" => "Insert".into(),
        "home" => "Home".into(),
        "end" => "End".into(),
        "pageup" => "PageUp".into(),
        "pagedown" => "PageDown".into(),
        "`" => "Backquote".into(),
        _ => return None,
    };
    let mut parts: Vec<String> = modifiers.iter().map(|m| m.to_string()).collect();
    parts.push(code);
    Some(parts.join("+"))
}

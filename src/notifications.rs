//! OS desktop notifications. No message content is logged.

use crate::matrix::types::NotificationInfo;
use crate::settings::Settings;

pub fn should_notify(settings: &Settings, info: &NotificationInfo, window_focused_on_room: bool) -> bool {
    if !settings.desktop_notifications || window_focused_on_room {
        return false;
    }
    if settings.mentions_only && !info.is_mention {
        return false;
    }
    true
}

pub fn show(settings: &Settings, info: &NotificationInfo) {
    let summary = if info.room_name == info.sender {
        info.sender.clone()
    } else {
        format!("{} — {}", info.sender, info.room_name)
    };
    let body = if settings.notification_show_body {
        info.body.chars().take(200).collect::<String>()
    } else {
        "新しいメッセージ".to_owned()
    };
    let mut n = notify_rust::Notification::new();
    n.summary(&summary).body(&body).appname("Muse");
    #[cfg(not(target_os = "windows"))]
    if settings.notification_sound {
        n.sound_name("message-new-instant");
    }
    #[cfg(target_os = "windows")]
    {
        if !settings.notification_sound {
            n.sound_name("");
        }
    }
    std::thread::spawn(move || {
        if let Err(err) = n.show() {
            tracing::debug!("notification failed: {err}");
        }
    });
}

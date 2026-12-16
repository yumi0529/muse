pub mod app;
pub mod call_view;
pub mod i18n;
pub mod login;
pub mod main_view;
pub mod media_cache;
pub mod settings_view;
pub mod timeline_view;
pub mod widgets;

use std::sync::Arc;

use gpui::{App, AppContext as _, Entity, Global, Image};
use matrix_sdk::ruma::OwnedMxcUri;

use crate::call::CallManager;
use crate::matrix::MatrixService;
use crate::settings::Settings;

/// Process-wide application state, available to every view.
pub struct AppState {
    pub settings: Settings,
    pub service: Option<MatrixService>,
    pub call: CallManager,
    pub media: Entity<media_cache::MediaCache>,
}

/// Run a backend operation on the tokio runtime; on success call `done` on
/// the view, on failure show an error toast.
pub fn spawn_op<V, T, F>(
    window: &gpui::Window,
    cx: &mut gpui::Context<V>,
    fut: F,
    done: impl FnOnce(&mut V, T, &mut gpui::Window, &mut gpui::Context<V>) + 'static,
) where
    V: 'static,
    T: Send + 'static,
    F: std::future::Future<Output = anyhow::Result<T>> + Send + 'static,
{
    use gpui_component::WindowExt as _;
    cx.spawn_in(window, async move |this, cx| {
        let result = crate::runtime::run(fut).await;
        let _ = this.update_in(cx, |this, window, cx| match result {
            Ok(value) => done(this, value, window, cx),
            Err(err) => {
                window.push_notification(gpui_component::notification::Notification::error(format!("{err:#}")), cx)
            }
        });
    })
    .detach();
}

/// Avatar image if already cached; starts a download otherwise.
pub fn avatar_image(mxc: Option<&OwnedMxcUri>, cx: &mut App) -> Option<Arc<Image>> {
    let mxc = mxc?;
    let media = state(cx).media.clone();
    media.update(cx, |m, cx| m.avatar(mxc, cx))
}

impl Global for AppState {}

pub fn state(cx: &App) -> &AppState {
    cx.global::<AppState>()
}

pub fn settings(cx: &App) -> &Settings {
    &cx.global::<AppState>().settings
}

pub fn service(cx: &App) -> Option<MatrixService> {
    cx.global::<AppState>().service.clone()
}

pub fn update_settings(cx: &mut App, f: impl FnOnce(&mut Settings)) {
    let state = cx.global_mut::<AppState>();
    f(&mut state.settings);
    state.settings.save();
    i18n::set_language(state.settings.language);
    cx.refresh_windows();
}

//! Root view: switches between loading, login and the main client, and
//! pumps events from the network side, the call engine and global hotkeys.

use gpui::{
    App, AppContext as _, Bounds, Context, Entity, IntoElement, ParentElement, Render, Styled, Subscription,
    TaskExt as _, Window, WindowBounds, WindowOptions, div, px, size,
};
use gpui_component::{ActiveTheme as _, Root, Theme, ThemeMode};

use super::{AppState, i18n::t, login::{LoginEvent, LoginView}, main_view::MainView, media_cache::MediaCache};
use crate::call::{CallEvent, CallManager};
use crate::hotkeys::{HotkeyEvent, Hotkeys};
use crate::matrix::{MatrixService, types::MatrixEvent};
use crate::runtime;
use crate::settings::{Settings, ThemeChoice};

pub fn open_main_window(settings: Settings, cx: &mut App) {
    let (call_tx, call_rx) = async_channel::unbounded::<CallEvent>();
    super::main_view::bind_keys(cx);
    let media = cx.new(|_| MediaCache::default());
    cx.set_global(AppState { settings, service: None, call: CallManager::new(call_tx), media });

    let bounds = Bounds::centered(None, size(px(1280.), px(820.)), cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            app_id: Some("org.muse.Muse".into()),
            window_min_size: Some(size(px(720.), px(480.))),
            ..Default::default()
        },
        move |window, cx| {
            window.set_window_title("Muse");
            let view = cx.new(|cx| MuseApp::new(call_rx, window, cx));
            cx.new(|cx| Root::new(view, window, cx))
        },
    )
    .detach_and_log_err(cx);
    cx.activate(true);
}

pub fn apply_theme(window: &mut Window, cx: &mut App) {
    let settings = super::settings(cx).clone();
    match settings.theme {
        ThemeChoice::Dark => Theme::change(ThemeMode::Dark, Some(window), cx),
        ThemeChoice::Light => Theme::change(ThemeMode::Light, Some(window), cx),
        ThemeChoice::System => Theme::sync_system_appearance(Some(window), cx),
    }
    let theme = Theme::global_mut(cx);
    theme.font_size = px(settings.font_size);
    if let Some(family) = linux_ui_font(cx) {
        Theme::global_mut(cx).font_family = family;
    }
    window.refresh();
}

/// On Linux `.SystemUIFont` maps to a family most desktops do not ship, and the
/// fallback it lands on has no bold face, so `<b>`/`<strong>` render as regular.
/// Name an installed sans-serif family instead. Other platforms keep the system font.
fn linux_ui_font(cx: &App) -> Option<gpui::SharedString> {
    if !cfg!(any(target_os = "linux", target_os = "freebsd")) {
        return None;
    }
    let installed = cx.text_system().all_font_names();
    const CANDIDATES: &[&str] = &[
        "Noto Sans", "Noto Sans CJK JP", "Cantarell", "Ubuntu", "Inter", "Open Sans",
        "DejaVu Sans", "Liberation Sans", "FreeSans",
    ];
    CANDIDATES
        .iter()
        .find(|c| installed.iter().any(|f| f == *c))
        .map(|c| gpui::SharedString::from(*c))
}

enum Screen {
    Loading,
    Login(Entity<LoginView>, Subscription),
    Main(Entity<MainView>),
}

pub struct MuseApp {
    screen: Screen,
    events_tx: async_channel::Sender<MatrixEvent>,
    hotkeys: Hotkeys,
    _appearance: Subscription,
}

impl MuseApp {
    fn new(call_rx: async_channel::Receiver<CallEvent>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        apply_theme(window, cx);
        let appearance = cx.observe_window_appearance(window, |_, window, cx| {
            if super::settings(cx).theme == ThemeChoice::System {
                apply_theme(window, cx);
            }
        });

        let (events_tx, events_rx) = async_channel::unbounded::<MatrixEvent>();
        let (hk_tx, hk_rx) = async_channel::unbounded::<HotkeyEvent>();
        let mut hotkeys = Hotkeys::new(hk_tx);
        let problems = hotkeys.apply(super::settings(cx));
        for p in problems {
            tracing::warn!("global hotkey {:?}: {}", p.action, p.message);
        }

        // Matrix events.
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = events_rx.recv().await {
                if this.update_in(cx, |this, window, cx| this.on_matrix_event(event, window, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        // Call engine events.
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = call_rx.recv().await {
                if this.update_in(cx, |this, window, cx| this.on_call_event(event, window, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        // Global hotkeys.
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = hk_rx.recv().await {
                if this.update_in(cx, |this, window, cx| this.on_hotkey(event, window, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        // Leave an active call before the window goes away so others do not
        // keep seeing a stale call membership.
        window.on_window_should_close(cx, |_, cx| {
            let call = super::state(cx).call.clone();
            if call.is_active() {
                let _ = std::thread::spawn(move || {
                    runtime::handle().block_on(async move {
                        let _ = tokio::time::timeout(std::time::Duration::from_secs(3), call.leave()).await;
                    })
                })
                .join();
            }
            true
        });

        // Try to restore a saved session from the OS credential store.
        let tx = events_tx.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = runtime::run(async move { MatrixService::restore(tx).await }).await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(Some(service)) => this.enter_main(service, window, cx),
                Ok(None) => this.show_login(None, window, cx),
                Err(err) => this.show_login(Some(format!("{err:#}")), window, cx),
            });
        })
        .detach();

        Self { screen: Screen::Loading, events_tx, hotkeys, _appearance: appearance }
    }

    pub fn reapply_hotkeys(&mut self, cx: &App) -> Vec<crate::hotkeys::BindingProblem> {
        self.hotkeys.apply(super::settings(cx))
    }

    fn show_login(&mut self, notice: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        cx.global_mut::<AppState>().service = None;
        let tx = self.events_tx.clone();
        let view = cx.new(|cx| LoginView::new(tx, notice, window, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, event: &LoginEvent, window, cx| match event {
            LoginEvent::LoggedIn(service) => this.enter_main(service.clone(), window, cx),
        });
        self.screen = Screen::Login(view, sub);
        cx.notify();
    }

    fn enter_main(&mut self, service: MatrixService, window: &mut Window, cx: &mut Context<Self>) {
        cx.global_mut::<AppState>().service = Some(service.clone());
        let svc = service.clone();
        runtime::spawn(async move {
            if let Err(err) = svc.start().await {
                tracing::warn!("sync could not start: {err}");
            }
        });
        let app = cx.entity().downgrade();
        let view = cx.new(|cx| MainView::new(app, window, cx));
        self.screen = Screen::Main(view);
        cx.notify();
    }

    pub fn logout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let call = super::state(cx).call.clone();
        let service = super::service(cx);
        super::state(cx).media.clone().update(cx, |m, _| m.clear());
        cx.spawn_in(window, async move |this, cx| {
            let _ = runtime::run(async move {
                let _ = call.leave().await;
                if let Some(service) = service {
                    service.logout().await?;
                }
                Ok(())
            })
            .await;
            let _ = this.update_in(cx, |this, window, cx| this.show_login(None, window, cx));
        })
        .detach();
    }

    fn on_matrix_event(&mut self, event: MatrixEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let MatrixEvent::SessionInvalidated(reason) = &event {
            let reason = reason.clone();
            let service = super::service(cx);
            cx.spawn_in(window, async move |this, cx| {
                if let Some(service) = service {
                    let _ = runtime::run(async move { service.forget_local().await }).await;
                }
                let _ = this.update_in(cx, |this, window, cx| {
                    this.show_login(Some(format!("{}: {reason}", t("セッションが無効になりました", "Session ended"))), window, cx)
                });
            })
            .detach();
            return;
        }
        if let Screen::Main(view) = &self.screen {
            view.update(cx, |view, cx| view.on_matrix_event(event, window, cx));
        }
    }

    fn on_call_event(&mut self, event: CallEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Screen::Main(view) = &self.screen {
            view.update(cx, |view, cx| view.on_call_event(event, window, cx));
        }
    }

    fn on_hotkey(&mut self, event: HotkeyEvent, window: &mut Window, cx: &mut Context<Self>) {
        use crate::settings::GlobalAction;
        if let HotkeyEvent::Triggered(GlobalAction::ToggleWindow) = event {
            if window.is_window_active() {
                window.minimize_window();
            } else {
                window.activate_window();
            }
            return;
        }
        if let Screen::Main(view) = &self.screen {
            view.update(cx, |view, cx| view.on_hotkey(event, window, cx));
        }
    }
}

impl Render for MuseApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &self.screen {
            Screen::Loading => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(cx.theme().background)
                .text_color(cx.theme().muted_foreground)
                .child(t("読み込み中…", "Loading…"))
                .into_any_element(),
            Screen::Login(view, _) => view.clone().into_any_element(),
            Screen::Main(view) => view.clone().into_any_element(),
        };
        div()
            .size_full()
            .font_family(cx.theme().font_family.clone())
            .text_size(cx.theme().font_size)
            .child(body)
    }
}

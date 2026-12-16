#![cfg_attr(all(not(debug_assertions), target_os = "windows"), windows_subsystem = "windows")]

mod call;
mod hotkeys;
mod matrix;
mod notifications;
mod paths;
mod runtime;
mod secure_store;
mod settings;
mod ui;

fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    // Our own code never logs tokens, keys, message bodies or call keys.
    // Third-party crates are kept at `warn` so their debug output (which may
    // include request details) is never enabled by default.
    let filter = EnvFilter::try_from_env("MUSE_LOG").unwrap_or_else(|_| EnvFilter::new("warn,muse=info"));
    tracing_subscriber::fmt().with_env_filter(filter).with_target(false).init();
}

fn main() {
    init_tracing();
    runtime::init();
    let settings = settings::Settings::load();
    ui::i18n::set_language(settings.language);

    gpui_platform::application()
        .with_assets(gpui_kit_assets::AllAssets)
        .run(move |cx| {
            gpui_component::init(cx);
            ui::app::open_main_window(settings, cx);
        });
}

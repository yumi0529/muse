//! Login screen: homeserver (blank by default), username, password.
//! No registration. The password is handed to the SDK once and dropped.

use gpui::{App, Context, Entity, EventEmitter, IntoElement, ParentElement, Render, Styled, Window, div, prelude::*, px};
use gpui_component::{
    ActiveTheme as _, Disableable as _,
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
};
use zeroize::Zeroizing;

use super::i18n::t;
use crate::matrix::{EventSender, MatrixService};
use crate::runtime;

pub enum LoginEvent {
    LoggedIn(MatrixService),
}

pub struct LoginView {
    server: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    busy: bool,
    error: Option<String>,
    events: EventSender,
}

impl EventEmitter<LoginEvent> for LoginView {}

impl LoginView {
    pub fn new(events: EventSender, notice: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let server = cx.new(|cx| InputState::new(window, cx).placeholder("example.org"));
        let username = cx.new(|cx| InputState::new(window, cx).placeholder(t("ユーザー名", "Username")));
        let password = cx.new(|cx| InputState::new(window, cx).placeholder(t("パスワード", "Password")).masked(true));
        for input in [&server, &username, &password] {
            cx.subscribe_in(input, window, |this, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.submit(window, cx);
                }
            })
            .detach();
        }
        Self { server, username, password, busy: false, error: notice, events }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let server = self.server.read(cx).value().to_string();
        let username = self.username.read(cx).value().to_string();
        let password = Zeroizing::new(self.password.read(cx).value().to_string());
        // Clear the field right away so the password does not linger in the UI.
        self.password.update(cx, |p, cx| p.set_value("", window, cx));
        self.busy = true;
        self.error = None;
        cx.notify();
        let events = self.events.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime::run(async move { MatrixService::login(server, username, password, events).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(service) => cx.emit(LoginEvent::LoggedIn(service)),
                    Err(err) => this.error = Some(format!("{err:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn field(label: &'static str, input: &Entity<InputState>, cx: &App) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_sm().text_color(cx.theme().muted_foreground).child(label))
        .child(Input::new(input))
}

impl Render for LoginView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                div()
                    .w(px(380.))
                    .flex()
                    .flex_col()
                    .gap_4()
                    .p_8()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_2()
                            .child(super::widgets::icon("message-circle").size(px(40.)).text_color(theme.primary))
                            .child(div().text_2xl().font_weight(gpui::FontWeight::BOLD).child("Muse"))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child(t("Matrix アカウントでサインイン", "Sign in with your Matrix account")),
                            ),
                    )
                    .child(field(t("ホームサーバー", "Homeserver"), &self.server, cx))
                    .child(field(t("ユーザー名", "Username"), &self.username, cx))
                    .child(field(t("パスワード", "Password"), &self.password, cx))
                    .when_some(self.error.clone(), |d, err| {
                        d.child(div().text_sm().text_color(cx.theme().danger).child(err))
                    })
                    .child(
                        Button::new("login")
                            .primary()
                            .w_full()
                            .label(t("サインイン", "Sign in"))
                            .loading(self.busy)
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

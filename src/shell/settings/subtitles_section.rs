//! Settings → Playback → Subtitles: the OpenSubtitles API key the player's
//! "Find subtitles…" searches and downloads with, and optionally an
//! OpenSubtitles account, which gets more downloads a day than the key
//! alone. Both are checked with OpenSubtitles before they're kept (the key
//! and password in the system's credential store). Saved, the section says
//! so and how many downloads a day there are; otherwise it's a form.

use std::time::Instant;

use gpui::{
    AnyElement, AppContext as _, Context, Entity, Focusable, SharedString, Window, div, prelude::*,
    px, rgb,
};

use super::Settings;
use crate::motion::APPEAR;
use crate::opensubtitles::{Account, Client, Quota};
use crate::shell::{ERROR, MUTED, subtitle_account, widgets};
use crate::ui::text_input::TextInput;

/// What's saved: the key, and who's signed in with it, if anyone.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Saved {
    pub(super) username: Option<String>,
    quota: Option<Quota>,
}

impl Saved {
    pub(super) fn new(username: Option<String>) -> Self {
        Self {
            username,
            quota: None,
        }
    }
}

/// The OpenSubtitles form and what's saved.
pub(super) struct SubtitleSignIn {
    key: Entity<TextInput>,
    user: Entity<TextInput>,
    password: Entity<TextInput>,
    saved: Option<Saved>,
    /// What was saved before the last change, while it fades.
    was: Option<Saved>,
    /// When something was saved or removed.
    changed: Option<Instant>,
    /// Counts the saves and removals, to key their fades.
    changes: u64,
    busy: bool,
    error: Option<SharedString>,
}

/// What's said about what's saved.
fn saved_text(saved: &Saved) -> String {
    let allowed = saved.quota.as_ref().and_then(|q| q.allowed);
    match (&saved.username, allowed) {
        (Some(user), Some(1)) => format!("API key saved. Signed in as {user}: 1 download a day."),
        (Some(user), Some(n)) => {
            format!("API key saved. Signed in as {user}: {n} downloads a day.")
        }
        (Some(user), None) => format!("API key saved. Signed in as {user}."),
        (None, _) => {
            "API key saved. Without an account OpenSubtitles allows 5 downloads a day.".to_string()
        }
    }
}

/// Why the form can't be saved yet, if so. The account is optional, but
/// it takes both its name and its password.
fn missing(key: &str, user: &str, password: &str) -> Option<&'static str> {
    if key.trim().is_empty() {
        Some("Enter the API key.")
    } else if user.trim().is_empty() && !password.is_empty() {
        Some("Enter your OpenSubtitles username too.")
    } else if !user.trim().is_empty() && password.is_empty() {
        Some("Enter your password too.")
    } else {
        None
    }
}

impl SubtitleSignIn {
    pub(super) fn new(saved: Option<Saved>, cx: &mut Context<Settings>) -> Self {
        Self {
            key: cx.new(|cx| TextInput::new("API key", true, cx)),
            user: cx.new(|cx| TextInput::new("Username", false, cx)),
            password: cx.new(|cx| TextInput::new("Password", true, cx)),
            saved,
            was: None,
            changed: None,
            changes: 0,
            busy: false,
            error: None,
        }
    }

    /// The form's fields in Tab order.
    fn fields(&self) -> [&Entity<TextInput>; 3] {
        [&self.key, &self.user, &self.password]
    }

    /// Whether one of the form's fields has the keyboard.
    pub(super) fn is_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.saved.is_none()
            && self
                .fields()
                .iter()
                .any(|field| field.focus_handle(cx).is_focused(window))
    }
}

impl Settings {
    /// Tab: the next field of the OpenSubtitles form.
    pub(super) fn next_subtitle_field(&self, window: &mut Window, cx: &Context<Self>) {
        let fields = self.subtitles.fields();
        let at = fields
            .iter()
            .position(|field| field.focus_handle(cx).is_focused(window))
            .unwrap_or(fields.len() - 1);
        let next = fields[(at + 1) % fields.len()];
        window.focus(&next.focus_handle(cx));
    }

    /// "Save": checks the key (and the account, if one was typed) with
    /// OpenSubtitles, then keeps them.
    pub(super) fn save_subtitle_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.subtitles.busy {
            return;
        }
        let api_key = self.subtitles.key.read(cx).text().trim().to_string();
        let username = self.subtitles.user.read(cx).text().trim().to_string();
        let password = self.subtitles.password.read(cx).text();
        if let Some(missing) = missing(&api_key, &username, &password) {
            self.subtitles.error = Some(missing.into());
            cx.notify();
            return;
        }
        let account = (!username.is_empty()).then(|| Account {
            api_key: api_key.clone(),
            username,
            password,
        });
        self.subtitles.busy = true;
        self.subtitles.error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let checked = cx
                .background_executor()
                .spawn({
                    let account = account.clone();
                    let api_key = api_key.clone();
                    async move {
                        let client = Client::new(&api_key);
                        let quota = match &account {
                            Some(account) => {
                                Some(client.sign_in(&account.username, &account.password)?)
                            }
                            None => {
                                client.check_key()?;
                                None
                            }
                        };
                        anyhow::Ok(quota)
                    }
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.subtitle_key_saved(api_key, account, checked, window, cx)
            })
            .ok();
        })
        .detach();
    }

    fn subtitle_key_saved(
        &mut self,
        api_key: String,
        account: Option<Account>,
        checked: anyhow::Result<Option<Quota>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.subtitles.busy = false;
        let quota = match checked.and_then(|quota| {
            subtitle_account::save(&self.profile, &api_key, account.as_ref())?;
            Ok(quota)
        }) {
            Ok(quota) => quota,
            Err(e) => {
                eprintln!("[subtitles] saving: {e:#}");
                self.subtitles.error = Some(e.to_string().into());
                cx.notify();
                return;
            }
        };
        for field in self.subtitles.fields() {
            field.update(cx, |input, cx| input.set_text("", cx));
        }
        self.subtitles.was = None;
        self.subtitles.saved = Some(Saved {
            username: account.map(|account| account.username),
            quota,
        });
        self.subtitles.changed = Some(Instant::now());
        self.subtitles.changes += 1;
        window.focus(&self.page_focus);
        cx.notify();
    }

    /// "Remove": forgets the key and the account.
    fn remove_subtitle_key(&mut self, cx: &mut Context<Self>) {
        subtitle_account::forget(&self.profile);
        self.subtitles.was = self.subtitles.saved.take();
        self.subtitles.changed = Some(Instant::now());
        self.subtitles.changes += 1;
        self.subtitles.error = None;
        cx.notify();
    }

    /// Settings → Playback → Subtitles.
    pub(super) fn subtitles_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let form = &self.subtitles;
        let fading = form.changed.filter(|at| at.elapsed() < APPEAR.time());
        let saved = form.saved.as_ref().map(|saved| self.saved_line(saved, cx));
        // What was there before the change, fading out as the rest comes.
        let leaving = fading.and_then(|at| match &form.saved {
            Some(_) => Some(self.motion.fading_out(Some(at), self.subtitle_form(cx))),
            None => form.was.as_ref().map(|was| {
                let line = div()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child(saved_text(was));
                self.motion.fading_out(Some(at), line)
            }),
        });
        let staying = match saved {
            Some(line) => line,
            None => self.subtitle_form(cx).into_any_element(),
        };
        let generation = form.changes;
        let key = if form.saved.is_some() {
            "saved"
        } else {
            "form"
        };
        let body = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(self.motion.arriving(
                format!("opensubtitles-{key}-{generation}"),
                div().child(staying),
            ))
            .children(leaving);
        self.motion
            .resizing("opensubtitles", body.into_any_element())
    }

    fn saved_line(&self, saved: &Saved, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap_4()
            .child(div().flex_1().text_sm().child(saved_text(saved)))
            .child(widgets::button(
                "opensubtitles-remove",
                "Remove",
                cx,
                |this: &mut Self, _, cx| this.remove_subtitle_key(cx),
            ))
            .into_any_element()
    }

    fn subtitle_form(&self, cx: &mut Context<Self>) -> gpui::Div {
        let form = &self.subtitles;
        let fields = div()
            .flex()
            .flex_col()
            .gap_4()
            .max_w(px(440.0))
            .child(widgets::field("API key", &form.key))
            .child(widgets::field("Username (optional)", &form.user))
            .child(widgets::field("Password (optional)", &form.password));
        let label = if form.busy { "Saving…" } else { "Save" };
        let error = form.error.clone().unwrap_or_default();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(div().text_sm().text_color(rgb(MUTED)).child(
                "Finds subtitles on OpenSubtitles.com while a video plays (the Subtitles \
                 button, then Find subtitles…). The API key is on your OpenSubtitles account's \
                 API consumers page. With the key alone OpenSubtitles allows 5 downloads a \
                 day; add your username and password for your account's allowance.",
            ))
            .child(fields)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(widgets::button_with(
                        "opensubtitles-save",
                        self.motion
                            .changing_text("opensubtitles-save", label, |label| div().child(label)),
                        cx,
                        |this: &mut Self, window, cx| this.save_subtitle_key(window, cx),
                    ))
                    .child(
                        self.motion
                            .changing_text("opensubtitles-error", error, |error| {
                                div().text_sm().text_color(rgb(ERROR)).child(error)
                            }),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_says_what_is_saved_and_how_many_downloads() {
        let signed = Saved {
            username: Some("vlad".into()),
            quota: Some(Quota {
                allowed: Some(20),
                remaining: Some(20),
            }),
        };
        assert_eq!(
            saved_text(&signed),
            "API key saved. Signed in as vlad: 20 downloads a day."
        );
        assert_eq!(
            saved_text(&Saved::new(Some("vlad".into()))),
            "API key saved. Signed in as vlad."
        );
        assert_eq!(
            saved_text(&Saved::new(None)),
            "API key saved. Without an account OpenSubtitles allows 5 downloads a day."
        );
    }

    #[test]
    fn the_form_says_what_is_missing() {
        assert_eq!(missing("", "u", "p"), Some("Enter the API key."));
        assert_eq!(missing("k", "", ""), None);
        assert_eq!(missing("k", "u", "p"), None);
        assert_eq!(
            missing("k", " ", "p"),
            Some("Enter your OpenSubtitles username too.")
        );
        assert_eq!(missing("k", "u", ""), Some("Enter your password too."));
    }
}

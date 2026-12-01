//! Exporting to an IMAP mailbox: the form for the mailbox, the saved
//! destinations, the plan, and running it.
//!
//! The mailbox need not be an account of the archive and does not become
//! one. A destination the user asks to keep is a profile in the app's
//! settings; its password goes to the system's credential store.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::StreamExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IndexPath};
use gpui_kit::{
    AppContext as _, Context, Div, Entity, FontWeight, ParentElement as _, SharedString,
    Styled as _, Subscription, Window, div, px,
};
use imapbro_core::ContentHash;
use imapbro_core::archive::Security;

use super::{Busy, TransferView};
use crate::dialog;
use crate::discover;
use crate::driver::{self, Spot as _};
use crate::i18n::t;
use crate::jobs::{self, Mailbox, MailboxRow, MailboxStep, TransferSummary};
use crate::readable_size;
use crate::settings::{ExportProfile, Settings};

type Names = Vec<SharedString>;

/// What the form for a mailbox holds.
pub(super) struct MailboxForm {
    profiles: Vec<ExportProfile>,
    /// The saved destination the form was filled from, by its place in
    /// `profiles`.
    chosen: Option<usize>,
    picker: Entity<SelectState<Names>>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    into: Entity<InputState>,
    /// The name a kept destination goes by.
    name: Entity<InputState>,
    security: Security,
    remember: bool,
    /// A certificate the server showed that cannot be verified.
    untrusted: Option<ContentHash>,
    /// The certificate the user chose to trust for this server.
    pin: Option<ContentHash>,
    pub(super) plan: Option<Vec<MailboxRow>>,
    pub(super) status: Option<SharedString>,
    pub(super) note: Option<SharedString>,
    pub(super) outcome: Option<Result<TransferSummary, SharedString>>,
    /// Set to stop the export that is running.
    cancel: Arc<AtomicBool>,
    /// The job that is running sends mail, and so can be stopped; a job
    /// that only plans cannot.
    sending: bool,
    _subscriptions: Vec<Subscription>,
}

/// A SHA-256 as it is written in the settings, back as a fingerprint.
fn fingerprint(hex: &str) -> Option<ContentHash> {
    let digits = hex.as_bytes();
    if digits.len() != 64 {
        return None;
    }
    let mut bytes = [0u8; 32];
    for (byte, pair) in bytes.iter_mut().zip(digits.chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(ContentHash::from_bytes(bytes))
}

fn security_name(security: Security) -> &'static str {
    match security {
        Security::Tls => "SSL/TLS",
        Security::StartTls => "STARTTLS",
        Security::Plain => t!("no encryption"),
    }
}

/// The entries of the list of saved destinations: a new one, then the kept.
fn names(profiles: &[ExportProfile]) -> Names {
    std::iter::once(SharedString::from(t!("New destination")))
        .chain(profiles.iter().map(|profile| profile.name.clone().into()))
        .collect()
}

impl MailboxForm {
    pub(super) fn new(window: &mut Window, cx: &mut Context<TransferView>) -> Self {
        let settings = Settings::load();
        let profiles = settings.export_profiles;
        // The form starts from the destination that was used last.
        let chosen = settings.last_export_profile.and_then(|last| {
            profiles
                .iter()
                .position(|profile| profile.name.eq_ignore_ascii_case(&last))
        });
        let start = chosen
            .and_then(|index| profiles.get(index).cloned())
            .unwrap_or_default();
        let field = |hint: &'static str,
                     value: String,
                     window: &mut Window,
                     cx: &mut Context<TransferView>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(hint)
                    .default_value(value)
            })
        };
        let username = field(t!("name@example.com"), start.username.clone(), window, cx);
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        let host = field(t!("mail.example.com"), start.host.clone(), window, cx);
        let port = cx.new(|cx| {
            InputState::new(window, cx).default_value(if start.port == 0 {
                "993".to_owned()
            } else {
                start.port.to_string()
            })
        });
        let into = field(
            t!("e.g. Archive"),
            start.into.clone().unwrap_or_default(),
            window,
            cx,
        );
        let name = field(t!("e.g. Private mailbox"), start.name.clone(), window, cx);
        let picker = cx.new(|cx| {
            SelectState::new(
                names(&profiles),
                Some(IndexPath::default().row(chosen.map_or(0, |index| index + 1))),
                window,
                cx,
            )
        });

        let mut _subscriptions = vec![cx.subscribe_in(
            &picker,
            window,
            |this, _, event: &SelectEvent<Names>, window, cx| {
                let SelectEvent::Confirm(Some(choice)) = event else {
                    return;
                };
                let index = this
                    .mailbox
                    .profiles
                    .iter()
                    .position(|profile| profile.name == choice.as_ref());
                this.choose_profile(index, window, cx);
            },
        )];
        // What a plan was made for is no longer what the form says.
        for input in [&username, &host, &port, &into] {
            _subscriptions.push(cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) && this.busy.is_none() {
                    this.mailbox.plan = None;
                    this.mailbox.untrusted = None;
                    cx.notify();
                }
            }));
        }
        Self {
            profiles,
            chosen,
            picker,
            username,
            password,
            host,
            port,
            into,
            name,
            security: if start.starttls {
                Security::StartTls
            } else {
                Security::Tls
            },
            remember: chosen.is_some(),
            untrusted: None,
            pin: start.certificate_pin.as_deref().and_then(fingerprint),
            plan: None,
            status: None,
            note: None,
            outcome: None,
            cancel: Arc::new(AtomicBool::new(false)),
            sending: false,
            _subscriptions,
        }
    }
}

impl TransferView {
    /// Fills the form from a saved destination, or empties it for a new one.
    fn choose_profile(
        &mut self,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        let profile = index.and_then(|index| self.mailbox.profiles.get(index).cloned());
        let form = &mut self.mailbox;
        form.chosen = index.filter(|_| profile.is_some());
        form.remember = profile.is_some();
        form.pin = profile
            .as_ref()
            .and_then(|profile| profile.certificate_pin.as_deref())
            .and_then(fingerprint);
        form.security = match &profile {
            Some(profile) if profile.starttls => Security::StartTls,
            _ => Security::Tls,
        };
        let profile = profile.unwrap_or_default();
        let port = if profile.port == 0 {
            "993".to_owned()
        } else {
            profile.port.to_string()
        };
        for (input, value) in [
            (&form.username, profile.username),
            (&form.host, profile.host),
            (&form.port, port),
            (&form.into, profile.into.unwrap_or_default()),
            (&form.name, profile.name),
            (&form.password, String::new()),
        ] {
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
        form.plan = None;
        form.untrusted = None;
        form.status = None;
        form.note = None;
        form.outcome = None;
        cx.notify();
    }

    /// The mailbox the form describes, or what is wrong with the form.
    fn typed_mailbox(&self, cx: &Context<Self>) -> Result<Mailbox, &'static str> {
        let form = &self.mailbox;
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let username = text(&form.username);
        let host = text(&form.host);
        if username.is_empty() {
            return Err(t!("Enter the e-mail address or user name."));
        }
        if host.is_empty() || host.contains(char::is_whitespace) {
            return Err(t!("Enter the server name, e.g. mail.example.com."));
        }
        let port: u16 = match text(&form.port).parse() {
            Ok(port) if port > 0 => port,
            _ => return Err(t!("The port must be a number between 1 and 65535.")),
        };
        // The password is used as typed: spaces may be part of it.
        let password = form.password.read(cx).value().to_string();
        if password.is_empty() && form.chosen.is_none() {
            return Err(t!("Enter the password."));
        }
        let into = text(&form.into);
        Ok(Mailbox {
            host,
            port,
            security: form.security,
            username,
            password: (!password.is_empty()).then_some(password),
            pin: form.untrusted.or(form.pin),
            into: (!into.is_empty()).then_some(into),
        })
    }

    /// Keeps the destination the login has just worked for, if asked to.
    fn keep_profile(&mut self, mailbox: &Mailbox, window: &mut Window, cx: &mut Context<Self>) {
        if !self.mailbox.remember {
            return;
        }
        let typed = self.mailbox.name.read(cx).value().trim().to_owned();
        let old = self
            .mailbox
            .chosen
            .and_then(|index| self.mailbox.profiles.get(index).cloned());
        let profile = ExportProfile {
            name: if typed.is_empty() {
                mailbox.username.clone()
            } else {
                typed
            },
            host: mailbox.host.clone(),
            port: mailbox.port,
            starttls: mailbox.security == Security::StartTls,
            username: mailbox.username.clone(),
            into: mailbox.into.clone(),
            certificate_pin: mailbox.pin.map(|pin| pin.to_string()),
            // What is known of earlier exports stays with the destination.
            last_run_at: old.as_ref().and_then(|old| old.last_run_at),
            last_result: old.as_ref().and_then(|old| old.last_result.clone()),
        };
        if let Err(problem) = jobs::remember_mailbox_password(mailbox) {
            self.mailbox.note =
                Some(t!("The password could not be saved: {error}", error = problem).into());
        }
        let mut settings = Settings::load();
        // A destination edited under its old name replaces itself.
        if let Some(old) = self
            .mailbox
            .chosen
            .and_then(|index| self.mailbox.profiles.get(index))
            && old.name != profile.name
        {
            settings.forget_profile(&old.name);
        }
        settings.keep_profile(profile.clone());
        settings.last_export_profile = Some(profile.name.clone());
        settings.save();
        self.mailbox.profiles = settings.export_profiles;
        self.mailbox.pin = mailbox.pin;
        self.mailbox.chosen = self
            .mailbox
            .profiles
            .iter()
            .position(|kept| kept.name == profile.name);
        self.show_profiles(window, cx);
    }

    /// Puts the saved destinations into their list, with the chosen one
    /// selected.
    fn show_profiles(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entries = names(&self.mailbox.profiles);
        let row = self.mailbox.chosen.map_or(0, |index| index + 1);
        self.mailbox.picker.update(cx, |picker, cx| {
            picker.set_items(entries, window, cx);
            picker.set_selected_index(Some(IndexPath::default().row(row)), window, cx);
        });
    }

    /// Forgets the saved destination the form was filled from.
    fn remove_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = self
            .mailbox
            .chosen
            .and_then(|index| self.mailbox.profiles.get(index).cloned())
        else {
            return;
        };
        if self.busy.is_some() {
            return;
        }
        let mut settings = Settings::load();
        settings.forget_profile(&profile.name);
        settings.save();
        jobs::forget_mailbox_password(&self.dir, &profile.host, profile.port, &profile.username);
        self.mailbox.profiles = settings.export_profiles;
        self.choose_profile(None, window, cx);
        self.show_profiles(window, cx);
    }

    /// Looks for the IMAP server of the address's domain.
    fn discover_mailbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(domain) = discover::domain_of(&self.mailbox.username.read(cx).value()) else {
            self.mailbox.outcome = Some(Err(t!("Enter the whole e-mail address first.").into()));
            cx.notify();
            return;
        };
        self.mailbox.outcome = None;
        self.mailbox.status = Some(t!("Looking for the server…").into());
        self.busy = Some(Busy::Mailbox { done: 0, total: 0 });
        let finding = jobs::in_background(move || discover::find(&domain));
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let found = finding.await.ok().flatten();
            this.update_in(cx, |this, window, cx| {
                this.busy = None;
                this.mailbox.status = None;
                match found {
                    Some(found) => {
                        this.mailbox.security = found.security;
                        this.mailbox.note = Some(
                            t!(
                                "Found: {host}:{port} ({security}). Source: {source}.",
                                host = found.host,
                                port = found.port,
                                security = security_name(found.security),
                                source = found.source
                            )
                            .into(),
                        );
                        this.mailbox.port.update(cx, |field, cx| {
                            field.set_value(found.port.to_string(), window, cx)
                        });
                        this.mailbox
                            .host
                            .update(cx, |field, cx| field.set_value(found.host, window, cx));
                    }
                    None => {
                        this.mailbox.outcome = Some(Err(t!(
                            "No server was found for that address. Enter it by hand; it is \
                             usually in the mail provider's instructions."
                        )
                        .into()));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Works out what an export to the mailbox would send and, if `execute`
    /// is set, sends it.
    pub(super) fn start_mailbox(
        &mut self,
        execute: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        let mailbox = match self.typed_mailbox(cx) {
            Ok(mailbox) => mailbox,
            Err(problem) => {
                self.mailbox.outcome = Some(Err(problem.into()));
                cx.notify();
                return;
            }
        };
        self.mailbox.outcome = None;
        self.mailbox.note = None;
        self.mailbox.plan = None;
        self.mailbox.status = None;
        self.busy = Some(Busy::Mailbox { done: 0, total: 0 });
        self.mailbox.cancel = Arc::new(AtomicBool::new(false));
        self.mailbox.sending = execute;
        let mut steps = jobs::spawn_export_mailbox(
            self.dir.clone(),
            self.scope(),
            mailbox.clone(),
            execute,
            self.mailbox.cancel.clone(),
        );
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            while let Some(step) = steps.next().await {
                let updated = this.update_in(cx, |this, window, cx| {
                    match step {
                        MailboxStep::Status(text) => this.mailbox.status = Some(text.into()),
                        MailboxStep::Untrusted(fingerprint) => {
                            this.busy = None;
                            this.mailbox.status = None;
                            this.mailbox.untrusted = Some(fingerprint);
                        }
                        MailboxStep::Plan(rows) => {
                            // The login worked, so the destination is worth
                            // keeping, whatever becomes of the export.
                            this.mailbox.untrusted = None;
                            this.keep_profile(&mailbox, window, cx);
                            this.mailbox.plan = Some(rows);
                        }
                        MailboxStep::Progress { done, total } => {
                            this.busy = Some(Busy::Mailbox { done, total });
                        }
                        MailboxStep::Done(done) => {
                            this.busy = None;
                            this.mailbox.status = None;
                            if execute && let Ok(summary) = &done {
                                // What was sent is there now; the plan that
                                // listed it is history.
                                this.mailbox.plan = None;
                                this.note_export(&summary.text);
                            }
                            this.mailbox.outcome = Some(done.map_err(SharedString::from));
                        }
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
            // A job that ended without saying so must not leave the screen
            // waiting for it.
            this.update(cx, |this, cx| {
                if matches!(this.busy, Some(Busy::Mailbox { .. })) {
                    this.busy = None;
                    this.mailbox.status = None;
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    /// Writes down, with the kept destination the form is filled from, that
    /// mail has just been exported there and how it went.
    fn note_export(&mut self, result: &str) {
        let Some(name) = self
            .mailbox
            .chosen
            .and_then(|index| self.mailbox.profiles.get(index))
            .map(|profile| profile.name.clone())
        else {
            return;
        };
        let mut settings = Settings::load();
        settings.note_export(&name, imapbro_core::archive::now(), result);
        settings.last_export_profile = Some(name);
        settings.save();
        self.mailbox.profiles = settings.export_profiles;
    }

    /// How many messages a plan that is shown would send, and their size;
    /// `None` while there is nothing to run.
    pub(super) fn mailbox_runnable(&self) -> Option<(u64, u64)> {
        let rows = self.mailbox.plan.as_ref()?;
        let total: u64 = rows.iter().map(|row| row.to_send).sum();
        let bytes: u64 = rows.iter().map(|row| row.bytes).sum();
        (total > 0).then_some((total, bytes))
    }

    /// The buttons of the footer while the mailbox is the destination.
    pub(super) fn mailbox_actions(&self, cx: &mut Context<Self>) -> Vec<gpui_kit::AnyElement> {
        let busy = self.busy.is_some();
        // While messages are being sent, the one thing to do is to stop.
        if matches!(self.busy, Some(Busy::Mailbox { .. })) && self.mailbox.sending {
            let stopping = self.mailbox.cancel.load(Ordering::Relaxed);
            return vec![driver::named(
                "mailbox-stop",
                Button::new("mailbox-stop")
                    .outline()
                    .icon(Icon::new(IconName::Square))
                    .label(if stopping {
                        t!("Stopping…")
                    } else {
                        t!("Stop")
                    })
                    .disabled(stopping)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.mailbox.cancel.store(true, Ordering::Relaxed);
                        cx.notify();
                    })),
            )];
        }
        let plan = Button::new("mailbox-plan")
            .icon(Icon::new(IconName::ListChecks))
            .label(t!("Prepare plan"))
            .disabled(busy)
            .on_click(cx.listener(|this, _, window, cx| this.start_mailbox(false, window, cx)));
        match self.mailbox_runnable() {
            // Once there is a plan to run, running it is the main thing.
            Some((total, bytes)) => vec![
                driver::named("mailbox-plan", plan.outline()),
                driver::named(
                    "mailbox-go",
                    Button::new("mailbox-go")
                        .primary()
                        .icon(Icon::new(IconName::Upload))
                        .label(t!(
                            "Export {total} messages ({size})",
                            total = total,
                            size = readable_size(bytes)
                        ))
                        .disabled(busy)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.start_mailbox(true, window, cx)),
                        ),
                ),
            ],
            None => vec![driver::named("mailbox-plan", plan.primary())],
        }
    }

    fn render_mailbox_plan(&self, rows: &[MailboxRow], cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let total: u64 = rows.iter().map(|row| row.to_send).sum();
        let mut table = div()
            .flex()
            .flex_col()
            .border_1()
            .border_color(dialog::edge(cx))
            .rounded(px(8.))
            .text_sm();
        for (index, row) in rows.iter().enumerate() {
            let mut destination = div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .child(div().truncate().child(row.destination.clone()));
            if row.new_folder {
                destination = destination.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(muted)
                        .child(t!("new folder")),
                );
            }
            let mut line = div().flex().items_center().gap_2().px_3().py_1();
            if !row.source.is_empty() {
                line = line
                    .child(
                        div()
                            .w(px(170.))
                            .flex_none()
                            .truncate()
                            .child(row.source.clone()),
                    )
                    .child(div().flex_none().text_color(muted).child("→"));
            }
            line = line
                .child(destination)
                .child(
                    div()
                        .flex_none()
                        .child(t!("to send: {count}", count = row.to_send)),
                )
                .child(
                    div()
                        .flex_none()
                        .text_color(muted)
                        .child(t!("already there: {count}", count = row.already_there)),
                );
            table = table.child(if index == 0 {
                line
            } else {
                line.border_t_1().border_color(dialog::edge(cx))
            });
        }
        let mut block = dialog::section(t!("Plan"));
        if rows.is_empty() {
            block = block.child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(t!("The archive has no messages for this selection.")),
            );
        } else {
            if total == 0 {
                block = block.child(div().text_sm().text_color(muted).child(t!(
                    "Everything is already in the mailbox; there is nothing to export."
                )));
            }
            block = block.child(table);
        }
        block
    }

    /// The rows of the export form while the mailbox is the destination.
    pub(super) fn render_mailbox(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let busy = self.busy.is_some();
        let form = &self.mailbox;
        let saved = form.chosen.is_some();
        let view = cx.entity().downgrade();
        let security = dialog::segmented(
            "mailbox-security",
            [Security::Tls, Security::StartTls]
                .into_iter()
                .map(|value| (security_name(value).into(), form.security == value)),
            move |index, _, cx| {
                view.update(cx, |this, cx| {
                    if this.busy.is_none() {
                        this.mailbox.security = if index == 0 {
                            Security::Tls
                        } else {
                            Security::StartTls
                        };
                        this.mailbox.plan = None;
                        this.mailbox.untrusted = None;
                        cx.notify();
                    }
                })
                .ok();
            },
            cx,
        );

        let mut rows = div().flex().flex_col().gap_3();
        if !form.profiles.is_empty() {
            let mut picker = div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().flex_1().min_w_0().child(Select::new(&form.picker)));
            if saved {
                picker = picker.child(
                    dialog::helper("mailbox-forget", t!("Remove this destination"))
                        .icon(Icon::new(IconName::Trash).text_color(cx.theme().red))
                        .text_color(cx.theme().red)
                        .disabled(busy)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.remove_profile(window, cx)),
                        ),
                );
            }
            let last = form
                .chosen
                .and_then(|index| form.profiles.get(index))
                .and_then(|profile| Some((profile.last_run_at?, profile.last_result.clone()?)));
            rows = rows.child(match last {
                Some((at, result)) => dialog::field_with_hint(
                    t!("Saved destination"),
                    picker,
                    t!(
                        "Last export: {time}. {result}",
                        time = crate::local_time(Some(at)),
                        result = result
                    ),
                    cx,
                ),
                None => dialog::field(t!("Saved destination"), picker),
            });
        }
        rows = rows
            .child(dialog::field(
                t!("E-mail address"),
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&form.username).disabled(busy)),
                    )
                    .child(driver::named(
                        "mailbox-discover",
                        Button::new("mailbox-discover")
                            .outline()
                            .icon(Icon::new(IconName::Search))
                            .label(t!("Find server"))
                            .disabled(busy)
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.discover_mailbox(window, cx)
                                }),
                            ),
                    )),
            ))
            .child(if saved {
                dialog::field_with_hint(
                    t!("Password"),
                    Input::new(&form.password).mask_toggle().disabled(busy),
                    t!("Leave empty to use the saved password."),
                    cx,
                )
            } else {
                dialog::field(
                    t!("Password"),
                    Input::new(&form.password).mask_toggle().disabled(busy),
                )
            })
            .child(dialog::field(
                t!("IMAP server"),
                Input::new(&form.host).disabled(busy),
            ))
            .child(dialog::field(
                t!("Connection security"),
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(security)
                    .child(div().text_sm().text_color(muted).child(t!("Port")))
                    .child(
                        div()
                            .w(px(80.))
                            .spot("mailbox-port")
                            .child(Input::new(&form.port).disabled(busy)),
                    ),
            ))
            .child(dialog::field_with_hint(
                t!("Into folder"),
                Input::new(&form.into).disabled(busy),
                t!(
                    "Empty keeps the folders' own names. Mail of several accounts goes below \
                     a folder per account; hand-picked messages go into one folder, ImapBro \
                     if none is named."
                ),
                cx,
            ))
            .child(dialog::field(
                "",
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .min_h(px(32.))
                    .child(driver::named(
                        "mailbox-remember",
                        Checkbox::new("mailbox-remember")
                            .label(t!("Remember this destination"))
                            .checked(form.remember)
                            .disabled(busy)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.mailbox.remember = *checked;
                                cx.notify();
                            })),
                    ))
                    .children(form.remember.then(|| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&form.name).disabled(busy))
                    })),
            ))
            .child(dialog::hint(
                t!(
                    "The mailbox is not added to the archive and nothing is read from it but \
                     what the plan needs. A remembered destination keeps its password in the \
                     system's credential store."
                ),
                cx,
            ));

        if let Some(fingerprint) = form.untrusted {
            rows = rows.child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(cx.theme().yellow)
                    .text_sm()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t!("The server's certificate cannot be verified")),
                    )
                    .child(t!(
                        "It is self-signed, expired or issued for another name. If this is \
                         your server and you trust it, prepare the plan again: only this \
                         certificate will be accepted for this export."
                    ))
                    .child(dialog::hint(
                        t!(
                            "SHA-256 fingerprint: {fingerprint}",
                            fingerprint = fingerprint
                        ),
                        cx,
                    )),
            );
        }
        if let Some(note) = &form.note {
            rows = rows.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().green)
                    .child(note.clone()),
            );
        }
        match (self.busy, &form.status) {
            (Some(Busy::Mailbox { done, total }), _) if total > 0 => {
                let text = t!("Exporting: {done} of {total}", done = done, total = total);
                rows = rows.child(self.render_progress("mailbox-progress", done, total, text, cx));
            }
            (_, Some(status)) => {
                rows = rows.child(div().text_sm().text_color(muted).child(status.clone()));
            }
            _ => {}
        }
        if let Some(outcome) = &form.outcome {
            rows = rows.child(self.render_outcome(outcome, cx));
        }
        if let Some(plan) = form.plan.clone() {
            rows = rows.child(self.render_mailbox_plan(&plan, cx));
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::fingerprint;
    use imapbro_core::ContentHash;

    #[test]
    fn a_fingerprint_survives_the_settings() {
        let hash = ContentHash::of(b"certificate");
        assert_eq!(fingerprint(&hash.to_string()), Some(hash));
        assert_eq!(fingerprint("not a fingerprint"), None);
        assert_eq!(fingerprint(&"zz".repeat(32)), None);
    }
}

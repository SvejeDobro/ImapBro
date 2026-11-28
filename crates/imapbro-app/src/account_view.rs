//! The form for adding an IMAP account, drawn over the window.
//!
//! Nothing is added until the login has worked: the form hands what was typed
//! to a job that logs in, and only then stores the password in the system's
//! credential store and the account in the archive. A server whose
//! certificate cannot be verified is not refused outright and not accepted
//! silently either: the user is shown its fingerprint and may choose to trust
//! that one certificate.

use std::path::PathBuf;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window,
    div, hsla, px,
};
use imapbro_core::ContentHash;
use imapbro_core::archive::{AuthKind, NewAccount, Security};

use crate::jobs::{self, AddOutcome};

pub enum AccountEvent {
    Closed,
    /// The account is in the archive, with this many folders found on the
    /// server and waiting for the user's decision.
    Added {
        folders: usize,
    },
}

pub struct AccountForm {
    dir: PathBuf,
    name: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    security: Security,
    /// The server name the form last filled in by itself; while the field
    /// still holds it, the form may replace it.
    host_guess: String,
    /// A login check is running.
    busy: bool,
    problem: Option<SharedString>,
    /// The fingerprint of a certificate the system does not trust, shown to
    /// the user for a decision.
    untrusted: Option<ContentHash>,
    _check: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<AccountEvent> for AccountForm {}

/// The usual name of a mail server for an address: `mail.` and its domain.
fn guess_host(username: &str) -> Option<String> {
    let (_, domain) = username.trim().rsplit_once('@')?;
    (domain.contains('.') && !domain.ends_with('.')).then(|| format!("mail.{domain}"))
}

/// What the form holds, checked and ready to try.
fn account_from(
    name: &str,
    username: &str,
    host: &str,
    port: &str,
    security: Security,
) -> Result<NewAccount, &'static str> {
    let username = username.trim();
    let host = host.trim();
    if username.is_empty() {
        return Err("Upišite e-mail adresu ili korisničko ime.");
    }
    if host.is_empty() || host.contains(char::is_whitespace) {
        return Err("Upišite naziv poslužitelja, npr. mail.primjer.hr.");
    }
    let port: u16 = match port.trim().parse() {
        Ok(port) if port > 0 => port,
        _ => return Err("Port mora biti broj između 1 i 65535."),
    };
    let name = name.trim();
    Ok(NewAccount {
        name: if name.is_empty() { username } else { name }.to_owned(),
        host: host.to_owned(),
        port,
        username: username.to_owned(),
        security,
        auth: AuthKind::Password,
    })
}

impl AccountForm {
    pub fn new(dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = |placeholder: &'static str,
                     value: &'static str,
                     window: &mut Window,
                     cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        let name = input("npr. Ured (nije obavezno)", "", window, cx);
        let username = input("ime@primjer.hr", "", window, cx);
        let host = input("mail.primjer.hr", "", window, cx);
        let port = input("993", "993", window, cx);
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));

        let mut subscriptions = vec![cx.subscribe_in(
            &username,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.suggest_host(window, cx);
                }
            },
        )];
        // Another server is another certificate.
        for field in [&host, &port] {
            subscriptions.push(cx.subscribe(field, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) && this.untrusted.take().is_some() {
                    cx.notify();
                }
            }));
        }
        for field in [&name, &username, &password, &host, &port] {
            subscriptions.push(cx.subscribe(field, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit(cx);
                }
            }));
        }
        username.update(cx, |field, cx| field.focus(window, cx));

        Self {
            dir,
            name,
            username,
            password,
            host,
            port,
            security: Security::Tls,
            host_guess: String::new(),
            busy: false,
            problem: None,
            untrusted: None,
            _check: None,
            _subscriptions: subscriptions,
        }
    }

    /// Fills in the server for the address being typed, unless the user has
    /// written a server of their own.
    fn suggest_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.host.read(cx).value().as_ref() != self.host_guess {
            return;
        }
        let guess = guess_host(&self.username.read(cx).value()).unwrap_or_default();
        if guess != self.host_guess {
            self.host_guess = guess.clone();
            self.host
                .update(cx, |field, cx| field.set_value(guess, window, cx));
        }
    }

    fn set_security(&mut self, security: Security, window: &mut Window, cx: &mut Context<Self>) {
        if self.security == security || self.busy {
            return;
        }
        self.security = security;
        self.untrusted = None;
        // Follow with the usual port, unless the user wrote another one.
        let port = self.port.read(cx).value();
        if matches!(port.trim(), "" | "993" | "143") {
            let usual = if security == Security::Tls {
                "993"
            } else {
                "143"
            };
            self.port
                .update(cx, |field, cx| field.set_value(usual, window, cx));
        }
        cx.notify();
    }

    /// Tries the login and, if it works, adds the account.
    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let account = account_from(
            &self.name.read(cx).value(),
            &self.username.read(cx).value(),
            &self.host.read(cx).value(),
            &self.port.read(cx).value(),
            self.security,
        );
        let account = match account {
            Ok(account) => account,
            Err(problem) => {
                self.problem = Some(problem.into());
                cx.notify();
                return;
            }
        };
        let password = self.password.read(cx).value().to_string();
        if password.is_empty() {
            self.problem = Some("Upišite lozinku.".into());
            cx.notify();
            return;
        }
        self.busy = true;
        self.problem = None;
        let checking = jobs::spawn_add_account(self.dir.clone(), account, password, self.untrusted);
        self._check = Some(cx.spawn(async move |this, cx| {
            let outcome = checking
                .await
                .unwrap_or_else(|_| AddOutcome::Failed("Provjera je prekinuta.".to_owned()));
            this.update(cx, |this, cx| this.checked(outcome, cx)).ok();
        }));
        cx.notify();
    }

    fn checked(&mut self, outcome: AddOutcome, cx: &mut Context<Self>) {
        self.busy = false;
        match outcome {
            AddOutcome::Added { folders } => cx.emit(AccountEvent::Added { folders }),
            AddOutcome::Untrusted(fingerprint) => self.untrusted = Some(fingerprint),
            AddOutcome::Failed(problem) => self.problem = Some(problem.into()),
        }
        cx.notify();
    }
}

impl Render for AccountForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let row = |label: &'static str, field: gpui_kit::AnyElement| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .w(px(130.))
                        .flex_none()
                        .text_sm()
                        .text_color(muted)
                        .child(label),
                )
                .child(div().flex_1().child(field))
        };
        let busy = self.busy;
        let security = |id: &'static str, label: &'static str, value: Security| {
            let button = Button::new(id).small().label(label).disabled(busy);
            if self.security == value {
                button.primary()
            } else {
                button
            }
            .on_click(cx.listener(move |this, _, window, cx| this.set_security(value, window, cx)))
        };

        let mut card = div()
            .w(px(520.))
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Dodaj račun"),
            )
            .child(row(
                "E-mail adresa:",
                Input::new(&self.username).disabled(busy).into_any_element(),
            ))
            .child(row(
                "Lozinka:",
                Input::new(&self.password)
                    .mask_toggle()
                    .disabled(busy)
                    .into_any_element(),
            ))
            .child(row(
                "IMAP poslužitelj:",
                Input::new(&self.host).disabled(busy).into_any_element(),
            ))
            .child(row(
                "Sigurnost veze:",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(security("security-tls", "SSL/TLS", Security::Tls))
                    .child(security(
                        "security-starttls",
                        "STARTTLS",
                        Security::StartTls,
                    ))
                    .child(div().ml_2().text_sm().text_color(muted).child("Port:"))
                    .child(
                        div()
                            .w(px(80.))
                            .child(Input::new(&self.port).disabled(busy)),
                    )
                    .into_any_element(),
            ))
            .child(row(
                "Naziv računa:",
                Input::new(&self.name).disabled(busy).into_any_element(),
            ))
            .child(div().text_xs().text_color(muted).child(
                "Lozinka se sprema u spremište vjerodajnica sustava, ne u arhivu. Račun se \
                 dodaje tek kad prijava na poslužitelj uspije.",
            ));

        if let Some(fingerprint) = self.untrusted {
            card = card.child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().yellow)
                    .text_sm()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Certifikat poslužitelja nije moguće provjeriti"),
                    )
                    .child(
                        "Samopotpisan je, istekao ili izdan za drugo ime. Ako je ovo vaš \
                         poslužitelj i vjerujete mu, ImapBro će za ovaj račun prihvaćati samo \
                         ovaj certifikat.",
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("Otisak SHA-256: {fingerprint}")),
                    ),
            );
        }
        if let Some(problem) = &self.problem {
            card = card.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().red)
                    .child(problem.clone()),
            );
        }
        let go = if self.busy {
            "Provjeravam prijavu…"
        } else if self.untrusted.is_some() {
            "Vjeruj certifikatu i dodaj"
        } else {
            "Dodaj račun"
        };
        card = card.child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("account-cancel")
                        .label("Odustani")
                        .disabled(busy)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(AccountEvent::Closed))),
                )
                .child(
                    Button::new("account-add")
                        .primary()
                        .label(go)
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                ),
        );

        div()
            .id("account-form")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0., 0., 0., 0.35))
            .child(card)
    }
}

#[cfg(test)]
mod tests {
    use super::{Security, account_from, guess_host};

    #[test]
    fn the_server_is_guessed_from_a_whole_address_only() {
        assert_eq!(
            guess_host("ana@primjer.hr").as_deref(),
            Some("mail.primjer.hr")
        );
        assert_eq!(guess_host(" ana@primjer.hr "), guess_host("ana@primjer.hr"));
        assert_eq!(guess_host("ana"), None);
        assert_eq!(guess_host("ana@primjer"), None);
        assert_eq!(guess_host("ana@primjer."), None);
    }

    #[test]
    fn a_form_becomes_an_account_only_when_it_is_complete() {
        let account = account_from(
            "",
            " ana@primjer.hr ",
            "mail.primjer.hr",
            "993",
            Security::Tls,
        )
        .unwrap();
        assert_eq!(account.name, "ana@primjer.hr");
        assert_eq!(account.username, "ana@primjer.hr");
        assert_eq!(account.port, 993);

        let named = account_from("Ured", "ana", "imap.primjer.hr", "143", Security::StartTls);
        assert_eq!(named.unwrap().name, "Ured");

        assert!(account_from("", "", "mail.primjer.hr", "993", Security::Tls).is_err());
        assert!(account_from("", "ana", "", "993", Security::Tls).is_err());
        assert!(account_from("", "ana", "mail primjer", "993", Security::Tls).is_err());
        assert!(account_from("", "ana", "mail.primjer.hr", "0", Security::Tls).is_err());
        assert!(account_from("", "ana", "mail.primjer.hr", "imap", Security::Tls).is_err());
    }
}

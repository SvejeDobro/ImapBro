//! Reading what is inside a message: who, when, what about, and its text.
//!
//! Message content is untrusted and often malformed. Parsing never fails; a
//! message that makes no sense simply yields fewer fields.

use mail_parser::{AddressList, MessageParser};

use crate::imap;

/// Most characters of body text kept from one message.
const MAX_TEXT_CHARS: usize = 1_000_000;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Person {
    pub name: Option<String>,
    pub address: Option<String>,
}

impl Person {
    /// `Name <address>`, or whichever of the two there is.
    pub fn display(&self) -> String {
        match (&self.name, &self.address) {
            (Some(name), Some(address)) => format!("{name} <{address}>"),
            (Some(only), None) | (None, Some(only)) => only.clone(),
            (None, None) => String::new(),
        }
    }
}

/// The parts of a message that the archive shows and searches.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Parsed {
    /// The Message-ID as written in the header, angle brackets included.
    pub message_id: Option<String>,
    /// The Date header as Unix seconds.
    pub date: Option<i64>,
    pub from: Vec<Person>,
    pub to: Vec<Person>,
    pub cc: Vec<Person>,
    pub subject: Option<String>,
    /// One entry per attachment; unnamed attachments have an empty name.
    pub attachments: Vec<String>,
    /// The body as plain text, with HTML converted.
    pub text: String,
}

pub fn parse(raw: &[u8]) -> Parsed {
    let message_id = imap::message_id(raw);
    let Some(message) = MessageParser::new().parse(raw) else {
        return Parsed {
            message_id,
            ..Parsed::default()
        };
    };

    let mut text = String::new();
    for body in message.text_bodies() {
        if !text.is_empty() {
            text.push('\n');
        }
        let room = MAX_TEXT_CHARS.saturating_sub(text.chars().count());
        text.extend(body.chars().take(room));
        if room <= body.chars().count() {
            break;
        }
    }

    Parsed {
        message_id,
        date: message
            .date()
            .filter(|date| date.is_valid())
            .map(|date| date.to_timestamp()),
        from: people(message.from()),
        to: people(message.to()),
        cc: people(message.cc()),
        subject: message.subject().map(clean),
        attachments: message
            .attachments()
            .map(|part| part.attachment_name().map(clean).unwrap_or_default())
            .collect(),
        text,
    }
}

fn people(list: Option<AddressList<'_>>) -> Vec<Person> {
    list.into_iter()
        .flat_map(|list| list.mailboxes())
        .map(|mailbox| Person {
            name: mailbox.name().map(clean).filter(|name| !name.is_empty()),
            address: mailbox
                .address()
                .map(clean)
                .filter(|address| !address.is_empty()),
        })
        .filter(|person| person.name.is_some() || person.address.is_some())
        .collect()
}

/// Header text on one line, without control characters.
fn clean(text: &str) -> String {
    text.split(|character: char| character.is_control())
        .map(str::trim)
        .filter(|piece| !piece.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_and_text_are_read_from_a_plain_message() {
        let raw = b"From: =?UTF-8?Q?Ivan_Horvat?= <ivan@example.com>\r\n\
            To: Ana <ana@example.com>, marko@example.com\r\n\
            Cc: ured@example.com\r\n\
            Subject: =?UTF-8?B?UmHEjXVuIHphIHN0dWRlbmk=?=\r\n\
            Date: Sat, 20 Nov 2021 14:22:01 +0100\r\n\
            Message-ID: <abc@example.com>\r\n\r\nU privitku.\r\n";
        let parsed = parse(raw);

        assert_eq!(parsed.subject.as_deref(), Some("Račun za studeni"));
        assert_eq!(parsed.message_id.as_deref(), Some("<abc@example.com>"));
        assert_eq!(parsed.date, Some(1_637_414_521));
        assert_eq!(parsed.from[0].display(), "Ivan Horvat <ivan@example.com>");
        assert_eq!(parsed.to.len(), 2);
        assert_eq!(parsed.to[1].display(), "marko@example.com");
        assert_eq!(parsed.cc[0].address.as_deref(), Some("ured@example.com"));
        assert_eq!(parsed.text.trim(), "U privitku.");
        assert!(parsed.attachments.is_empty());
    }

    #[test]
    fn legacy_charsets_are_decoded() {
        let mut raw = b"Subject: =?windows-1250?Q?Ra=E8un?=\r\n\
            Content-Type: text/plain; charset=windows-1250\r\n\
            Content-Transfer-Encoding: 8bit\r\n\r\n"
            .to_vec();
        raw.extend_from_slice(b"Po\x9atovani, \x9eao nam je.\r\n");
        let parsed = parse(&raw);

        assert_eq!(parsed.subject.as_deref(), Some("Račun"));
        assert_eq!(parsed.text.trim(), "Poštovani, žao nam je.");
    }

    #[test]
    fn html_is_turned_into_text_and_attachments_are_named() {
        let raw = b"Subject: Ponuda\r\nMIME-Version: 1.0\r\n\
            Content-Type: multipart/mixed; boundary=\"x\"\r\n\r\n\
            --x\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
            <html><body><p>Dobar <b>dan</b></p><script>alert(1)</script></body></html>\r\n\
            --x\r\nContent-Type: application/pdf; name=\"ponuda 17.pdf\"\r\n\
            Content-Disposition: attachment; filename=\"ponuda 17.pdf\"\r\n\
            Content-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQK\r\n--x--\r\n";
        let parsed = parse(raw);

        assert!(parsed.text.contains("Dobar dan"), "{:?}", parsed.text);
        assert!(!parsed.text.contains('<'));
        assert_eq!(parsed.attachments, vec!["ponuda 17.pdf"]);
    }

    #[test]
    fn nonsense_yields_an_empty_result_instead_of_an_error() {
        assert_eq!(parse(b""), Parsed::default());
        let garbage = parse(&[0xFF, 0xFE, 0x00, 0x01, b'\n', b'\n', 0x80]);
        assert_eq!(garbage.subject, None);
        assert!(garbage.from.is_empty());
    }
}

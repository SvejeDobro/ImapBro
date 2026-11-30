//! Reading what is inside a message: who, when, what about, and its text.
//!
//! Message content is untrusted and often malformed. Parsing never fails; a
//! message that makes no sense simply yields fewer fields.

use mail_parser::{AddressList, MessageParser, MessagePart};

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
            .filter(is_file)
            .map(|part| part.attachment_name().map(clean).unwrap_or_default())
            .collect(),
        text,
    }
}

/// A file attached to a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    /// The file name the sender gave it; may be empty.
    pub name: String,
    /// MIME type, such as `application/pdf`.
    pub content_type: String,
    pub data: Vec<u8>,
}

/// An image the HTML body refers to as `cid:<content_id>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineImage {
    pub content_id: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

/// What showing a message as its sender laid it out needs, beyond [`Parsed`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Original {
    /// The HTML body, if the message has one. It is the sender's markup,
    /// untouched: whoever displays it decides what it may load or run.
    pub html: Option<String>,
    pub inline_images: Vec<InlineImage>,
    /// Decoded size of each attachment, in the order of [`Parsed::attachments`].
    pub attachment_sizes: Vec<u64>,
}

/// Reads the HTML body, its inline images and the attachment sizes.
pub fn original(raw: &[u8]) -> Original {
    let Some(message) = MessageParser::new().parse(raw) else {
        return Original::default();
    };
    let html = message
        .html_body()
        .find(|part| part.is_content_type("text", "html"))
        .and_then(|part| part.text())
        .map(|html| html.chars().take(MAX_TEXT_CHARS).collect());
    let inline_images = message
        .parts()
        .filter(is_inline_image)
        .filter_map(|part| {
            let content_id = part.content_id()?.trim_matches(['<', '>']).to_owned();
            Some(InlineImage {
                content_id,
                content_type: mime_type(&part),
                data: part.decoded().into_owned(),
            })
        })
        .collect();
    Original {
        html,
        inline_images,
        attachment_sizes: message
            .attachments()
            .filter(is_file)
            .map(|part| part.decoded_len() as u64)
            .collect(),
    }
}

/// The header block of a message as it was written, for people who want to
/// see how the message travelled.
pub fn headers(raw: &[u8]) -> String {
    let end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .or_else(|| raw.windows(2).position(|window| window == b"\n\n"))
        .unwrap_or(raw.len());
    String::from_utf8_lossy(&raw[..end]).into_owned()
}

/// Cleans a message's HTML so that it can be handed to a web browser, for
/// printing: scripts, forms, event handlers, styles and anything else that
/// could run or load something are removed. Images inside the message
/// (`cid:`) stay; images on the internet stay only if `allow_remote_images`.
pub fn safe_html(html: &str, allow_remote_images: bool) -> String {
    ammonia::Builder::default()
        .add_url_schemes(["cid"])
        .add_tags(["font", "center"])
        .add_tag_attributes("font", ["color", "size", "face"])
        .url_relative(ammonia::UrlRelative::Deny)
        .attribute_filter(move |element, attribute, value| {
            if element != "img" || attribute != "src" {
                return Some(value.into());
            }
            let lower = value.trim_start().to_ascii_lowercase();
            let remote = lower.starts_with("http://") || lower.starts_with("https://");
            (lower.starts_with("cid:") || (remote && allow_remote_images)).then(|| value.into())
        })
        .clean(html)
        .to_string()
}

/// Cleans a message's HTML for showing it in a web view as its sender laid it
/// out. Unlike [`safe_html`] this keeps the styling (style attributes, style
/// sheets, table colours and sizes), because the layout of mail is made of
/// it. What can run or submit something is still removed: scripts, event
/// handlers, forms, frames and embedded objects.
///
/// Styling can name things to load (`background: url(...)`, `@import`).
/// Those are taken out here ([`without_loads`]), all but the message's own
/// pictures (`cid:`), whether or not the user asked for the pictures from
/// the internet: only `img` pictures are ever fetched. CSS is too wide a
/// language for that to be the only guard, so the caller must still show
/// the result in a view that loads nothing by itself, with scripting off
/// and under a Content-Security-Policy. Images in `img` tags are filtered
/// here as in [`safe_html`].
pub fn styled_html(html: &str, allow_remote_images: bool) -> String {
    const STYLING: [&str; 16] = [
        "style",
        "class",
        "id",
        "bgcolor",
        "background",
        "color",
        "align",
        "valign",
        "width",
        "height",
        "border",
        "cellpadding",
        "cellspacing",
        "nowrap",
        "dir",
        "lang",
    ];
    let cleaned = ammonia::Builder::default()
        .add_url_schemes(["cid"])
        .add_tags(["font", "center", "style"])
        .rm_clean_content_tags(["style"])
        .add_generic_attributes(STYLING)
        .add_tag_attributes("font", ["face", "size"])
        .url_relative(ammonia::UrlRelative::Deny)
        .attribute_filter(move |element, attribute, value| {
            let lower = value.trim_start().to_ascii_lowercase();
            match (element, attribute) {
                ("img", "src") => {
                    let remote = lower.starts_with("http://") || lower.starts_with("https://");
                    (lower.starts_with("cid:") || (remote && allow_remote_images))
                        .then(|| value.into())
                }
                (_, "style") => Some(without_loads(value).into()),
                // A picture behind a table or the whole message.
                (_, "background") => lower.starts_with("cid:").then(|| value.into()),
                _ => Some(value.into()),
            }
        })
        .clean(html)
        .to_string();
    style_sheets_without_loads(&cleaned)
}

/// Applies [`without_loads`] to the text of every `style` element of cleaned
/// HTML. Cleaned HTML writes `<` in text as `&lt;`, so `<style` begins an
/// element, or else sits in an attribute, and then some text that is not CSS
/// is gone over as well, which takes nothing from its safety.
fn style_sheets_without_loads(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find("<style") {
        let Some(open) = rest[start..].find('>').map(|end| start + end + 1) else {
            break;
        };
        let close = rest[open..]
            .find("</style>")
            .map_or(rest.len(), |end| open + end);
        out.push_str(&rest[..open]);
        out.push_str(&without_loads(&rest[open..close]));
        rest = &rest[close..];
    }
    out.push_str(rest);
    out
}

/// CSS without what could make a browser fetch something: `url(…)` that is
/// not one of the message's own pictures, `@import`, `image-set(…)`, and the
/// `http://` of any address left, which makes of it a path that leads
/// nowhere.
/// Backslashes go first, because an escape can spell any of those names.
fn without_loads(css: &str) -> String {
    let css = css.replace('\\', "");
    // The same length, byte for byte, so places in one are places in the other.
    let lower = css.to_ascii_lowercase();
    let mut out = String::with_capacity(css.len());
    let mut at = 0;
    while let Some(character) = css[at..].chars().next() {
        let ahead = &lower[at..];
        if ahead.starts_with("@import") {
            out.push_str("@x-import");
            at += "@import".len();
        } else if ahead.starts_with("image-set(") {
            out.push_str("none(");
            at += "image-set(".len();
        } else if let Some(scheme) = ["https://", "http://"]
            .into_iter()
            .find(|scheme| ahead.starts_with(scheme))
        {
            // Whatever else may take an address, now or one day.
            at += scheme.len();
        } else if ahead.starts_with("url(") {
            let end = ahead.find(')').map_or(css.len(), |end| at + end + 1);
            let named = lower[at + "url(".len()..end]
                .trim_end_matches(')')
                .trim()
                .trim_start_matches(['"', '\''])
                .trim_start();
            if named.starts_with("cid:") {
                out.push_str(&css[at..end]);
            } else {
                out.push_str("none");
            }
            at = end;
        } else {
            out.push(character);
            at += character.len_utf8();
        }
    }
    out
}

/// Extracts one attachment; `index` counts as [`Parsed::attachments`] does.
pub fn attachment(raw: &[u8], index: usize) -> Option<Attachment> {
    let message = MessageParser::new().parse(raw)?;
    let part = message.attachments().filter(is_file).nth(index)?;
    Some(Attachment {
        name: part.attachment_name().map(clean).unwrap_or_default(),
        content_type: mime_type(&part),
        data: part.decoded().into_owned(),
    })
}

/// Whether the part is a picture that belongs to the HTML body (a logo in a
/// signature, say) rather than a file someone attached: an image with a
/// Content-ID that is not marked as an attachment.
fn is_inline_image(part: &MessagePart<'_>) -> bool {
    part.content_id().is_some()
        && part
            .content_type()
            .is_some_and(|kind| kind.ctype().eq_ignore_ascii_case("image"))
        && !part
            .content_disposition()
            .is_some_and(|disposition| disposition.is_attachment())
}

/// Whether the part counts as an attachment for listing, searching and saving.
fn is_file(part: &MessagePart<'_>) -> bool {
    !is_inline_image(part)
}

fn mime_type(part: &MessagePart<'_>) -> String {
    match part.content_type() {
        Some(kind) => match kind.subtype() {
            Some(subtype) => format!("{}/{}", kind.ctype(), subtype).to_ascii_lowercase(),
            None => kind.ctype().to_ascii_lowercase(),
        },
        None => "application/octet-stream".to_owned(),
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

    const WITH_IMAGE: &[u8] = b"Subject: Ponuda\r\nMIME-Version: 1.0\r\n\
        Content-Type: multipart/mixed; boundary=\"m\"\r\n\r\n\
        --m\r\nContent-Type: multipart/related; boundary=\"r\"\r\n\r\n\
        --r\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
        <p>Logo: <img src=\"cid:logo@example\"></p>\r\n\
        --r\r\nContent-Type: image/png\r\nContent-ID: <logo@example>\r\n\
        Content-Disposition: inline\r\nContent-Transfer-Encoding: base64\r\n\r\n\
        iVBORw0KGgo=\r\n--r--\r\n\
        --m\r\nContent-Type: application/pdf; name=\"ponuda 17.pdf\"\r\n\
        Content-Disposition: attachment; filename=\"ponuda 17.pdf\"\r\n\
        Content-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQK\r\n--m--\r\n";

    #[test]
    fn the_original_layout_has_html_inline_images_and_attachment_sizes() {
        let original = original(WITH_IMAGE);

        let html = original.html.as_deref().unwrap();
        assert!(html.contains("cid:logo@example"), "{html}");
        assert_eq!(original.inline_images.len(), 1);
        assert_eq!(original.inline_images[0].content_id, "logo@example");
        assert_eq!(original.inline_images[0].content_type, "image/png");
        assert_eq!(original.inline_images[0].data, b"\x89PNG\r\n\x1a\n");
        // The logo is part of the body, not a file; only the PDF is one.
        assert_eq!(original.attachment_sizes, vec![9]);
        assert_eq!(parse(WITH_IMAGE).attachments, vec!["ponuda 17.pdf"]);

        // A message with only plain text has no HTML to show.
        let plain = super::original(b"Subject: x\r\n\r\nSamo tekst.\r\n");
        assert_eq!(plain.html, None);
        assert!(plain.inline_images.is_empty());
    }

    #[test]
    fn an_attachment_is_extracted_by_its_position() {
        let names = parse(WITH_IMAGE).attachments;
        let index = names
            .iter()
            .position(|name| name == "ponuda 17.pdf")
            .unwrap();
        let attachment = attachment(WITH_IMAGE, index).unwrap();

        assert_eq!(attachment.name, "ponuda 17.pdf");
        assert_eq!(attachment.content_type, "application/pdf");
        assert_eq!(attachment.data, b"%PDF-1.4\n");
        assert_eq!(super::attachment(WITH_IMAGE, names.len()), None);
        assert_eq!(original(WITH_IMAGE).attachment_sizes.len(), names.len());
    }

    #[test]
    fn headers_are_the_block_before_the_first_empty_line() {
        assert_eq!(
            headers(b"From: a@x\r\nSubject: s\r\n\r\nSubject: in the body\r\n"),
            "From: a@x\r\nSubject: s"
        );
        assert_eq!(headers(b"From: a@x\n\nbody"), "From: a@x");
        assert_eq!(headers(b"From: a@x"), "From: a@x");
    }

    #[test]
    fn html_for_a_browser_cannot_run_or_load_anything() {
        let html = "<p onclick=\"steal()\">Bok <b>svima</b></p>\
            <script>alert(1)</script><style>p { background: url(http://x/y) }</style>\
            <img src=\"cid:logo@x\"><img src=\"https://tracker.example/p.gif\">\
            <img src=\"file:///c:/secret\"><a href=\"javascript:alert(1)\">klik</a>\
            <a href=\"https://example.com/\">stranica</a><form action=\"/x\"><input></form>\
            <iframe src=\"https://example.com\"></iframe>";
        let safe = safe_html(html, false);

        assert!(safe.contains("Bok <b>svima</b>"), "{safe}");
        assert!(safe.contains("cid:logo@x"), "{safe}");
        assert!(safe.contains("https://example.com/"), "{safe}");
        for gone in [
            "onclick",
            "script",
            "alert",
            "style",
            "tracker.example",
            "file:",
            "javascript",
            "form",
            "input",
            "iframe",
        ] {
            assert!(!safe.contains(gone), "{gone} survived in {safe}");
        }
        // Remote images come back only when asked for.
        assert!(safe_html(html, true).contains("https://tracker.example/p.gif"));
        assert!(!safe_html(html, true).contains("file:"));
    }

    #[test]
    fn html_for_the_web_view_keeps_its_looks_but_nothing_that_runs() {
        let html = "<style>.box { background: #333; color: white }</style>\
            <table width=\"600\" bgcolor=\"#f4f4f4\" cellpadding=\"0\" align=\"center\">\
            <tr><td class=\"box\" style=\"padding: 20px\" onmouseover=\"steal()\">Naslov</td></tr>\
            </table><script>alert(1)</script><img src=\"cid:logo@x\" width=\"120\">\
            <img src=\"https://tracker.example/p.gif\"><form action=\"/x\"><input></form>\
            <iframe src=\"https://example.com\"></iframe><a href=\"javascript:alert(1)\">x</a>\
            <a href=\"https://example.com/\" style=\"color: #c00\">stranica</a>";
        let shown = styled_html(html, false);

        for kept in [
            ".box { background: #333; color: white }",
            "bgcolor=\"#f4f4f4\"",
            "width=\"600\"",
            "align=\"center\"",
            "class=\"box\"",
            "style=\"padding: 20px\"",
            "cid:logo@x",
            "https://example.com/",
        ] {
            assert!(shown.contains(kept), "{kept} is missing from {shown}");
        }
        for gone in [
            "onmouseover",
            "<script",
            "alert",
            "tracker.example",
            "<form",
            "<input",
            "<iframe",
            "javascript",
        ] {
            assert!(!shown.contains(gone), "{gone} survived in {shown}");
        }
        assert!(styled_html(html, true).contains("https://tracker.example/p.gif"));
    }

    #[test]
    fn styling_for_the_web_view_names_nothing_to_fetch() {
        let html = "<style>@import url(\"https://a.example/x.css\"); @IMPORT 'https://b.example/y.css';\
            body { background: URL( 'https://c.example/p.png' ) no-repeat; color: #123 }\
            .a { background: u\\72l(https://d.example/p.png) }\
            .b { background-image: -webkit-image-set(\"https://e.example/p.png\" 1x) }\
            .c { background: url(cid:logo@x); font-family: \"Šećer\", serif }\
            .d { background: url(https://f.example/unfinished </style>\
            <table background=\"https://g.example/p.png\"><tr>\
            <td background=\"cid:tlo@x\" style=\"color: red; background: url('https://h.example/p.png')\">\
            Tekst</td></tr></table>";
        for allowed in [false, true] {
            let shown = styled_html(html, allowed);
            let lower = shown.to_ascii_lowercase();
            // What is left of an address is a path that leads nowhere.
            for gone in ["://", "@import", "image-set(", "background=\"g."] {
                assert!(!lower.contains(gone), "{gone} survived in {shown}");
            }
            assert_eq!(lower.matches("url(").count(), 1, "{shown}");
            for kept in [
                "color: #123",
                "url(cid:logo@x)",
                "font-family: \"Šećer\", serif",
                "background=\"cid:tlo@x\"",
                "color: red",
                "Tekst",
            ] {
                assert!(shown.contains(kept), "{kept} is missing from {shown}");
            }
        }
    }

    #[test]
    fn nonsense_yields_an_empty_result_instead_of_an_error() {
        assert_eq!(parse(b""), Parsed::default());
        let garbage = parse(&[0xFF, 0xFE, 0x00, 0x01, b'\n', b'\n', 0x80]);
        assert_eq!(garbage.subject, None);
        assert!(garbage.from.is_empty());
    }
}

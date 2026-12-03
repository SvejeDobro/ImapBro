//! ImapBro desktop application: browse and search an archive.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod account_view;
mod archive_view;
mod autostart;
mod avatar;
mod brand;
mod dialog;
mod discover;
mod driver;
mod folders;
mod i18n;
mod images;
mod instance;
mod jobs;
mod license_view;
mod log;
mod log_view;
mod page;
mod restore_view;
mod search_view;
mod settings;
mod settings_view;
mod theme;
mod transfer_view;
mod tray;
mod welcome;
mod when;

use driver::Spot as _;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::StreamExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::list::{List, ListDelegate, ListEvent, ListItem, ListState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::text::TextView;
use gpui_kit::component::tree::{TreeItem, TreeState, tree};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IndexPath, Sizable as _, Theme, TitleBar,
    h_resizable, resizable_panel,
};
use gpui_kit::*;
use imapbro_core::archive::{Account, ArchiveError};
use imapbro_core::message::{self, Person};
use imapbro_core::search::{Hit, Query};
use imapbro_core::transfer::ExportScope;
use imapbro_core::{Archive, ContentHash, error_chain, imap};

use crate::account_view::{AccountsEvent, AccountsView};
use crate::archive_view::{ArchiveEvent, ArchiveView};
use crate::folders::{FolderInfo, FolderNode};
use crate::i18n::t;
use crate::jobs::{JobUpdate, SyncStep};
use crate::license_view::{LicenseEvent, LicenseView};
use crate::log_view::{LogEvent, LogView};
use crate::restore_view::{RestoreEvent, RestoreView};
use crate::search_view::{SearchEvent, SearchView};
use crate::settings::{Settings, WindowPlace};
use crate::settings_view::{SettingsEvent, SettingsView};
use crate::transfer_view::{Selection, TransferEvent, TransferView};
use crate::welcome::{Welcome, WelcomeEvent};

/// Messages fetched from the archive per page of the list.
const PAGE: u32 = 200;
/// Most folders awaiting approval listed one by one.
const PENDING_SHOWN: usize = 6;
/// Most characters of a message's text shown in the preview.
const PREVIEW_CHARS: usize = 100_000;

type SharedArchive = Rc<RefCell<Archive>>;

fn local_time(unix_seconds: Option<i64>) -> String {
    unix_seconds
        .and_then(when::at)
        .map(|time| time.format(when::date_time_format()).to_string())
        .unwrap_or_default()
}

/// A date for the message list: without the year while it is this year's.
fn list_time(unix_seconds: Option<i64>, now: chrono::DateTime<chrono::FixedOffset>) -> String {
    use chrono::Datelike as _;
    unix_seconds
        .and_then(when::at)
        .map(|time| {
            let format = if time.year() == now.year() {
                when::short_date_time_format()
            } else {
                when::date_time_format()
            };
            time.format(format).to_string()
        })
        .unwrap_or_default()
}

fn readable_size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{} KB", bytes / 1_000),
        _ => format!("{:.1} MB", bytes as f64 / 1_000_000.0),
    }
}

/// An account as it is named everywhere: its name and the mailbox it is for.
fn account_label(account: &Account) -> String {
    if account.is_local() {
        // Imported mail: there is no mailbox to name.
        account.name.clone()
    } else if account.name.eq_ignore_ascii_case(&account.username) {
        account.username.clone()
    } else {
        format!("{} · {}", account.name, account.username)
    }
}

fn people(list: &[Person]) -> String {
    list.iter()
        .map(Person::display)
        .collect::<Vec<_>>()
        .join(", ")
}

/// A run of rows of the message list that belong to one month.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Month {
    /// Year and month; `None` gathers the messages without a date.
    when: Option<(i32, u32)>,
    /// The first row of the run, and how many rows it has.
    start: usize,
    len: usize,
}

/// Splits rows into runs by the month of their date, in the order they are
/// in. The list is sorted by date, so every month comes out as one run.
fn months(dates: impl Iterator<Item = Option<i64>>) -> Vec<Month> {
    use chrono::Datelike as _;
    let mut runs: Vec<Month> = Vec::new();
    for (row, date) in dates.enumerate() {
        let when = date
            .and_then(when::at)
            .map(|time| (time.year(), time.month()));
        match runs.last_mut() {
            Some(run) if run.when == when => run.len += 1,
            _ => runs.push(Month {
                when,
                start: row,
                len: 1,
            }),
        }
    }
    runs
}

/// A month as the list's headers name it.
fn month_label(when: Option<(i32, u32)>) -> String {
    let Some((year, month)) = when else {
        return t!("No date").to_owned();
    };
    let name = match month {
        1 => t!("January"),
        2 => t!("February"),
        3 => t!("March"),
        4 => t!("April"),
        5 => t!("May"),
        6 => t!("June"),
        7 => t!("July"),
        8 => t!("August"),
        9 => t!("September"),
        10 => t!("October"),
        11 => t!("November"),
        _ => t!("December"),
    };
    format!("{name} {year}")
}

/// What a click on `row` does to the rows that are marked: alone it marks
/// just that row, with Ctrl it adds or removes the row, with Shift it marks
/// everything from the row the marking started at.
fn mark(
    marked: &mut BTreeSet<usize>,
    anchor: &mut Option<usize>,
    row: usize,
    ctrl: bool,
    shift: bool,
) {
    match (*anchor, shift, ctrl) {
        (Some(from), true, _) => {
            if !ctrl {
                marked.clear();
            }
            marked.extend(from.min(row)..=from.max(row));
        }
        (_, _, true) => {
            if !marked.remove(&row) {
                marked.insert(row);
            }
            *anchor = Some(row);
        }
        _ => {
            marked.clear();
            marked.insert(row);
            *anchor = Some(row);
        }
    }
}

/// Whether it is time for a sync by the clock. `since_attempt` is how long
/// ago this window last started one, `since_logged` how long ago the last
/// one in the archive's log ended. An attempt counts even if it failed, so
/// that a server that is down is tried once per interval and not all the
/// time; before the first attempt the log decides, so that opening the app
/// does not sync an archive the command line synced a minute ago.
fn sync_is_due(
    since_attempt: Option<std::time::Duration>,
    since_logged: Option<std::time::Duration>,
    every: std::time::Duration,
) -> bool {
    match (since_attempt, since_logged) {
        (Some(attempt), _) => attempt >= every,
        (None, Some(logged)) => logged >= every,
        (None, None) => true,
    }
}

/// The message list: the rows of the current query, loaded a page at a time
/// and shown under a header for each month.
struct Messages {
    archive: SharedArchive,
    query: Query,
    rows: Vec<Hit>,
    total: u64,
    /// The months the rows fall into; the list's sections.
    months: Vec<Month>,
    /// The row that was clicked last; its message is the one shown.
    selected: Option<usize>,
    /// Every row that is marked, for what acts on several messages.
    marked: BTreeSet<usize>,
    /// The row a Shift-click marks from.
    anchor: Option<usize>,
    /// The row the pointer was on when the right button went down.
    right_clicked: Option<usize>,
}

impl Messages {
    fn new(archive: SharedArchive) -> Self {
        let mut messages = Self {
            archive,
            query: Query::default(),
            rows: Vec::new(),
            total: 0,
            months: Vec::new(),
            selected: None,
            marked: BTreeSet::new(),
            anchor: None,
            right_clicked: None,
        };
        messages.show(Query::default());
        messages
    }

    /// Replaces the list with the first page of a query's results.
    fn show(&mut self, query: Query) {
        {
            let archive = self.archive.borrow();
            self.total = archive.count(&query).unwrap_or(0);
            self.rows = archive.search(&query, PAGE, 0).unwrap_or_default();
        }
        self.query = query;
        self.selected = None;
        self.marked.clear();
        self.anchor = None;
        self.right_clicked = None;
        self.regroup();
    }

    /// Asks the archive again for what the list shows, after something
    /// other than this window changed it. As many rows as were loaded are
    /// loaded again, and what was selected and marked stays so, wherever
    /// those messages now are; a message that is gone is simply not there.
    fn reload(&mut self) {
        let hash_of = |rows: &[Hit], row: usize| rows.get(row).map(|hit| hit.hash);
        let selected = self.selected.and_then(|row| hash_of(&self.rows, row));
        let anchor = self.anchor.and_then(|row| hash_of(&self.rows, row));
        let marked: Vec<ContentHash> = self
            .marked
            .iter()
            .filter_map(|row| hash_of(&self.rows, *row))
            .collect();
        let loaded = (self.rows.len() as u32).max(PAGE);
        {
            let archive = self.archive.borrow();
            self.total = archive.count(&self.query).unwrap_or(0);
            self.rows = archive.search(&self.query, loaded, 0).unwrap_or_default();
        }
        let row_of = |hash: ContentHash| self.rows.iter().position(|hit| hit.hash == hash);
        self.selected = selected.and_then(row_of);
        self.anchor = anchor.and_then(row_of);
        self.marked = marked.into_iter().filter_map(row_of).collect();
        self.right_clicked = None;
        self.regroup();
    }

    fn regroup(&mut self) {
        self.months = months(self.rows.iter().map(|row| row.date));
    }

    /// The row of the list a position in its sections stands for.
    fn flat(&self, ix: IndexPath) -> Option<usize> {
        let month = self.months.get(ix.section)?;
        (ix.row < month.len).then_some(month.start + ix.row)
    }

    /// Where in the list's sections a row is.
    fn path(&self, row: usize) -> Option<IndexPath> {
        let section = self
            .months
            .iter()
            .position(|month| (month.start..month.start + month.len).contains(&row))?;
        Some(IndexPath::new(row - self.months[section].start).section(section))
    }

    /// The messages an action on "the selection" is about: the marked rows
    /// if `row` is one of several, else that row alone.
    fn acted_on(&self, row: usize) -> Vec<(ContentHash, String)> {
        let rows: Vec<usize> = if self.marked.len() > 1 && self.marked.contains(&row) {
            self.marked.iter().copied().collect()
        } else {
            vec![row]
        };
        rows.into_iter()
            .filter_map(|row| self.rows.get(row))
            .map(|hit| (hit.hash, hit.subject.clone().unwrap_or_default()))
            .collect()
    }

    fn load_next_page(&mut self) {
        let offset = self.rows.len() as u32;
        let more = self
            .archive
            .borrow()
            .search(&self.query, PAGE, offset)
            .unwrap_or_default();
        if more.is_empty() {
            // Nothing came back: stop asking.
            self.total = self.rows.len() as u64;
        }
        self.rows.extend(more);
        self.regroup();
    }
}

impl ListDelegate for Messages {
    type Item = ListItem;

    fn sections_count(&self, _: &App) -> usize {
        self.months.len().max(1)
    }

    fn items_count(&self, section: usize, _: &App) -> usize {
        self.months.get(section).map_or(0, |month| month.len)
    }

    fn render_section_header(
        &mut self,
        section: usize,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<impl IntoElement> {
        let month = self.months.get(section)?;
        Some(
            div()
                .h(px(28.))
                .px(px(14.))
                .flex()
                .items_center()
                .bg(cx.theme().secondary.opacity(0.45))
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.5))
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().muted_foreground)
                .child(month_label(month.when).to_uppercase()),
        )
    }

    /// Two lines per message, as mail programs list them: who and when, then
    /// what about, with a paper clip if something is attached.
    fn render_item(
        &mut self,
        ix: IndexPath,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<ListItem> {
        let flat = self.flat(ix)?;
        let row = self.rows.get(flat)?;
        let muted = cx.theme().muted_foreground;
        let sender = row
            .from
            .name
            .clone()
            .or_else(|| row.from.address.clone())
            .unwrap_or_default();
        let subject = match row.subject.as_deref() {
            Some(subject) if !subject.trim().is_empty() => subject.to_owned(),
            _ => t!("(no subject)").to_owned(),
        };
        driver::say("row", format!("{flat}|{sender}|{subject}"));
        let mut second = div().flex().items_center().gap_2().child(if row.unread {
            // Unread on the server at the last sync: darker and heavier, like
            // a mail program shows it.
            div()
                .flex_1()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .child(subject)
        } else {
            div().flex_1().truncate().text_color(muted).child(subject)
        });
        let mut first = div().flex().items_center().gap_2().child({
            let sender = div().flex_1().truncate().child(sender);
            if row.unread {
                sender.font_weight(FontWeight::BOLD)
            } else {
                sender.font_weight(FontWeight::MEDIUM)
            }
        });
        if row.unread {
            first = first.child(
                div()
                    .flex_none()
                    .size(px(8.))
                    .rounded_full()
                    .bg(cx.theme().primary),
            );
        }
        first = first.child(
            div()
                .flex_none()
                .text_xs()
                .text_color(muted)
                .child(list_time(row.date, when::now())),
        );
        if row.attachments > 0 {
            second = second.child(
                Icon::new(assets::IconName::Paperclip)
                    .xsmall()
                    .text_color(muted),
            );
        }
        Some(
            ListItem::new(flat)
                .selected(self.marked.contains(&flat))
                // The list itself draws only the row it has selected; the
                // other marked rows are tinted here.
                .bg(
                    if self.marked.contains(&flat) && self.selected != Some(flat) {
                        cx.theme().list_active
                    } else {
                        cx.theme().transparent
                    },
                )
                .h(px(54.))
                .py_0()
                .px(px(13.))
                .rounded_none()
                .border_b_1()
                // Lighter than the lines between the columns: rows are a
                // list, not a grid.
                .border_color(cx.theme().border.opacity(0.5))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .spot(format!("row:{flat}"))
                        .w_full()
                        .h_full()
                        .child(avatar::sender(
                            row.from.name.as_deref(),
                            row.from.address.as_deref(),
                            32.,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .text_sm()
                                .line_height(px(18.))
                                .child(first)
                                .child(second),
                        ),
                ),
        )
    }

    fn set_selected_index(
        &mut self,
        ix: Option<IndexPath>,
        window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) {
        self.selected = ix.and_then(|ix| self.flat(ix));
        match self.selected {
            Some(row) => {
                let keys = window.modifiers();
                mark(
                    &mut self.marked,
                    &mut self.anchor,
                    row,
                    keys.secondary(cx),
                    keys.shift,
                );
            }
            None => {
                self.marked.clear();
                self.anchor = None;
            }
        }
        cx.notify();
    }

    fn set_right_clicked_index(
        &mut self,
        ix: Option<IndexPath>,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) {
        self.right_clicked = ix.and_then(|ix| self.flat(ix));
        cx.notify();
    }

    fn has_more(&self, _: &App) -> bool {
        (self.rows.len() as u64) < self.total
    }

    fn load_more(&mut self, _: &mut Window, cx: &mut Context<ListState<Self>>) {
        self.load_next_page();
        cx.notify();
    }
}

/// Environment variable naming a directory attachments are saved to without
/// asking. For driving the app from a script; people get the save dialog.
const SAVE_DIR_VARIABLE: &str = "IMAPBRO_SAVE_DIR";

/// The message shown below the list.
struct Preview {
    /// The message in the archive; `None` if it could not be read.
    hash: Option<ContentHash>,
    /// The first sender's name and address, each if the message gives it.
    sender_name: Option<String>,
    sender_address: Option<String>,
    /// Every sender, as written out for printing.
    from: String,
    to: String,
    cc: String,
    date: String,
    subject: String,
    /// Name and decoded size of each attachment.
    attachments: Vec<(String, u64)>,
    text: SharedString,
    /// The sender's HTML, if the message has any.
    html: Option<SharedString>,
    /// Images that came inside the message, by Content-ID.
    images: Arc<HashMap<String, Arc<Image>>>,
    /// How many images the HTML wants from the internet. They are not loaded:
    /// fetching them tells the sender that and when the message was opened.
    remote_images: usize,
    /// Whether the user asked for this message's internet images.
    remote_allowed: bool,
    /// The internet images fetched since, by the address the message gives.
    remote: Arc<HashMap<String, Arc<Image>>>,
    /// The message's own images as it carried them, for the web view:
    /// address (`cid:…`), content type, bytes.
    inline: Vec<(String, String, Vec<u8>)>,
    /// The fetched internet images as they arrived, for the web view.
    remote_raw: Vec<(String, &'static str, Vec<u8>)>,
    view: BodyView,
    /// The header block as it was written.
    headers: SharedString,
    /// The whole message as text; read when first asked for.
    source: Option<SharedString>,
    /// When the archive first got the message.
    archived: String,
    /// The folders the message is or was in.
    places: Vec<String>,
}

/// What the lower part of the preview shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BodyView {
    /// The message as its sender laid it out.
    Original,
    Text,
    Headers,
    Source,
}

/// Most characters of a message's source shown.
const SOURCE_CHARS: usize = 300_000;

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let mut group = [0u8; 3];
        group[..chunk.len()].copy_from_slice(chunk);
        let bits = u32::from_be_bytes([0, group[0], group[1], group[2]]);
        for digit in 0..4 {
            if digit <= chunk.len() {
                out.push(ALPHABET[((bits >> (18 - 6 * digit)) & 0x3F) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// An image source that shows nothing, for images that are not to be loaded.
fn no_image() -> ImageSource {
    ImageSource::Image(Arc::new(Image::empty()))
}

/// The content type to serve a fetched picture as.
fn mime_of(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "image/png",
        ImageFormat::Jpeg => "image/jpeg",
        ImageFormat::Gif => "image/gif",
        ImageFormat::Webp => "image/webp",
        ImageFormat::Bmp => "image/bmp",
        ImageFormat::Svg => "image/svg+xml",
        ImageFormat::Tiff => "image/tiff",
        _ => "application/octet-stream",
    }
}

fn image_format(content_type: &str) -> Option<ImageFormat> {
    match content_type {
        "image/png" => Some(ImageFormat::Png),
        "image/jpeg" | "image/jpg" | "image/pjpeg" => Some(ImageFormat::Jpeg),
        "image/gif" => Some(ImageFormat::Gif),
        "image/webp" => Some(ImageFormat::Webp),
        "image/bmp" => Some(ImageFormat::Bmp),
        "image/svg+xml" => Some(ImageFormat::Svg),
        "image/tiff" => Some(ImageFormat::Tiff),
        _ => None,
    }
}

/// Counts the images an HTML body would fetch over the network.
fn count_remote_images(html: &str) -> usize {
    images::remote_image_urls(html).len()
}

/// Environment variable that keeps the app from launching other programs,
/// so that a script can open an attachment without a viewer popping up.
const NO_OPEN_VARIABLE: &str = "IMAPBRO_NO_OPEN";

fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default()
}

/// The short label and colour that say what kind of file an attachment is,
/// the way mail programs mark them: PDF red, spreadsheets green, and so on.
fn file_badge(name: &str) -> (String, u32) {
    let extension = extension(name);
    let (label, colour) = match extension.as_str() {
        "pdf" => ("PDF", 0xD93025),
        "doc" | "docx" | "odt" | "rtf" => ("DOC", 0x2B579A),
        "xls" | "xlsx" | "ods" => ("XLS", 0x217346),
        "csv" => ("CSV", 0x217346),
        "ppt" | "pptx" | "odp" => ("PPT", 0xC43E1C),
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "svg" | "heic" => {
            ("IMG", 0x8E44AD)
        }
        "zip" | "rar" | "7z" | "gz" | "tar" | "bz2" => ("ZIP", 0xB7791F),
        "mp3" | "wav" | "ogg" | "m4a" | "flac" => ("AUD", 0x00838F),
        "mp4" | "mov" | "avi" | "mkv" | "webm" => ("VID", 0x00838F),
        "xml" => ("XML", 0x546E7A),
        "html" | "htm" => ("HTML", 0x546E7A),
        "json" => ("JSON", 0x546E7A),
        "txt" | "md" | "log" => ("TXT", 0x616161),
        "eml" | "msg" => ("MAIL", 0x1565C0),
        "exe" | "msi" | "bat" | "cmd" | "ps1" | "vbs" | "scr" | "com" | "lnk" | "jar" => {
            ("EXE", 0x8B0000)
        }
        _ => ("", 0x757575),
    };
    if !label.is_empty() {
        return (label.to_owned(), colour);
    }
    // An unknown kind is marked with its own extension, if it has a short one.
    let own: String = extension.chars().take(4).collect::<String>().to_uppercase();
    let plain = own
        .chars()
        .all(|character| character.is_ascii_alphanumeric());
    (
        if own.is_empty() || !plain {
            "FILE".to_owned()
        } else {
            own
        },
        colour,
    )
}

/// Whether a click may hand the file straight to the program that shows it.
/// Only kinds of file that are documents, pictures or media: anything that
/// can run, install or script something is saved instead, and looked at by
/// the user first.
fn opens_directly(name: &str) -> bool {
    matches!(
        extension(name).as_str(),
        "pdf"
            | "txt"
            | "csv"
            | "rtf"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ppt"
            | "pptx"
            | "odt"
            | "ods"
            | "odp"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "bmp"
            | "webp"
            | "tif"
            | "tiff"
            | "mp3"
            | "wav"
            | "m4a"
            | "mp4"
            | "mov"
    )
}

/// Where attachments opened with a click are written; emptied at start-up.
fn opened_attachments_dir() -> PathBuf {
    std::env::temp_dir().join("ImapBro").join("privici")
}

/// Marks a file as having come from the internet, as browsers and mail
/// programs do on Windows. Office then opens it in Protected View and Windows
/// warns before running it. Does nothing where the file system cannot hold it.
fn mark_as_downloaded(path: &Path) {
    if cfg!(windows) {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        let _ = std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
}

/// A file name that is safe to create: no path parts, no reserved characters.
fn safe_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|character| match character {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            other if other.is_control() => '_',
            other => other,
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').to_owned();
    if cleaned.is_empty() {
        t!("attachment").to_owned()
    } else {
        cleaned
    }
}

/// Where the save dialog starts: the user's Downloads folder, if there is one.
fn downloads_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|home| PathBuf::from(home).join("Downloads"))
        .filter(|downloads| downloads.is_dir())
        .unwrap_or_else(std::env::temp_dir)
}

/// What the tree's selection narrows the list to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Place {
    account: Option<i64>,
    folder: Option<i64>,
}

impl Place {
    fn tree_id(self) -> String {
        match (self.account, self.folder) {
            (Some(account), Some(folder)) => format!("folder:{account}:{folder}"),
            (Some(account), None) => format!("account:{account}"),
            _ => "all".to_owned(),
        }
    }

    fn from_tree_id(id: &str) -> Self {
        let mut parts = id.split(':');
        let kind = parts.next();
        let mut number = || parts.next().and_then(|part| part.parse().ok());
        match kind {
            Some("account") => Self {
                account: number(),
                folder: None,
            },
            Some("folder") => Self {
                account: number(),
                folder: number(),
            },
            // A level that only groups folders stands for its account.
            Some("group") => Self {
                account: number(),
                folder: None,
            },
            _ => Self::default(),
        }
    }
}

/// A folder found on the server that the user has not decided about.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingFolder {
    id: i64,
    /// Account and folder name.
    label: SharedString,
}

fn pending_folders(archive: &Archive) -> Vec<PendingFolder> {
    let mut pending = Vec::new();
    for account in archive.accounts().unwrap_or_default() {
        for folder in archive.folders(account.id).unwrap_or_default() {
            if !folder.decided && folder.gone_at.is_none() {
                pending.push(PendingFolder {
                    id: folder.id,
                    label: format!(
                        "{} / {}",
                        account_label(&account),
                        imap::display_name(&folder.path)
                    )
                    .into(),
                });
            }
        }
    }
    pending
}

/// How one account is doing in the sync that is running or has just run.
#[derive(Debug, Clone, PartialEq)]
struct SyncRow {
    account: i64,
    label: SharedString,
    state: SyncState,
    /// The folder being fetched, or the last one that was.
    folder: SharedString,
    /// Progress within that folder.
    fetched: u64,
    to_fetch: u64,
    /// Messages that folder holds on the server.
    in_folder: u64,
    /// Messages on the server in the folders this sync has been through.
    checked: u64,
    /// Messages archived for the account in this sync.
    new: u64,
}

#[derive(Debug, Clone, PartialEq)]
enum SyncState {
    Waiting,
    Running,
    Done,
    /// Not synced: ImapBro Home has no place for the mailbox.
    PassedOver,
    /// The user paused the sync before this account was done.
    Paused,
    Failed(SharedString),
}

/// What the window shows when it opens, from the command line.
#[derive(Debug, Default, Clone)]
struct Start {
    /// Text to put in the search box.
    search: Option<String>,
    /// Row of the list to open.
    select: Option<usize>,
    /// Windows started the app, not the user (`autostart.rs`).
    background: bool,
}

struct MainView {
    /// The archive, open for reading. Jobs write through their own handle.
    archive: SharedArchive,
    dir: PathBuf,
    title: SharedString,
    tree: Entity<TreeState>,
    /// How each row of the tree is drawn, by the row's id.
    tree_rows: TreeRows,
    /// The accounts whose folders are shown; remembered between runs.
    expanded: BTreeSet<i64>,
    list: Entity<ListState<Messages>>,
    /// The message the user is being asked about deleting, with its subject.
    confirm_delete: Option<(Vec<ContentHash>, SharedString)>,
    /// The web view that shows a message as its sender laid it out; `None`
    /// where the system has none, and the message is then drawn the simple
    /// way.
    page: Option<page::MessagePage>,
    /// The web view has stepped aside for a menu drawn over it.
    page_covered: bool,
    _links: Task<()>,
    search: Entity<InputState>,
    place: Place,
    preview: Option<Preview>,
    /// Shown instead of the result count when the query cannot be read.
    problem: Option<SharedString>,
    /// The restore screen, while it is open in place of the list.
    restore: Option<Entity<RestoreView>>,
    _restore_subscription: Option<Subscription>,
    /// The accounts screen, while it is open over the window.
    account_form: Option<Entity<AccountsView>>,
    _account_subscription: Option<Subscription>,
    /// The archive screen, while it is open over the window.
    archive_view: Option<Entity<ArchiveView>>,
    _archive_subscription: Option<Subscription>,
    /// The settings screen, while it is open over the window.
    settings_view: Option<Entity<SettingsView>>,
    _settings_subscription: Option<Subscription>,
    /// The sync log, while it is open over the window.
    log_view: Option<Entity<LogView>>,
    _log_subscription: Option<Subscription>,
    /// The advanced search, while it is open over the window.
    search_view: Option<Entity<SearchView>>,
    _search_subscription: Option<Subscription>,
    /// The license screen, while it is open over the window.
    license_view: Option<Entity<LicenseView>>,
    _license_subscription: Option<Subscription>,
    /// The edition this computer runs, as last read; "About" shows it.
    edition: imapbro_core::license::State,
    /// The "About" card is open over the window.
    about: bool,
    /// The import and export screen, while it is open over the window.
    transfer: Option<Entity<TransferView>>,
    _transfer_subscription: Option<Subscription>,
    /// Folders on the server waiting for the user's yes or no.
    pending: Vec<PendingFolder>,
    /// Whether a job is changing the archive right now.
    working: bool,
    /// What the running job is doing, or how the last one ended.
    job_status: Option<SharedString>,
    /// What went wrong in the running or last job.
    job_problems: Vec<SharedString>,
    /// The accounts of the running or last sync, for the progress panel.
    sync_rows: Vec<SyncRow>,
    /// Whether the progress panel is shown.
    sync_shown: bool,
    /// How the last sync ended, while that is still what the bar says; the
    /// bar then leads to the accounts' own results.
    sync_summary: Option<SharedString>,
    /// Stops the running sync when set.
    sync_cancel: Option<Arc<AtomicBool>>,
    /// Which accounts the sync that runs, or the one that is paused, is of.
    sync_only: Option<i64>,
    /// The user asked the running sync to pause; it does after the batch
    /// it is on.
    sync_pausing: bool,
    /// A sync is paused: it goes on when the user says so, and until then
    /// none starts by the clock.
    sync_paused: bool,
    /// When the last sync of any account ended, for the toolbar.
    last_sync: Option<i64>,
    /// When a sync was last started in this window, by hand or by the clock.
    last_sync_attempt: Option<std::time::Instant>,
    _auto_sync: Task<()>,
    /// What the archive's database said of itself when this window last
    /// read it; another value means something else has written since.
    archive_version: i64,
    _follow: Task<()>,
    _job: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl MainView {
    /// Tells the test driver what the window shows.
    fn report(&self, cx: &App) {
        if !cfg!(feature = "test-driver") {
            return;
        }
        let list = self.list.read(cx).delegate();
        driver::say("working", if self.working { "yes" } else { "no" });
        driver::say("search", self.search.read(cx).value());
        driver::say("messages", list.total.to_string());
        driver::say("marked", list.marked.len().to_string());
        if let Some(selected) = list.selected {
            driver::say("selected", selected.to_string());
        }
        if let Some(status) = &self.job_status {
            driver::say("status", status);
        }
        for problem in &self.job_problems {
            driver::say("problem", problem);
        }
        if let Some(problem) = &self.problem {
            driver::say("search-problem", problem);
        }
        if let Some(preview) = &self.preview {
            driver::say("open", &preview.subject);
            driver::say("open-from", &preview.from);
            driver::say("open-to", &preview.to);
            driver::say("open-remote-images", preview.remote_images.to_string());
            driver::say("open-view", format!("{:?}", preview.view));
            driver::say("open-text", &preview.text);
            for place in &preview.places {
                driver::say("open-place", place);
            }
            for (name, size) in &preview.attachments {
                let click = if opens_directly(name) { "open" } else { "save" };
                driver::say("open-file", format!("{name}|{size}|{click}"));
            }
            match preview.view {
                BodyView::Headers => driver::say("open-shown", &preview.headers),
                BodyView::Source => {
                    driver::say(
                        "open-shown",
                        preview.source.as_ref().unwrap_or(&preview.headers),
                    );
                }
                BodyView::Original | BodyView::Text => {}
            }
            // What the web view was handed, when it is what shows the message.
            #[cfg(feature = "test-driver")]
            if self.shows_page()
                && preview.view == BodyView::Original
                && preview.html.is_some()
                && let Some(page) = &self.page
            {
                let (html, pictures) = page.shown();
                driver::say("page", html);
                driver::say("page-pictures", pictures.to_string());
            }
        }
        for folder in &self.pending {
            driver::say("pending", &folder.label);
        }
        for row in &self.sync_rows {
            driver::say(
                "sync-row",
                format!("{}|{:?}|{}", row.label, row.state, row.new),
            );
            driver::say(
                "sync-count",
                format!(
                    "{}|{}|{}|{}",
                    row.label, row.checked, row.in_folder, row.to_fetch
                ),
            );
        }
        let over = [
            ("sync", self.sync_shown),
            ("restore", self.restore.is_some()),
            ("accounts", self.account_form.is_some()),
            ("archive", self.archive_view.is_some()),
            ("settings", self.settings_view.is_some()),
            ("log", self.log_view.is_some()),
            ("search", self.search_view.is_some()),
            ("license", self.license_view.is_some()),
            ("about", self.about),
            ("transfer", self.transfer.is_some()),
            ("delete", self.confirm_delete.is_some()),
        ];
        for (name, _) in over.iter().filter(|(_, open)| *open) {
            driver::say("over", name);
        }
    }

    fn new(
        archive: Archive,
        dir: PathBuf,
        title: SharedString,
        start: Start,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let expanded = Settings::load().archive(&dir).expanded_accounts.clone();
        let (items, rows) = tree_items(&archive, &expanded);
        let pending = pending_folders(&archive);
        let archive: SharedArchive = Rc::new(RefCell::new(archive));
        let tree = cx.new(|cx| TreeState::new(cx).items(items));
        let list = cx
            .new(|cx| ListState::new(Messages::new(archive.clone()), window, cx).searchable(false));
        let search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!(
                    "Search: invoice from:ivan has:attachment since:1.1.2026"
                ))
                .default_value(start.search.clone().unwrap_or_default())
        });

        let subscriptions = vec![
            cx.subscribe_in(&search, window, |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.refresh_list(cx);
                }
            }),
            cx.subscribe_in(&list, window, |this, _, event: &ListEvent, _, cx| {
                if let ListEvent::Select(ix) | ListEvent::Confirm(ix) = event
                    && let Some(row) = this.list.read(cx).delegate().flat(*ix)
                {
                    this.open_message(row, cx);
                }
            }),
        ];

        // Links clicked in the web view arrive here and open in the
        // system browser; the web view itself goes nowhere.
        let (link_sender, mut clicked) = futures::channel::mpsc::unbounded::<String>();
        let page = page::MessagePage::new(settings::web_data_dir(), link_sender, window, cx)
            .inspect_err(|error| {
                // No WebView2 on this machine, or it will not start: the
                // app works without it, and says so where messages are read.
                eprintln!("{error}; messages are drawn the simple way");
                log::problem(
                    "web view",
                    &format!("{error}; messages are drawn the simple way"),
                );
            })
            .ok();
        let links = cx.spawn(async move |_, cx| {
            while let Some(url) = clicked.next().await {
                let lower = url.to_ascii_lowercase();
                let known = ["http://", "https://", "mailto:"]
                    .iter()
                    .any(|scheme| lower.starts_with(scheme));
                if known && std::env::var_os(NO_OPEN_VARIABLE).is_none() {
                    cx.update(|cx| cx.open_url(&url));
                }
            }
        });

        let mut view = Self {
            archive,
            dir,
            title,
            tree,
            tree_rows: Rc::new(rows),
            expanded,
            list,
            confirm_delete: None,
            page,
            page_covered: false,
            _links: links,
            search,
            place: Place::default(),
            preview: None,
            problem: None,
            restore: None,
            _restore_subscription: None,
            account_form: None,
            _account_subscription: None,
            archive_view: None,
            _archive_subscription: None,
            settings_view: None,
            _settings_subscription: None,
            log_view: None,
            _log_subscription: None,
            search_view: None,
            _search_subscription: None,
            license_view: None,
            _license_subscription: None,
            edition: imapbro_core::license::state(),
            about: false,
            transfer: None,
            _transfer_subscription: None,
            pending,
            working: false,
            job_status: None,
            job_problems: Vec::new(),
            sync_rows: Vec::new(),
            sync_shown: false,
            sync_summary: None,
            sync_cancel: None,
            sync_only: None,
            sync_pausing: false,
            sync_paused: false,
            last_sync: None,
            last_sync_attempt: None,
            _auto_sync: Self::watch_the_clock(cx),
            archive_version: 0,
            _follow: Self::watch_the_archive(cx),
            _job: None,
            _subscriptions: subscriptions,
        };
        view.last_sync = view.read_last_sync();
        if log::crashed_last_time() {
            view.job_status = Some(t!("ImapBro closed unexpectedly the last time it ran.").into());
            view.job_problems.push(
                t!(
                    "What happened is written in {path}",
                    path = log::file().display()
                )
                .into(),
            );
        }
        if start.search.is_some() {
            view.refresh_list(cx);
        }
        if Settings::load().archive(&view.dir).sync_on_start {
            view.start_sync(None, true, cx);
        }
        view.check_license(cx);
        if let Some(row) = start.select {
            view.list.update(cx, |list, cx| {
                let path = list.delegate().path(row);
                list.set_selected_index(path, window, cx)
            });
            view.open_message(row, cx);
        }
        view
    }

    /// When the newest sync in the archive's log ended.
    fn read_last_sync(&self) -> Option<i64> {
        let newest = self.archive.borrow().sync_runs(1).unwrap_or_default();
        newest.first().map(|run| run.finished_at)
    }

    /// Looks every half a minute whether it is time for a sync nobody has to
    /// ask for.
    fn watch_the_clock(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(30))
                    .await;
                let alive = this.update(cx, |this, cx| this.sync_if_due(cx));
                if alive.is_err() {
                    break;
                }
            }
        })
    }

    /// Looks every few seconds whether something else has changed the
    /// archive: another window on it, or the command line.
    fn watch_the_archive(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(2))
                    .await;
                let alive = this.update(cx, |this, cx| this.follow_the_archive(cx));
                if alive.is_err() {
                    break;
                }
            }
        })
    }

    /// Shows what something else wrote to the archive since this window
    /// last read it. The message being read stays open, and the selection
    /// stays on its messages: the user did nothing to lose either. A job
    /// of this window shows its own results when it ends.
    fn follow_the_archive(&mut self, cx: &mut Context<Self>) {
        if self.working {
            return;
        }
        let Ok(version) = self.archive.borrow().data_version() else {
            return;
        };
        if version == self.archive_version {
            return;
        }
        self.archive_version = version;
        self.reload_folders(cx);
        self.list.update(cx, |list, cx| {
            list.delegate_mut().reload();
            cx.notify();
        });
        // A message deleted elsewhere cannot stay on the screen.
        let gone = self
            .preview
            .as_ref()
            .and_then(|preview| preview.hash)
            .is_some_and(|hash| !self.archive.borrow().has_message(&hash).unwrap_or(true));
        if gone {
            self.preview = None;
        }
        cx.notify();
    }

    /// Whether a screen is open over the window.
    fn screen_is_open(&self) -> bool {
        self.restore.is_some()
            || self.account_form.is_some()
            || self.archive_view.is_some()
            || self.settings_view.is_some()
            || self.log_view.is_some()
            || self.search_view.is_some()
            || self.license_view.is_some()
            || self.about
            || self.transfer.is_some()
            || self.confirm_delete.is_some()
    }

    /// Starts the sync the icon in the notification area asks for, the
    /// window perhaps put away: as from the button, but with the band only
    /// and no screen. `false` if a sync cannot start now, with a job under
    /// way, a sync paused or a screen open; the window then comes up, so
    /// that the user sees what is in the way.
    fn sync_from_the_tray(&mut self, cx: &mut Context<Self>) -> bool {
        if self.working || self.sync_paused || self.screen_is_open() {
            return false;
        }
        self.start_sync(None, false, cx);
        self.sync_shown = false;
        cx.notify();
        true
    }

    /// Starts a sync if the user asked for one this often and the last one
    /// is that long ago. Not while a screen is open over the window: the user
    /// is in the middle of something that changes the archive too.
    fn sync_if_due(&mut self, cx: &mut Context<Self>) {
        // A sync the user paused waits for the user, not for the clock.
        if self.working || self.sync_paused || self.screen_is_open() {
            return;
        }
        let Some(minutes) = Settings::load().archive(&self.dir).auto_sync_minutes else {
            return;
        };
        let every = std::time::Duration::from_secs(u64::from(minutes.max(1)) * 60);
        // Counted from the last sync this window started, or failing that
        // from the last one in the archive's log, whoever ran it.
        let since_attempt = self.last_sync_attempt.map(|at| at.elapsed());
        let since_logged = self.last_sync.map(|at| {
            let ago = imapbro_core::archive::now().saturating_sub(at).max(0);
            std::time::Duration::from_secs(ago as u64)
        });
        if sync_is_due(since_attempt, since_logged, every) {
            self.start_sync(None, true, cx);
        }
    }

    /// Fetches new mail for every account, or for one, in the background.
    fn start_sync(&mut self, only: Option<i64>, automatic: bool, cx: &mut Context<Self>) {
        if self.working {
            return;
        }
        // A sync nobody asked for does not interrupt to say that another
        // window or the command line is writing: it waits for its next
        // turn, by which time that one has likely synced for it.
        if automatic && Archive::in_use(&self.dir) {
            return;
        }
        self.last_sync_attempt = Some(std::time::Instant::now());
        self.working = true;
        self.job_status = Some(t!("Archiving mail…").into());
        tray::describe(Some(t!("Archiving mail…")), cx);
        self.job_problems.clear();
        self.sync_rows = self
            .archive
            .borrow()
            .accounts()
            .unwrap_or_default()
            .iter()
            // A local account has no server; the sync passes it by.
            .filter(|account| !account.is_local())
            .filter(|account| only.is_none_or(|only| only == account.id))
            .map(|account| SyncRow {
                account: account.id,
                label: account_label(account).into(),
                state: SyncState::Waiting,
                folder: SharedString::default(),
                fetched: 0,
                to_fetch: 0,
                in_folder: 0,
                checked: 0,
                new: 0,
            })
            .collect();
        // A sync never takes the window: mail can be read and searched
        // while it runs. The band at the bottom says that it does, and a
        // click on it shows how far each account is.
        // A sync the user starts shows its screen, which can be put away;
        // one that starts by itself shows only the band.
        self.sync_shown = !automatic;
        self.sync_summary = None;
        self.sync_only = only;
        self.sync_pausing = false;
        self.sync_paused = false;
        let job = jobs::spawn_sync(self.dir.clone(), only);
        self.sync_cancel = Some(job.cancel);
        let mut updates = job.updates;
        self._job = Some(cx.spawn(async move |this, cx| {
            while let Some(update) = updates.next().await {
                let delivered = this.update(cx, |this, cx| this.job_update(update, cx));
                if delivered.is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    /// Asks the running sync to pause. It stops after the batch it is on;
    /// what it fetched is kept, and it goes on from there when resumed.
    fn pause_sync(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = &self.sync_cancel
            && self.working
            && !cancel.load(Ordering::Relaxed)
        {
            cancel.store(true, Ordering::Relaxed);
            self.sync_pausing = true;
            cx.notify();
        }
    }

    /// Goes on with the paused sync, keeping its screen as it was: open
    /// or put away.
    fn resume_sync(&mut self, cx: &mut Context<Self>) {
        if !self.sync_paused || self.working {
            return;
        }
        let shown = self.sync_shown;
        self.start_sync(self.sync_only, false, cx);
        self.sync_shown = shown;
    }

    /// Notes a step of the running sync on its account's row.
    fn sync_step(&mut self, step: SyncStep) {
        let account = match &step {
            SyncStep::AccountStarted { account }
            | SyncStep::Folder { account, .. }
            | SyncStep::FolderDone { account, .. }
            | SyncStep::AccountFailed { account, .. }
            | SyncStep::AccountPassedOver { account }
            | SyncStep::AccountDone { account } => *account,
        };
        let Some(row) = self.sync_rows.iter_mut().find(|row| row.account == account) else {
            return;
        };
        match step {
            SyncStep::AccountStarted { .. } => row.state = SyncState::Running,
            SyncStep::Folder {
                folder,
                fetched,
                to_fetch,
                in_folder,
                ..
            } => {
                row.folder = folder.into();
                row.fetched = fetched;
                row.to_fetch = to_fetch;
                row.in_folder = in_folder;
            }
            SyncStep::FolderDone {
                folder,
                new,
                in_folder,
                ..
            } => {
                row.folder = folder.into();
                row.new += new;
                row.checked += in_folder;
                row.in_folder = 0;
                row.fetched = 0;
                row.to_fetch = 0;
            }
            SyncStep::AccountFailed { error, .. } => row.state = SyncState::Failed(error.into()),
            SyncStep::AccountPassedOver { .. } => row.state = SyncState::PassedOver,
            SyncStep::AccountDone { .. } => {
                // A failed account stays marked as failed.
                if row.state == SyncState::Running {
                    row.state = SyncState::Done;
                }
            }
        }
    }

    /// The panel that shows how each account's sync is going.
    fn render_sync_panel(&self, cx: &mut Context<Self>) -> Option<dialog::Frame> {
        if !self.sync_shown || self.sync_rows.is_empty() {
            return None;
        }
        let muted = cx.theme().muted_foreground;
        let stopping = self
            .sync_cancel
            .as_ref()
            .is_some_and(|cancel| cancel.load(Ordering::Relaxed));
        let done = self
            .sync_rows
            .iter()
            .filter(|row| row.state == SyncState::Done)
            .count();
        let mut rows = div().flex().flex_col().gap_2().text_sm();
        for row in &self.sync_rows {
            let (state, colour, percent) = match &row.state {
                SyncState::Waiting => (t!("waiting").to_owned(), muted, 0.),
                SyncState::Running if row.to_fetch > 0 => (
                    t!(
                        "{folder} — new: {fetched} of {total} · in the folder: {count}",
                        fetched = row.fetched,
                        total = row.to_fetch,
                        count = row.in_folder,
                        folder = row.folder
                    ),
                    cx.theme().foreground,
                    row.fetched as f32 * 100. / row.to_fetch as f32,
                ),
                SyncState::Running if row.folder.is_empty() => {
                    (t!("connecting…").to_owned(), cx.theme().foreground, 0.)
                }
                SyncState::Running => (
                    t!("{folder} — checking", folder = row.folder),
                    cx.theme().foreground,
                    0.,
                ),
                SyncState::Done => (t!("done").to_owned(), muted, 100.),
                SyncState::PassedOver => (
                    t!("not archived: beyond the mailboxes of ImapBro Home").to_owned(),
                    cx.theme().warning,
                    0.,
                ),
                SyncState::Paused if row.to_fetch > 0 => (
                    t!(
                        "paused at {folder} — {fetched} of {total}",
                        fetched = row.fetched,
                        total = row.to_fetch,
                        folder = row.folder
                    ),
                    muted,
                    row.fetched as f32 * 100. / row.to_fetch as f32,
                ),
                SyncState::Paused => (t!("paused").to_owned(), muted, 0.),
                SyncState::Failed(error) => {
                    (t!("error: {error}", error = error), cx.theme().red, 0.)
                }
            };
            rows = rows.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_3()
                    .py_2()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(dialog::edge(cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .truncate()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(row.label.clone()),
                            )
                            .child(div().flex_none().text_xs().text_color(muted).child(t!(
                                "messages checked: {count} · new: {new}",
                                count = row.checked,
                                new = row.new
                            ))),
                    )
                    .child(
                        Progress::new(SharedString::from(format!("sync-{}", row.account)))
                            .color(cx.theme().green)
                            .value(percent),
                    )
                    // An error is read whole; the rest fits a line.
                    .child(if matches!(row.state, SyncState::Failed(_)) {
                        div().text_xs().text_color(colour).child(state)
                    } else {
                        div().text_xs().text_color(colour).truncate().child(state)
                    }),
            );
        }
        // The cross only puts the screen away: a sync that is running goes
        // on, and the bar at the bottom of the window says how far it is.
        let hide = cx.listener(|this: &mut Self, _: &ClickEvent, _, cx| {
            this.sync_shown = false;
            cx.notify();
        });
        let frame = dialog::frame(
            "sync",
            dialog::Width::M,
            assets::IconName::HardDriveDownload,
            t!("Archiving mail"),
        )
        .on_close(hide)
        .body(rows)
        .note(t!(
            "accounts done: {done} of {total}",
            done = done,
            total = self.sync_rows.len()
        ));
        Some(if self.working {
            let pausing = self.sync_pausing;
            frame
                .action(driver::named(
                    "sync-cancel",
                    Button::new("sync-cancel")
                        .outline()
                        .icon(Icon::new(assets::IconName::Square))
                        .label(if stopping && !pausing {
                            t!("Stopping…")
                        } else {
                            t!("Stop")
                        })
                        .disabled(stopping)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(cancel) = &this.sync_cancel {
                                cancel.store(true, Ordering::Relaxed);
                            }
                            cx.notify();
                        })),
                ))
                .action(driver::named(
                    "sync-pause",
                    Button::new("sync-pause")
                        .outline()
                        .icon(assets::IconName::Pause)
                        .label(if pausing {
                            t!("Pausing…")
                        } else {
                            t!("Pause")
                        })
                        .disabled(stopping)
                        .on_click(cx.listener(|this, _, _, cx| this.pause_sync(cx))),
                ))
                // The sync goes on behind the band at the bottom.
                .action(driver::named(
                    "sync-minimize",
                    Button::new("sync-minimize")
                        .primary()
                        .icon(assets::IconName::Minimize2)
                        .label(t!("Minimize"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sync_shown = false;
                            cx.notify();
                        })),
                ))
        } else if self.sync_paused {
            frame
                .action(driver::named(
                    "sync-hide",
                    Button::new("sync-hide")
                        .outline()
                        .icon(Icon::new(assets::IconName::X))
                        .label(t!("Close"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sync_shown = false;
                            cx.notify();
                        })),
                ))
                .action(driver::named(
                    "sync-resume",
                    Button::new("sync-resume")
                        .primary()
                        .icon(assets::IconName::Play)
                        .label(t!("Resume"))
                        .on_click(cx.listener(|this, _, _, cx| this.resume_sync(cx))),
                ))
        } else {
            frame.action(driver::named(
                "sync-hide",
                Button::new("sync-hide")
                    .primary()
                    .icon(Icon::new(assets::IconName::X))
                    .label(t!("Close"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.sync_shown = false;
                        cx.notify();
                    })),
            ))
        })
    }

    /// Opens the restore screen, starting from what is selected in the tree.
    fn open_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.working || self.restore.is_some() {
            return;
        }
        let (accounts, folders, folder) = {
            let archive = self.archive.borrow();
            let accounts = archive.accounts().unwrap_or_default();
            let mut folders: HashMap<i64, Vec<FolderNode>> = HashMap::new();
            let mut folder = None;
            for account in &accounts {
                // A folder nothing was archived from has nothing to
                // restore; the levels above those that have stay.
                let nodes = folders::with_mail(account_folders(&archive, account.id, Listed::Held));
                if let Some(chosen) = nodes
                    .iter()
                    .find(|node| node.id.is_some() && node.id == self.place.folder)
                {
                    folder = Some(chosen.path.clone());
                }
                folders.insert(account.id, nodes);
            }
            (accounts, folders, folder)
        };
        let dir = self.dir.clone();
        let account = self.place.account;
        let view =
            cx.new(|cx| RestoreView::new(dir, accounts, folders, account, folder, window, cx));
        self._restore_subscription =
            Some(cx.subscribe(&view, |this, _, event: &RestoreEvent, cx| {
                match event {
                    RestoreEvent::Closed => {
                        this.restore = None;
                        this._restore_subscription = None;
                    }
                    RestoreEvent::Restored => this.reload_folders(cx),
                }
                cx.notify();
            }));
        self.restore = Some(view);
        cx.notify();
    }

    /// Opens the log of syncs, as it is now.
    fn open_log(&mut self, cx: &mut Context<Self>) {
        if self.log_view.is_some() {
            return;
        }
        let view = cx.new(|_| LogView::new(&self.archive));
        self._log_subscription = Some(cx.subscribe(&view, |this, _, event: &LogEvent, cx| {
            let LogEvent::Closed = event;
            this.log_view = None;
            this._log_subscription = None;
            cx.notify();
        }));
        self.log_view = Some(view);
        cx.notify();
    }

    /// Opens the license screen: the edition, and where a key is entered.
    fn open_license(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.license_view.is_some() {
            return;
        }
        let dir = self.dir.clone();
        let archive = self.archive.clone();
        let view = cx.new(|cx| LicenseView::new(dir, archive, window, cx));
        self._license_subscription =
            Some(cx.subscribe(&view, |this, _, event: &LicenseEvent, cx| {
                match event {
                    LicenseEvent::Closed => {
                        this.license_view = None;
                        this._license_subscription = None;
                    }
                    LicenseEvent::Changed => {
                        this.edition = imapbro_core::license::state();
                    }
                }
                cx.notify();
            }));
        self.license_view = Some(view);
        cx.notify();
    }

    /// Asks the license server, away from the window, whether the key still
    /// stands, if a week has passed since it was last asked.
    fn check_license(&mut self, cx: &mut Context<Self>) {
        if !self.edition.is_pro() {
            return;
        }
        let asking = jobs::in_background(|| {
            imapbro_core::license::check_if_due(imapbro_core::archive::now())
        });
        cx.spawn(async move |this, cx| {
            let Ok(state) = asking.await else {
                return;
            };
            this.update(cx, |this, cx| {
                if this.edition.is_pro() && !state.is_pro() {
                    log::note("license", "the key is no longer valid; this is ImapBro Home");
                    if !this.working {
                        this.job_status = Some(
                            t!("The license key is no longer valid. This computer runs ImapBro Home again; see License in the ImapBro menu.")
                                .into(),
                        );
                    }
                }
                this.edition = state;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// What the app is, over the window.
    fn render_about(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if !self.about {
            return None;
        }
        Some(
            div()
                .id("about")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(dialog::scrim())
                .child(
                    div()
                        .w(px(380.))
                        .p_6()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_2()
                        .rounded_lg()
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(dialog::surface(cx))
                        .child(brand::mark(64., cx.theme().mode.is_dark()))
                        .child(
                            div()
                                .text_lg()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("ImapBro"),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(t!(
                                    "Version {version}",
                                    version = env!("CARGO_PKG_VERSION")
                                )),
                        )
                        .child({
                            let edition = license_view::edition_name(&self.edition);
                            driver::say("about-edition", edition);
                            div().text_sm().child(edition)
                        })
                        .child(
                            div().pt_3().child(driver::named(
                                "about-close",
                                Button::new("about-close")
                                    .icon(Icon::new(assets::IconName::X))
                                    .label(t!("Close"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.about = false;
                                        cx.notify();
                                    })),
                            )),
                        ),
                ),
        )
    }

    /// Opens the settings screen. It only changes settings, so it may open
    /// while a job runs.
    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_view.is_some() {
            return;
        }
        let dir = self.dir.clone();
        let view = cx.new(|cx| SettingsView::new(dir, window, cx));
        self._settings_subscription =
            Some(cx.subscribe(&view, |this, _, event: &SettingsEvent, cx| {
                let SettingsEvent::Closed = event;
                this.settings_view = None;
                this._settings_subscription = None;
                // The time zone may have changed, and with it the month a
                // message falls in.
                this.list.update(cx, |list, cx| {
                    list.delegate_mut().regroup();
                    cx.notify();
                });
                cx.notify();
            }));
        self.settings_view = Some(view);
        cx.notify();
    }

    /// Opens the archive screen.
    fn open_archive_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.working || self.archive_view.is_some() {
            return;
        }
        let dir = self.dir.clone();
        let archive = self.archive.clone();
        let view = cx.new(|cx| ArchiveView::new(dir, archive, window, cx));
        self._archive_subscription = Some(cx.subscribe_in(
            &view,
            window,
            |this, view, event: &ArchiveEvent, window, cx| {
                match event {
                    ArchiveEvent::Closed => {
                        this.archive_view = None;
                        this._archive_subscription = None;
                    }
                    ArchiveEvent::Moved(destination) => {
                        let note = this.switch_archive(destination, window, cx);
                        let dir = this.dir.clone();
                        view.update(cx, |view, cx| view.moved(dir, note, cx));
                    }
                    ArchiveEvent::Other { path, create } => {
                        let opened = if *create {
                            create_at(path)
                        } else {
                            open_at(path)
                        };
                        match opened {
                            Ok(archive) => {
                                this.use_archive(archive, path.clone(), window, cx);
                                let note =
                                    t!("This is now the archive in {path}.", path = path.display());
                                view.update(cx, |view, cx| {
                                    view.moved(path.clone(), note.into(), cx)
                                });
                            }
                            Err(problem) => {
                                view.update(cx, |view, cx| view.failed(problem.into(), cx));
                            }
                        }
                    }
                }
                cx.notify();
            },
        ));
        self.archive_view = Some(view);
        cx.notify();
    }

    /// Opens the import and export screen. An export can be narrowed to what
    /// is selected in the folder column or marked in the list.
    ///
    /// With `only`, it opens ready to export just those messages: what the
    /// list's right-click menu asks for.
    fn open_transfer(
        &mut self,
        only: Option<Vec<ContentHash>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.working || self.transfer.is_some() {
            return;
        }
        let export_marked = only.is_some();
        let scope = match (self.place.account, self.place.folder) {
            (_, Some(folder)) => Some(ExportScope::Folder(folder)),
            (Some(account), None) => Some(ExportScope::Account(account)),
            (None, None) => None,
        };
        let marked = only.unwrap_or_else(|| {
            let messages = self.list.read(cx).delegate();
            messages
                .marked
                .iter()
                .filter_map(|row| messages.rows.get(*row))
                .map(|hit| hit.hash)
                .collect()
        });
        let local_account = {
            let accounts = self.archive.borrow().accounts().unwrap_or_default();
            accounts
                .into_iter()
                .find(Account::is_local)
                .map(|account| account.name)
        };
        let selection = Selection {
            place: scope.map(|scope| (scope, self.place_name())),
            marked,
            export_marked,
            local_account,
        };
        let dir = self.dir.clone();
        let view = cx.new(|cx| TransferView::new(dir, selection, window, cx));
        self._transfer_subscription =
            Some(cx.subscribe(&view, |this, _, event: &TransferEvent, cx| {
                match event {
                    TransferEvent::Closed => {
                        this.transfer = None;
                        this._transfer_subscription = None;
                    }
                    TransferEvent::Imported(account) => {
                        // Show the imported mail's folders straight away.
                        if let Some(account) = account
                            && this.expanded.insert(*account)
                        {
                            let mut settings = Settings::load();
                            settings.archive(&this.dir).expanded_accounts = this.expanded.clone();
                            settings.save();
                        }
                        this.reload_folders(cx);
                        this.refresh_list(cx);
                    }
                }
                cx.notify();
            }));
        self.transfer = Some(view);
        cx.notify();
    }

    /// Shows another archive in this window in place of the one it had.
    fn use_archive(
        &mut self,
        archive: Archive,
        dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Replacing the handle closes the old archive's files.
        *self.archive.borrow_mut() = archive;
        self.dir = dir;
        self.title = format!("ImapBro — {}", self.dir.display()).into();
        window.set_window_title(&self.title);
        self.expanded = Settings::load()
            .archive(&self.dir)
            .expanded_accounts
            .clone();
        self.place = Place::default();
        self.preview = None;
        self.pending.clear();
        self.sync_rows.clear();
        self.sync_shown = false;
        self.sync_paused = false;
        self.job_status = None;
        self.job_problems.clear();
        self.reload_folders(cx);
        self.refresh_list(cx);
    }

    /// Goes over to the checked copy of the archive at `destination` and
    /// removes the archive that was open until now. Returns what to tell the
    /// user.
    fn switch_archive(
        &mut self,
        destination: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SharedString {
        let copy = match Archive::open_read_only(destination) {
            Ok(copy) => copy,
            Err(error) => {
                return t!(
                    "The copy is at {path}, but it cannot be opened ({error}); the archive \
                     stays where it was.",
                    path = destination.display(),
                    error = error_chain(&error)
                )
                .into();
            }
        };
        let old = self.dir.clone();
        // What the window remembers about the archive moves with it.
        let mut settings = Settings::load();
        let key = |dir: &Path| dir.to_string_lossy().into_owned();
        if let Some(kept) = settings.archives.remove(&key(&old)) {
            settings.archives.insert(key(destination), kept);
        }
        settings.last_archive = Some(key(destination));
        settings.save();
        self.use_archive(copy, destination.to_path_buf(), window, cx);
        match Archive::remove_files(&old) {
            Ok(()) => t!(
                "The archive was moved to {path}. The old folder was deleted.",
                path = self.dir.display()
            ),
            Err(error) => t!(
                "The archive was moved to {path}, but the old folder {old} could not be \
                 deleted ({error}); delete it by hand.",
                path = self.dir.display(),
                old = old.display(),
                error = error_chain(&error)
            ),
        }
        .into()
    }

    /// Opens the accounts screen, on the account selected in the tree.
    fn open_account_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.working || self.account_form.is_some() {
            return;
        }
        let dir = self.dir.clone();
        let archive = self.archive.clone();
        let selected = self.place.account;
        let form = cx.new(|cx| AccountsView::new(dir, archive, selected, window, cx));
        self._account_subscription = Some(cx.subscribe_in(
            &form,
            window,
            |this, _, event: &AccountsEvent, window, cx| {
                match event {
                    AccountsEvent::License => {
                        this.account_form = None;
                        this._account_subscription = None;
                        this.open_license(window, cx);
                    }
                    AccountsEvent::Changed => {
                        // An account may have gone, and its mail with it.
                        let (place_gone, message_gone) = {
                            let archive = this.archive.borrow();
                            let known = archive.accounts().unwrap_or_default();
                            let place_gone = this
                                .place
                                .account
                                .is_some_and(|id| !known.iter().any(|account| account.id == id));
                            let message_gone = this
                                .preview
                                .as_ref()
                                .and_then(|preview| preview.hash)
                                .is_some_and(|hash| !archive.has_message(&hash).unwrap_or(false));
                            (place_gone, message_gone)
                        };
                        if place_gone {
                            this.place = Place::default();
                        }
                        if message_gone {
                            this.preview = None;
                        }
                        this.reload_folders(cx);
                        this.refresh_list(cx);
                    }
                    AccountsEvent::Closed => {
                        this.account_form = None;
                        this._account_subscription = None;
                    }
                    AccountsEvent::Added { archived } => {
                        this.account_form = None;
                        this._account_subscription = None;
                        this.job_problems.clear();
                        this.job_status = Some(
                            t!(
                                "Account added; folders to archive: {archived}. Archive the mail to fetch it.",
                                archived = archived
                            )
                            .into(),
                        );
                        // Show the new account's folders straight away.
                        let accounts = this.archive.borrow().accounts().unwrap_or_default();
                        if let Some(newest) = accounts.iter().map(|account| account.id).max() {
                            this.expanded.insert(newest);
                            let mut settings = Settings::load();
                            settings.archive(&this.dir).expanded_accounts = this.expanded.clone();
                            settings.save();
                        }
                        this.reload_folders(cx);
                    }
                }
                cx.notify();
            },
        ));
        self.account_form = Some(form);
        cx.notify();
    }

    /// Shows or hides an account's folders, and remembers the choice.
    fn toggle_account(&mut self, account: i64, cx: &mut Context<Self>) {
        if !self.expanded.remove(&account) {
            self.expanded.insert(account);
        }
        let mut settings = Settings::load();
        settings.archive(&self.dir).expanded_accounts = self.expanded.clone();
        settings.save();
        self.reload_folders(cx);
        cx.notify();
    }

    /// Re-reads accounts and folders after the archive has changed.
    fn reload_folders(&mut self, cx: &mut Context<Self>) {
        let ((items, rows), pending) = {
            let archive = self.archive.borrow();
            (
                tree_items(&archive, &self.expanded),
                pending_folders(&archive),
            )
        };
        self.pending = pending;
        self.last_sync = self.read_last_sync();
        self.tree_rows = Rc::new(rows);
        self.tree.update(cx, |tree, cx| tree.set_items(items, cx));
    }

    /// Records the user's answer for folders that were waiting for one.
    fn decide(&mut self, folders: Vec<i64>, archive_them: bool, cx: &mut Context<Self>) {
        if self.working || folders.is_empty() {
            return;
        }
        let count = folders.len();
        let written = Archive::open(&self.dir).and_then(|mut writer| {
            folders
                .into_iter()
                .try_for_each(|folder| writer.select_folder(folder, archive_them))
        });
        self.job_problems.clear();
        self.job_status = Some(match written {
            Ok(()) if archive_them => t!(
                "Folders approved: {count}. Their mail is fetched at the next archiving.",
                count = count
            )
            .into(),
            Ok(()) => t!("Folders that will not be archived: {count}.", count = count).into(),
            Err(ArchiveError::Locked) => {
                t!("Another ImapBro process is using the archive right now; try again later.")
                    .into()
            }
            Err(error) => t!(
                "The decision cannot be saved: {error}",
                error = error_chain(&error)
            )
            .into(),
        });
        self.reload_folders(cx);
        cx.notify();
    }

    /// The bar that asks about folders nobody has decided on yet.
    fn render_pending(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if self.pending.is_empty() {
            return None;
        }
        let all: Vec<i64> = self.pending.iter().map(|folder| folder.id).collect();
        let decline_all = all.clone();
        let mut bar = div()
            .flex()
            .flex_col()
            .gap_1()
            .px_3()
            .py_2()
            .text_sm()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().child(t!(
                        "New folders found on the server: {count}. They are not archived \
                         until you approve them.",
                        count = self.pending.len()
                    )))
                    .child(driver::named(
                        "approve-all",
                        Button::new("approve-all")
                            .small()
                            .primary()
                            .icon(Icon::new(assets::IconName::Check))
                            .label(t!("Archive all"))
                            .disabled(self.working)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.decide(all.clone(), true, cx)
                            })),
                    ))
                    .child(driver::named(
                        "decline-all",
                        Button::new("decline-all")
                            .small()
                            .icon(Icon::new(assets::IconName::X))
                            .label(t!("Archive none"))
                            .disabled(self.working)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.decide(decline_all.clone(), false, cx)
                            })),
                    )),
            );
        for folder in self.pending.iter().take(PENDING_SHOWN) {
            let id = folder.id;
            bar = bar.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl_4()
                    .child(div().flex_1().child(folder.label.clone()))
                    .child(
                        Button::new(SharedString::from(format!("approve-{id}")))
                            .small()
                            .icon(Icon::new(assets::IconName::Check))
                            .label(t!("Archive it"))
                            .disabled(self.working)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.decide(vec![id], true, cx)),
                            ),
                    )
                    .child(
                        Button::new(SharedString::from(format!("decline-{id}")))
                            .small()
                            .ghost()
                            .icon(Icon::new(assets::IconName::X))
                            .label(t!("Don't archive"))
                            .disabled(self.working)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.decide(vec![id], false, cx)),
                            ),
                    ),
            );
        }
        if self.pending.len() > PENDING_SHOWN {
            bar = bar.child(
                div()
                    .pl_4()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!(
                        "… and {count} more",
                        count = self.pending.len() - PENDING_SHOWN
                    )),
            );
        }
        Some(bar)
    }

    fn job_update(&mut self, update: JobUpdate, cx: &mut Context<Self>) {
        match update {
            JobUpdate::Status(status) => self.job_status = Some(status.into()),
            JobUpdate::Problem(problem) => self.job_problems.push(problem.into()),
            JobUpdate::Sync(step) => self.sync_step(step),
            // Only restore jobs make plans, and they report to their own screen.
            JobUpdate::Plan(_) => {}
            JobUpdate::Finished(summary) => {
                self.working = false;
                tray::describe(None, cx);
                let of_sync = self.sync_cancel.take().is_some();
                let unfinished =
                    |row: &SyncRow| matches!(row.state, SyncState::Waiting | SyncState::Running);
                // A sync asked to pause is paused if it left something
                // undone; one that got to its end first has simply ended.
                let paused = of_sync
                    && std::mem::take(&mut self.sync_pausing)
                    && self.sync_rows.iter().any(unfinished);
                self.sync_paused = paused;
                let summary: SharedString = if paused {
                    t!("Archiving is paused. What it fetched is kept.").into()
                } else {
                    summary.into()
                };
                if of_sync {
                    self.sync_summary = Some(summary.clone());
                }
                // Whatever was still waiting or running did not get its turn.
                for row in &mut self.sync_rows {
                    if unfinished(row) {
                        row.state = if paused {
                            SyncState::Paused
                        } else {
                            SyncState::Failed(t!("not finished").into())
                        };
                    }
                }
                self.job_status = Some(summary);
                // Show what the job brought in.
                self.reload_folders(cx);
                self.refresh_list(cx);
                if let Ok(version) = self.archive.borrow().data_version() {
                    self.archive_version = version;
                }
            }
        }
        cx.notify();
    }

    /// What the selection in the folder column is called.
    fn place_name(&self) -> SharedString {
        let archive = self.archive.borrow();
        let Some(account) = self.place.account else {
            return t!("All messages").into();
        };
        if let Some(folder) = self.place.folder {
            let folders = archive.folders(account).unwrap_or_default();
            if let Some(folder) = folders.iter().find(|known| known.id == folder) {
                return imap::display_name(&folder.path).into();
            }
        }
        archive
            .accounts()
            .unwrap_or_default()
            .iter()
            .find(|known| known.id == account)
            .map(|account| account.name.clone().into())
            .unwrap_or_default()
    }

    fn select_place(&mut self, place: Place, cx: &mut Context<Self>) {
        self.place = place;
        self.refresh_list(cx);
    }

    /// Opens the advanced search, filled in from what the search box holds.
    fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search_view.is_some() {
            return;
        }
        let current = self.search.read(cx).value().to_string();
        let view = cx.new(|cx| SearchView::new(&current, window, cx));
        self._search_subscription =
            Some(
                cx.subscribe_in(&view, window, |this, _, event: &SearchEvent, window, cx| {
                    if let SearchEvent::Apply(query) = event {
                        this.use_search(query, window, cx);
                    }
                    this.search_view = None;
                    this._search_subscription = None;
                    cx.notify();
                }),
            );
        self.search_view = Some(view);
        cx.notify();
    }

    /// Keeps what is in the search box among the saved searches.
    fn save_search(&mut self, cx: &mut Context<Self>) {
        let text = self.search.read(cx).value().to_string();
        if Query::parse(&text).is_err() {
            return;
        }
        let mut settings = Settings::load();
        if settings.keep_search(&text) {
            settings.save();
        }
        cx.notify();
    }

    /// Puts a saved search into the search box and runs it.
    fn use_search(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.to_owned();
        self.search
            .update(cx, |search, cx| search.set_value(text, window, cx));
        self.refresh_list(cx);
    }

    /// The button beside the search box: keep this search, or take a kept
    /// one.
    fn render_saved_searches(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let view = cx.entity().downgrade();
        div()
            .flex_none()
            // The menu may reach over the message; the web view would cover
            // it.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.page_covered = true;
                    cx.notify();
                }),
            )
            .child(driver::named(
                "saved-searches",
                Button::new("saved-searches")
                    .ghost()
                    .icon(Icon::new(assets::IconName::Bookmark))
                    .tooltip(t!("Saved searches"))
                    .dropdown_menu(move |mut menu, _, cx| {
                        let saved = Settings::load().saved_searches;
                        let current = view
                            .upgrade()
                            .map(|view| view.read(cx).search.read(cx).value().trim().to_owned())
                            .unwrap_or_default();
                        if saved.contains(&current) {
                            let forgotten = current.clone();
                            menu = menu.item(
                                PopupMenuItem::new(t!("Remove this search from the saved ones"))
                                    .icon(Icon::new(assets::IconName::BookmarkMinus))
                                    .on_click(move |_, _, _| {
                                        let mut settings = Settings::load();
                                        settings.forget_search(&forgotten);
                                        settings.save();
                                    }),
                            );
                        } else {
                            let saver = view.clone();
                            menu = menu.item(
                                PopupMenuItem::new(t!("Save this search"))
                                    .icon(Icon::new(assets::IconName::BookmarkPlus))
                                    .disabled(current.is_empty() || Query::parse(&current).is_err())
                                    .on_click(move |_, _, cx| {
                                        saver.update(cx, |this, cx| this.save_search(cx)).ok();
                                    }),
                            );
                        }
                        menu = menu.separator();
                        if saved.is_empty() {
                            menu = menu.item(
                                PopupMenuItem::new(t!("No saved searches yet")).disabled(true),
                            );
                        }
                        for text in saved {
                            let user = view.clone();
                            let label = text.clone();
                            menu = menu.item(
                                PopupMenuItem::new(label)
                                    .icon(Icon::new(assets::IconName::Search))
                                    .checked(text == current)
                                    .on_click(move |_, window, cx| {
                                        user.update(cx, |this, cx| {
                                            this.use_search(&text, window, cx)
                                        })
                                        .ok();
                                    }),
                            );
                        }
                        menu
                    }),
            ))
    }

    /// Runs the query in the search box, within the place chosen in the tree.
    fn refresh_list(&mut self, cx: &mut Context<Self>) {
        let text = self.search.read(cx).value().to_string();
        let mut query = match Query::parse(&text) {
            Ok(query) => query,
            Err(error) => {
                // Half-typed input: keep the list as it is and say why.
                self.problem = Some(error.to_string().into());
                cx.notify();
                return;
            }
        };
        self.problem = None;
        // A day in a query is a day on the user's wall, not in UTC.
        query.since = query.since.and_then(when::day_from_utc);
        query.before = query.before.and_then(when::day_from_utc);
        query.account = self.place.account;
        query.folder = self.place.folder;
        self.list.update(cx, |list, cx| {
            list.delegate_mut().show(query);
            cx.notify();
        });
        self.preview = None;
        cx.notify();
    }

    fn open_message(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(hit) = self.list.read(cx).delegate().rows.get(row).cloned() else {
            return;
        };
        self.preview = match self.archive.borrow().read_message(&hit.hash) {
            Ok(raw) => {
                let parsed = message::parse(&raw);
                let original = message::original(&raw);
                let mut text: String = parsed.text.chars().take(PREVIEW_CHARS).collect();
                if text.len() < parsed.text.len() {
                    text.push_str("\n\n[…]");
                }
                let inline = original
                    .inline_images
                    .iter()
                    .map(|image| {
                        (
                            format!("cid:{}", image.content_id),
                            image.content_type.clone(),
                            image.data.clone(),
                        )
                    })
                    .collect();
                let images: HashMap<String, Arc<Image>> = original
                    .inline_images
                    .into_iter()
                    .filter_map(|image| {
                        let format = image_format(&image.content_type)?;
                        let decoded = Arc::new(Image::from_bytes(format, image.data));
                        Some((image.content_id, decoded))
                    })
                    .collect();
                let remote_images = original.html.as_deref().map_or(0, count_remote_images);
                let sizes = original.attachment_sizes;
                let places = self
                    .archive
                    .borrow()
                    .message_places(&hit.hash)
                    .unwrap_or_default();
                let archived = local_time(places.iter().map(|place| place.first_seen_at).min());
                let places = places
                    .iter()
                    .map(|place| {
                        let folder = format!(
                            "{} / {}",
                            place.account_name,
                            imap::display_name(&place.folder_path)
                        );
                        match place.gone_at {
                            Some(gone) => t!(
                                "{folder} (deleted on the server, noticed {time})",
                                time = local_time(Some(gone)),
                                folder = folder
                            ),
                            None => folder,
                        }
                    })
                    .collect();
                Some(Preview {
                    hash: Some(hit.hash),
                    from: people(&parsed.from),
                    sender_name: parsed.from.first().and_then(|sender| sender.name.clone()),
                    sender_address: parsed
                        .from
                        .first()
                        .and_then(|sender| sender.address.clone()),
                    to: people(&parsed.to),
                    cc: people(&parsed.cc),
                    date: local_time(parsed.date.or(hit.date)),
                    subject: parsed.subject.unwrap_or_default(),
                    attachments: parsed
                        .attachments
                        .into_iter()
                        .enumerate()
                        .map(|(index, name)| (name, sizes.get(index).copied().unwrap_or(0)))
                        .collect(),
                    text: text.into(),
                    view: if original.html.is_some() {
                        BodyView::Original
                    } else {
                        BodyView::Text
                    },
                    remote_allowed: false,
                    remote: Arc::default(),
                    inline,
                    remote_raw: Vec::new(),
                    headers: message::headers(&raw).into(),
                    source: None,
                    archived,
                    places,
                    html: original.html.map(SharedString::from),
                    images: Arc::new(images),
                    remote_images,
                })
            }
            Err(error) => Some(Preview {
                hash: None,
                sender_name: None,
                sender_address: None,
                from: String::new(),
                to: String::new(),
                cc: String::new(),
                date: String::new(),
                subject: t!("The message cannot be read from the archive").to_owned(),
                attachments: Vec::new(),
                text: error.to_string().into(),
                html: None,
                images: Arc::default(),
                remote_images: 0,
                remote_allowed: false,
                remote: Arc::default(),
                inline: Vec::new(),
                remote_raw: Vec::new(),
                view: BodyView::Text,
                headers: SharedString::default(),
                source: None,
                archived: String::new(),
                places: Vec::new(),
            }),
        };
        self.page_covered = false;
        self.load_page(cx);
        cx.notify();
    }

    /// Hands the shown message to the web view, if there is one.
    fn load_page(&mut self, cx: &mut Context<Self>) {
        let (Some(page), Some(preview)) = (&self.page, &self.preview) else {
            return;
        };
        let Some(html) = &preview.html else {
            return;
        };
        let cleaned = message::styled_html(html, preview.remote_allowed);
        let inline = preview
            .inline
            .iter()
            .map(|(address, kind, data)| (address, kind.as_str(), data));
        let remote = preview
            .remote_raw
            .iter()
            .map(|(address, kind, data)| (address, *kind, data));
        let pictures = inline
            .chain(remote)
            .map(|(address, kind, data)| page::Picture {
                address: address.clone(),
                content_type: kind.to_owned(),
                data: data.clone(),
            })
            .collect();
        page.show(&cleaned, pictures, cx);
    }

    /// Whether the web view is what shows the message right now. It is a
    /// native view and covers whatever the app draws over it, so it steps
    /// aside for menus and questions; the message is then drawn the simple
    /// way underneath.
    fn shows_page(&self) -> bool {
        self.page.is_some()
            && self.restore.is_none()
            && self.account_form.is_none()
            && self.archive_view.is_none()
            && self.settings_view.is_none()
            && self.log_view.is_none()
            && self.search_view.is_none()
            && self.license_view.is_none()
            && !(self.sync_shown && !self.sync_rows.is_empty())
            && !self.about
            && self.transfer.is_none()
            && self.confirm_delete.is_none()
            && !self.page_covered
            && self.preview.as_ref().is_some_and(|preview| {
                preview.view == BodyView::Original
                    && preview.html.is_some()
                    && preview.hash.is_some()
            })
    }

    /// Asks before deleting messages of the list; `messages` are their
    /// hashes and subjects.
    fn ask_delete(&mut self, messages: Vec<(ContentHash, String)>, cx: &mut Context<Self>) {
        let Some((_, subject)) = messages.first().cloned() else {
            return;
        };
        if !self.working {
            let hashes = messages.into_iter().map(|(hash, _)| hash).collect();
            self.confirm_delete = Some((hashes, subject.into()));
            cx.notify();
        }
    }

    /// Asks before deleting the marked messages; what the Delete key does.
    fn ask_delete_marked(&mut self, cx: &mut Context<Self>) {
        let messages = {
            let list = self.list.read(cx).delegate();
            match list.selected.or(list.marked.first().copied()) {
                Some(row) if list.marked.contains(&row) => list.acted_on(row),
                _ => Vec::new(),
            }
        };
        self.ask_delete(messages, cx);
    }

    /// Marks every message that is loaded in the list.
    fn mark_all(&mut self, cx: &mut Context<Self>) {
        self.list.update(cx, |list, cx| {
            let messages = list.delegate_mut();
            messages.marked = (0..messages.rows.len()).collect();
            cx.notify();
        });
    }

    /// Deletes the message the user has just confirmed.
    fn delete_confirmed(&mut self, cx: &mut Context<Self>) {
        let Some((hashes, _)) = self.confirm_delete.take() else {
            return;
        };
        if self.working {
            return;
        }
        // What is being deleted is no longer something to look at.
        if self
            .preview
            .as_ref()
            .and_then(|preview| preview.hash)
            .is_some_and(|shown| hashes.contains(&shown))
        {
            self.preview = None;
        }
        // Erasing the message from its pack file can take a moment for a big
        // archive, so it runs like any other job; when it ends the folders
        // and the list are read again.
        self.working = true;
        self.job_problems.clear();
        self.job_status = Some(t!("Deleting…").into());
        let mut updates = jobs::spawn_delete(self.dir.clone(), hashes);
        self._job = Some(cx.spawn(async move |this, cx| {
            while let Some(update) = updates.next().await {
                let delivered = this.update(cx, |this, cx| this.job_update(update, cx));
                if delivered.is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    /// The question that sits over the window until it is answered.
    fn render_confirm(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (hashes, subject) = self.confirm_delete.as_ref()?;
        let several = hashes.len() > 1;
        let name = if several {
            SharedString::from(t!("Messages marked: {count}", count = hashes.len()))
        } else if subject.trim().is_empty() {
            SharedString::from(t!("(no subject)"))
        } else {
            subject.clone()
        };
        // Who sent the one message and when, if the list still shows it.
        let detail = (!several)
            .then(|| {
                let list = self.list.read(cx).delegate();
                let row = list
                    .rows
                    .iter()
                    .find(|row| Some(&row.hash) == hashes.first())?;
                let sender = row.from.name.clone().or_else(|| row.from.address.clone());
                let parts: Vec<String> = sender
                    .into_iter()
                    .chain(row.date.map(|date| local_time(Some(date))))
                    .collect();
                (!parts.is_empty()).then(|| SharedString::from(parts.join(" · ")))
            })
            .flatten();
        Some(dialog::confirm(
            "confirm-delete",
            if several {
                t!("Delete the marked messages from the archive?")
            } else {
                t!("Delete the message from the archive?")
            },
            Some(dialog::Subject { name, detail }),
            if several {
                t!(
                    "The messages are permanently deleted from the archive and from the disk, and are not archived again. This cannot be undone. Nothing changes on the server."
                )
            } else {
                t!(
                    "The message is permanently deleted from the archive and from the disk, and is not archived again. This cannot be undone. Nothing changes on the server."
                )
            },
            t!("Delete"),
            cx.listener(|this, _, _, cx| {
                this.confirm_delete = None;
                cx.notify();
            }),
            cx.listener(|this, _, _, cx| this.delete_confirmed(cx)),
            cx,
        ))
    }

    /// Fetches the shown message's internet pictures, because the user asked.
    fn fetch_remote_images(&mut self, cx: &mut Context<Self>) {
        let Some(preview) = &mut self.preview else {
            return;
        };
        let (Some(hash), Some(html)) = (preview.hash, preview.html.clone()) else {
            return;
        };
        preview.remote_allowed = true;
        let urls = images::remote_image_urls(&html);
        let wanted = urls.len();
        self.job_problems.clear();
        self.job_status = Some(t!("Loading images…").into());
        let fetching = cx.background_spawn(async move { images::fetch(urls) });
        cx.spawn(async move |this, cx| {
            let fetched = fetching.await;
            this.update(cx, |this, cx| {
                let count = fetched.len();
                // The user may have moved on to another message meanwhile.
                if let Some(preview) = this
                    .preview
                    .as_mut()
                    .filter(|preview| preview.hash == Some(hash))
                {
                    preview.remote_raw = fetched
                        .iter()
                        .map(|image| (image.url.clone(), mime_of(image.format), image.data.clone()))
                        .collect();
                    preview.remote = Arc::new(
                        fetched
                            .into_iter()
                            .map(|image| {
                                let picture = Image::from_bytes(image.format, image.data);
                                (image.url, Arc::new(picture))
                            })
                            .collect(),
                    );
                    this.job_status = Some(
                        t!(
                            "Images loaded: {count} of {wanted}.",
                            count = count,
                            wanted = wanted
                        )
                        .into(),
                    );
                    this.load_page(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Switches what the lower part of the preview shows.
    fn show_body(&mut self, view: BodyView, cx: &mut Context<Self>) {
        let source = match (&self.preview, view) {
            (Some(preview), BodyView::Source) if preview.source.is_none() => preview
                .hash
                .and_then(|hash| self.archive.borrow().read_message(&hash).ok())
                .map(|raw| {
                    let whole = String::from_utf8_lossy(&raw);
                    let mut shown: String = whole.chars().take(SOURCE_CHARS).collect();
                    if shown.len() < whole.len() {
                        shown.push_str("\n\n[…]");
                    }
                    SharedString::from(shown)
                }),
            _ => None,
        };
        if let Some(preview) = &mut self.preview {
            if source.is_some() {
                preview.source = source;
            }
            preview.view = view;
        }
        cx.notify();
    }

    /// Saves the shown message as an .eml file, byte for byte as archived.
    fn save_message(&mut self, cx: &mut Context<Self>) {
        let Some((hash, subject)) = self
            .preview
            .as_ref()
            .and_then(|preview| Some((preview.hash?, preview.subject.clone())))
        else {
            return;
        };
        let Ok(raw) = self.archive.borrow().read_message(&hash) else {
            self.job_status = Some(t!("The message cannot be read from the archive.").into());
            cx.notify();
            return;
        };
        let stem = if subject.trim().is_empty() {
            t!("message").to_owned()
        } else {
            safe_file_name(&subject).chars().take(80).collect()
        };
        let name = format!("{stem}.eml");
        if let Some(dir) = std::env::var_os(SAVE_DIR_VARIABLE) {
            self.write_file(
                &PathBuf::from(dir).join(&name),
                &raw,
                t!("Message saved"),
                cx,
            );
            return;
        }
        let chosen = cx.prompt_for_new_path(&downloads_dir(), Some(&name));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(path))) = chosen.await {
                this.update(cx, |this, cx| {
                    this.write_file(&path, &raw, t!("Message saved"), cx);
                    cx.reveal_path(&path);
                })
                .ok();
            }
        })
        .detach();
    }

    /// Hands a message, byte for byte as archived, to the program the
    /// computer opens mail files with: to answer it, forward it, or read it
    /// as that program shows it.
    fn hand_to_mail_program(&mut self, hash: ContentHash, subject: &str, cx: &mut Context<Self>) {
        let Ok(raw) = self.archive.borrow().read_message(&hash) else {
            self.job_status = Some(t!("The message cannot be read from the archive.").into());
            cx.notify();
            return;
        };
        let stem = if subject.trim().is_empty() {
            t!("message").to_owned()
        } else {
            safe_file_name(subject).chars().take(80).collect()
        };
        let name = format!("{stem}.eml");
        // A folder per message, so equal subjects never collide.
        let dir = opened_attachments_dir().join(&hash.to_string()[..12]);
        let path = dir.join(&name);
        let written = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, &raw));
        self.job_problems.clear();
        self.job_status = Some(match written {
            Ok(()) => {
                mark_as_downloaded(&path);
                if std::env::var_os(NO_OPEN_VARIABLE).is_none() {
                    cx.open_with_system(&path);
                }
                t!(
                    "Message opened in the default mail program: {name}",
                    name = name
                )
                .into()
            }
            Err(error) => t!("The message cannot be opened: {error}", error = error).into(),
        });
        cx.notify();
    }

    /// Opens the shown message in the default mail program.
    fn open_shown_message(&mut self, cx: &mut Context<Self>) {
        let shown = self
            .preview
            .as_ref()
            .and_then(|preview| Some((preview.hash?, preview.subject.clone())));
        if let Some((hash, subject)) = shown {
            self.hand_to_mail_program(hash, &subject, cx);
        }
    }

    /// Opens the shown message in the web browser, cleaned of everything that
    /// could run or load something, so that it can be printed from there.
    fn print_message(&mut self, cx: &mut Context<Self>) {
        let Some(preview) = &self.preview else {
            return;
        };
        let Some(hash) = preview.hash else {
            return;
        };
        let Ok(raw) = self.archive.borrow().read_message(&hash) else {
            return;
        };
        let original = message::original(&raw);
        let body = match &original.html {
            Some(html) => {
                let mut safe = message::safe_html(html, preview.remote_allowed);
                // The message's own images travel inside the page.
                for image in &original.inline_images {
                    safe = safe.replace(
                        &format!("cid:{}", image.content_id),
                        &format!("data:{};base64,{}", image.content_type, base64(&image.data)),
                    );
                }
                safe
            }
            None => format!(
                "<pre style=\"white-space: pre-wrap; font-family: inherit\">{}</pre>",
                escape_html(&preview.text)
            ),
        };
        let mut lines = vec![
            (t!("From"), preview.from.clone()),
            (t!("To"), preview.to.clone()),
            (t!("Cc"), preview.cc.clone()),
            (t!("Date"), preview.date.clone()),
        ];
        let files: Vec<&str> = preview
            .attachments
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        lines.push((t!("Attachments"), files.join(", ")));
        let rows: String = lines
            .iter()
            .filter(|(_, value)| !value.is_empty())
            .map(|(label, value)| {
                format!("<tr><td>{label}:</td><td>{}</td></tr>", escape_html(value))
            })
            .collect();
        let images = if preview.remote_allowed {
            "data: http: https:"
        } else {
            "data:"
        };
        let page = format!(
            "<!doctype html><html lang=\"{lang}\"><head><meta charset=\"utf-8\">\
             <meta http-equiv=\"Content-Security-Policy\" \
             content=\"default-src 'none'; img-src {images}; style-src 'unsafe-inline'\">\
             <title>{title}</title><style>body {{ font-family: sans-serif; margin: 2em; }} \
             table.h td {{ padding: 2px 12px 2px 0; vertical-align: top; }} \
             table.h td:first-child {{ color: #666; }} hr {{ margin: 1em 0; }}</style></head>\
             <body><h2>{title}</h2><table class=\"h\">{rows}</table><hr>{body}</body></html>",
            title = escape_html(&preview.subject),
            lang = i18n::language().code(),
        );
        let dir = opened_attachments_dir();
        let path = dir.join(format!("ispis-{}.html", &hash.to_string()[..12]));
        let written = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, page));
        self.job_problems.clear();
        self.job_status = Some(match written {
            Ok(()) => {
                if std::env::var_os(NO_OPEN_VARIABLE).is_none() {
                    cx.open_with_system(&path);
                }
                t!("The message is open in the browser; print it from there (Ctrl+P).").into()
            }
            Err(error) => t!(
                "The message cannot be prepared for printing: {error}",
                error = error
            )
            .into(),
        });
        cx.notify();
    }

    /// Saves one attachment of the shown message where the user chooses.
    fn save_attachment(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(hash) = self.preview.as_ref().and_then(|preview| preview.hash) else {
            return;
        };
        let attachment = self
            .archive
            .borrow()
            .read_message(&hash)
            .ok()
            .and_then(|raw| message::attachment(&raw, index));
        let Some(attachment) = attachment else {
            self.job_status = Some(t!("The attachment cannot be read from the archive.").into());
            cx.notify();
            return;
        };
        let name = safe_file_name(&attachment.name);
        if let Some(dir) = std::env::var_os(SAVE_DIR_VARIABLE) {
            self.write_attachment(&PathBuf::from(dir).join(&name), &attachment.data, cx);
            return;
        }
        let chosen = cx.prompt_for_new_path(&downloads_dir(), Some(&name));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(path))) = chosen.await {
                this.update(cx, |this, cx| {
                    this.write_attachment(&path, &attachment.data, cx);
                    cx.reveal_path(&path);
                })
                .ok();
            }
        })
        .detach();
    }

    fn write_attachment(&mut self, path: &Path, data: &[u8], cx: &mut Context<Self>) {
        self.write_file(path, data, t!("Attachment saved"), cx);
    }

    /// Writes a file the user asked for and says how it went.
    fn write_file(&mut self, path: &Path, data: &[u8], done: &str, cx: &mut Context<Self>) {
        self.job_problems.clear();
        self.job_status = Some(match std::fs::write(path, data) {
            Ok(()) => {
                mark_as_downloaded(path);
                format!("{done}: {}", path.display()).into()
            }
            Err(error) => t!(
                "Not saved to {path}: {error}",
                path = path.display(),
                error = error
            )
            .into(),
        });
        cx.notify();
    }

    /// Opens an attachment in the program for its kind of file. Kinds that
    /// could run something are offered for saving instead.
    fn open_attachment(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(hash) = self.preview.as_ref().and_then(|preview| preview.hash) else {
            return;
        };
        let attachment = self
            .archive
            .borrow()
            .read_message(&hash)
            .ok()
            .and_then(|raw| message::attachment(&raw, index));
        let Some(attachment) = attachment else {
            self.job_status = Some(t!("The attachment cannot be read from the archive.").into());
            cx.notify();
            return;
        };
        let name = safe_file_name(&attachment.name);
        if !opens_directly(&name) {
            self.save_attachment(index, cx);
            return;
        }
        // A folder per message and attachment, so equal names never collide.
        let dir = opened_attachments_dir().join(format!("{}-{index}", &hash.to_string()[..12]));
        let path = dir.join(&name);
        let written =
            std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, &attachment.data));
        self.job_problems.clear();
        self.job_status = Some(match written {
            Ok(()) => {
                mark_as_downloaded(&path);
                if std::env::var_os(NO_OPEN_VARIABLE).is_none() {
                    cx.open_with_system(&path);
                }
                t!("Attachment opened: {name}", name = name).into()
            }
            Err(error) => t!("The attachment cannot be opened: {error}", error = error).into(),
        });
        cx.notify();
    }

    /// The strip at the bottom that says what a job is doing or how it ended.
    fn render_job_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let status = self.job_status.clone()?;
        let mut bar = div()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(cx.theme().border)
            .text_sm();
        if self.working {
            // Work under way is not to be missed: a band in the theme's
            // green, with a spinner.
            let ink = cx.theme().success_foreground;
            let hidden = !self.sync_rows.is_empty() && !self.sync_shown;
            let mut band = div()
                .id("job-bar")
                .relative()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py(px(6.))
                .bg(cx.theme().success)
                .text_color(ink)
                .font_weight(FontWeight::MEDIUM)
                .spot("job-bar")
                .child(Spinner::new().small().color(ink))
                .child(div().min_w_0().truncate().child(status));
            if hidden {
                let pausing = self.sync_pausing;
                band = band
                    .cursor_pointer()
                    .child(
                        div()
                            .ml_auto()
                            .flex_none()
                            .text_xs()
                            .child(t!("Show progress")),
                    )
                    .child(
                        div()
                            .id("job-pause")
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .rounded(px(4.))
                            .border_1()
                            .border_color(ink.opacity(0.6))
                            .text_xs()
                            .spot("job-pause")
                            .child(Icon::new(assets::IconName::Pause).size_3())
                            .child(if pausing {
                                t!("Pausing…")
                            } else {
                                t!("Pause")
                            })
                            // The band under it shows the progress; this
                            // click is not for it.
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.pause_sync(cx);
                            })),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.sync_shown = true;
                        cx.notify();
                    }));
            }
            bar = bar.child(band);
        } else {
            // After a sync the line leads to what each account did.
            let of_sync = self.sync_summary.as_ref() == Some(&status)
                && !self.sync_rows.is_empty()
                && !self.sync_shown;
            let mut line = div()
                .id("job-line")
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_1()
                .text_color(cx.theme().muted_foreground)
                .child(div().min_w_0().truncate().child(status));
            if self.sync_paused {
                line = line.child(driver::named(
                    "job-resume",
                    Button::new("job-resume")
                        .small()
                        .outline()
                        .icon(assets::IconName::Play)
                        .label(t!("Resume"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.resume_sync(cx);
                        })),
                ));
            }
            if of_sync {
                line = line
                    .cursor_pointer()
                    .spot("job-line")
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(cx.theme().primary)
                            .child(t!("Details")),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.sync_shown = true;
                        cx.notify();
                    }));
            }
            bar = bar.child(line);
        }
        for problem in &self.job_problems {
            bar = bar.child(
                div()
                    .px_3()
                    .pb_1()
                    .text_color(cx.theme().red)
                    .child(problem.clone()),
            );
        }
        Some(bar)
    }

    /// Says where the app's log is and, for a person, shows it in its folder.
    fn show_error_log(&mut self, cx: &mut Context<Self>) {
        let file = log::file();
        self.job_problems.clear();
        self.job_status = Some(t!("The error log is in {path}", path = file.display()).into());
        if std::env::var_os(NO_OPEN_VARIABLE).is_none() {
            cx.reveal_path(&file);
        }
        cx.notify();
    }

    /// The accounts the folder column lists.
    fn tree_accounts(&self) -> BTreeSet<i64> {
        self.tree_rows
            .values()
            .filter_map(|row| row.account.map(|(id, _)| id))
            .collect()
    }

    /// Shows the folders of every account, or of none if all are shown.
    fn toggle_all_accounts(&mut self, cx: &mut Context<Self>) {
        let accounts = self.tree_accounts();
        if accounts.is_subset(&self.expanded) {
            self.expanded.clear();
        } else {
            self.expanded = accounts;
        }
        let mut settings = Settings::load();
        settings.archive(&self.dir).expanded_accounts = self.expanded.clone();
        settings.save();
        self.reload_folders(cx);
        cx.notify();
    }

    fn render_preview(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let Some(preview) = &self.preview else {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .text_color(muted)
                .child(
                    Icon::new(assets::IconName::Mail)
                        .size(px(40.))
                        .text_color(muted.opacity(0.6)),
                )
                .child(t!("Select a message"))
                .into_any_element();
        };
        let border = cx.theme().border;
        // On the window's own background: the details open the message, they
        // are not a bar above it.
        let mut header = div()
            .flex()
            .flex_col()
            .gap_4()
            .px(px(24.))
            .pt(px(20.))
            .border_b_1()
            .border_color(border);
        let mut title = div().flex().items_start().gap_2().child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(20.))
                .line_height(px(28.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(preview.subject.clone()),
        );
        if preview.hash.is_some() {
            title = title
                .child(driver::named(
                    "open-eml",
                    Button::new("open-eml")
                        .small()
                        .ghost()
                        .icon(Icon::new(assets::IconName::ExternalLink))
                        .label(t!("Open"))
                        .tooltip(t!("Opens the message in the default mail program"))
                        .on_click(cx.listener(|this, _, _, cx| this.open_shown_message(cx))),
                ))
                .child(driver::named(
                    "save-eml",
                    Button::new("save-eml")
                        .small()
                        .ghost()
                        .icon(Icon::new(assets::IconName::Save))
                        .label(t!("Save as EML"))
                        .on_click(cx.listener(|this, _, _, cx| this.save_message(cx))),
                ))
                .child(driver::named(
                    "print",
                    Button::new("print")
                        .small()
                        .ghost()
                        .icon(Icon::new(assets::IconName::Printer))
                        .label(t!("Print"))
                        .tooltip(t!(
                            "Opens the message in the browser, to print it from there"
                        ))
                        .on_click(cx.listener(|this, _, _, cx| this.print_message(cx))),
                ));
        }
        header = header.child(title);

        if preview.hash.is_some() {
            let name = preview
                .sender_name
                .clone()
                .or_else(|| preview.sender_address.clone())
                .unwrap_or_default();
            let mut who = div().flex().items_baseline().gap_2().child(
                div()
                    .truncate()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name),
            );
            if let (Some(_), Some(address)) = (&preview.sender_name, &preview.sender_address) {
                who = who.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(muted)
                        .child(address.clone()),
                );
            }
            let mut lines = div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .text_sm()
                .child(who);
            if !preview.to.is_empty() {
                lines = lines.child(
                    div()
                        .text_color(muted)
                        .child(t!("To: {people}", people = preview.to)),
                );
            }
            if !preview.cc.is_empty() {
                lines = lines.child(
                    div()
                        .text_color(muted)
                        .child(t!("Cc: {people}", people = preview.cc)),
                );
            }
            let mut when = div()
                .flex_none()
                .flex()
                .flex_col()
                .items_end()
                .gap(px(2.))
                .text_sm()
                .child(preview.date.clone());
            if !preview.archived.is_empty() {
                when = when.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(t!("Archived {time}", time = preview.archived)),
                );
            }
            header = header.child(
                div()
                    .flex()
                    .items_start()
                    .gap_3()
                    .child(avatar::sender(
                        preview.sender_name.as_deref(),
                        preview.sender_address.as_deref(),
                        40.,
                    ))
                    .child(lines)
                    .child(when),
            );
        }

        if !preview.places.is_empty() {
            // One tag per folder the message is or was in.
            let mut places = div().flex().flex_wrap().items_center().gap_2();
            for place in &preview.places {
                places = places.child(
                    div()
                        .h(px(24.))
                        .px_2()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .rounded(px(6.))
                        .bg(cx.theme().secondary)
                        .text_xs()
                        .child(
                            Icon::new(assets::IconName::Folder)
                                .xsmall()
                                .text_color(muted),
                        )
                        .child(place.clone()),
                );
            }
            header = header.child(places);
        }

        if !preview.attachments.is_empty() {
            let mut files = div().flex().flex_wrap().gap_2();
            for (index, (name, size)) in preview.attachments.iter().enumerate() {
                let name = if name.is_empty() {
                    t!("(no name)")
                } else {
                    name
                };
                let opens = opens_directly(name);
                let (kind, colour) = file_badge(name);
                files = files.child(
                    div()
                        .h(px(48.))
                        .pl(px(10.))
                        .pr(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .rounded(px(10.))
                        .border_1()
                        .border_color(border)
                        .bg(cx.theme().secondary.opacity(0.4))
                        .child(
                            div()
                                .flex_none()
                                .px_1()
                                .rounded_sm()
                                .bg(rgb(colour))
                                .text_color(rgb(0xFFFFFF))
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .child(kind),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .text_sm()
                                .line_height(px(17.))
                                .child(div().font_weight(FontWeight::MEDIUM).child(name.to_owned()))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(readable_size(*size)),
                                ),
                        )
                        .child(driver::named(
                            format!("attachment-open:{index}"),
                            // What a click does is what the button says: only
                            // files that cannot run anything are opened.
                            Button::new(SharedString::from(format!("attachment-{index}")))
                                .small()
                                .ghost()
                                .text_color(cx.theme().primary)
                                .font_weight(FontWeight::SEMIBOLD)
                                .label(if opens { t!("Open") } else { t!("Save as…") })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_attachment(index, cx)
                                })),
                        ))
                        .child(driver::named(
                            format!("attachment-save:{index}"),
                            Button::new(SharedString::from(format!("save-{index}")))
                                .small()
                                .ghost()
                                .icon(Icon::new(assets::IconName::Download))
                                .tooltip(t!("Save as…"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.save_attachment(index, cx)
                                })),
                        )),
                );
            }
            header = header.child(files);
        }

        if preview.hash.is_some() {
            if preview.view == BodyView::Original && preview.remote_images > 0 {
                let mut note = div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .text_color(muted);
                if preview.remote_allowed {
                    note = note.child(t!(
                        "Images from the internet were requested for this message."
                    ));
                } else {
                    note = note
                        .child(t!(
                            "Images from the internet were not loaded ({count}), to protect \
                             your privacy.",
                            count = preview.remote_images
                        ))
                        .child(driver::named(
                            "remote-images",
                            Button::new("remote-images")
                                .small()
                                .icon(Icon::new(assets::IconName::Image))
                                .label(t!("Load images"))
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.fetch_remote_images(cx)),
                                ),
                        ));
                }
                header = header.child(note);
            }

            // The ways to look at the message, as tabs on the header's edge.
            let mut views = vec![(BodyView::Text, t!("Text"))];
            if preview.html.is_some() {
                views.insert(0, (BodyView::Original, t!("Original layout")));
            }
            views.push((BodyView::Headers, t!("Headers")));
            views.push((BodyView::Source, t!("Message source")));
            let selected = views
                .iter()
                .position(|(view, _)| *view == preview.view)
                .unwrap_or(0);
            let kinds: Vec<BodyView> = views.iter().map(|(view, _)| *view).collect();
            header = header.child(
                TabBar::new("body-views")
                    .underline()
                    .selected_index(selected)
                    .children(views.iter().map(|(view, label)| {
                        Tab::new().label(*label).spot(format!("view:{view:?}"))
                    }))
                    .on_click(cx.listener(move |this, index: &usize, _, cx| {
                        if let Some(view) = kinds.get(*index) {
                            this.show_body(*view, cx);
                        }
                    })),
            );
        } else {
            header = header.child(div().h(px(4.)));
        }

        if self.shows_page()
            && let Some(page) = &self.page
        {
            // The web view scrolls by itself and fills what is left.
            return div()
                .size_full()
                .flex()
                .flex_col()
                .child(header)
                .child(div().flex_1().min_h_0().child(page.view.clone()))
                .into_any_element();
        }

        let plain = |text: &SharedString| div().child(text.clone()).into_any_element();
        let body = match (preview.view, &preview.html, preview.hash) {
            (BodyView::Original, Some(html), Some(hash)) => {
                let images = preview.images.clone();
                let remote = preview.remote.clone();
                // The message's own images come from the archive. Anything on
                // the internet is shown only once the user asked for it and
                // we fetched it ourselves; the view itself loads nothing.
                TextView::html(
                    SharedString::from(format!("html-{hash}-{}", remote.len())),
                    html.clone(),
                )
                .image_source(move |uri| {
                    let address = uri.as_ref();
                    address
                        .strip_prefix("cid:")
                        .and_then(|content_id| images.get(content_id))
                        .or_else(|| remote.get(address))
                        .map_or_else(no_image, |image| ImageSource::Image(image.clone()))
                })
                .on_link_click(|url, _, _, cx| {
                    let lower = url.to_ascii_lowercase();
                    if ["http://", "https://", "mailto:"]
                        .iter()
                        .any(|scheme| lower.starts_with(scheme))
                    {
                        cx.open_url(url);
                    }
                })
                .into_any_element()
            }
            (BodyView::Headers, ..) => plain(&preview.headers),
            (BodyView::Source, ..) => plain(preview.source.as_ref().unwrap_or(&preview.headers)),
            _ => plain(&preview.text),
        };
        driver::say(
            "message-view",
            if self.page.is_some() { "web" } else { "simple" },
        );
        // Without a web view a message with HTML is drawn the simple way
        // for good, not only while something covers it: the reader is told
        // why it may look plainer than it was sent.
        let simple = (self.page.is_none()
            && preview.view == BodyView::Original
            && preview.html.is_some())
        .then(|| {
            div()
                .flex_none()
                .px(px(24.))
                .py_1()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .spot("simple-view")
                .child(t!(
                    "Shown in a simple form: the WebView2 component of Windows is not available on this computer. Installing it shows messages as they were sent."
                ))
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .children(simple)
            .child(
                div().flex_1().min_h_0().child(
                    div()
                        .id("preview-text")
                        .size_full()
                        .p(px(24.))
                        .child(body)
                        .overflow_y_scrollbar(),
                ),
            )
            .into_any_element()
    }
}

/// How a row of the tree is drawn, beyond its name.
#[derive(Debug, Clone)]
struct TreeRow {
    icon: assets::IconName,
    /// How far in the row sits: accounts at 0, their folders below.
    depth: usize,
    /// Messages in the folder; `None` for rows that are not folders.
    messages: Option<u64>,
    /// For an account's row: its id and whether its folders are shown.
    account: Option<(i64, bool)>,
    /// For an account's row: whether it has a server to sync with.
    syncs: bool,
    /// For an account's row: the address its mark is coloured by.
    address: Option<SharedString>,
}

type TreeRows = Rc<HashMap<SharedString, TreeRow>>;

/// The folders of an account in the order and hierarchy of a mail program.
/// The tree lists those the user has archived (`Listed::Archived`): a folder
/// without a tick is not there, whatever was archived from it before; that
/// mail is still found under the account and by a search. The restore
/// screen lists every folder the archive holds mail of (`Listed::Held`).
#[derive(Clone, Copy, PartialEq)]
enum Listed {
    Archived,
    Held,
}

fn account_folders(archive: &Archive, account: i64, listed: Listed) -> Vec<FolderNode> {
    let folders = archive
        .folders(account)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|folder| {
            let messages = archive
                .count(&Query {
                    folder: Some(folder.id),
                    ..Query::default()
                })
                .unwrap_or(0);
            // A folder that left the server stays while it has mail.
            let archived = folder.selected && (folder.gone_at.is_none() || messages > 0);
            let wanted = match listed {
                Listed::Archived => archived,
                Listed::Held => messages > 0 || archived,
            };
            wanted.then(|| FolderInfo {
                id: folder.id,
                shown: imap::display_name(&folder.path),
                path: folder.path,
                delimiter: folder.delimiter,
                special_use: folder.special_use,
                messages,
            })
        })
        .collect();
    folders::arrange(folders)
}

/// One row per account, with its folders below it if the account is open,
/// and how to draw each.
///
/// The rows are a flat list that is merely drawn as a tree: clicking a folder
/// that has subfolders should select it, not fold it away.
fn tree_items(
    archive: &Archive,
    expanded: &BTreeSet<i64>,
) -> (Vec<TreeItem>, HashMap<SharedString, TreeRow>) {
    let mut rows = HashMap::new();
    let mut items = Vec::new();
    let mut add = |id: String, label: String, row: TreeRow| {
        let id: SharedString = id.into();
        rows.insert(id.clone(), row);
        items.push(TreeItem::new(id, label));
    };
    add(
        Place::default().tree_id(),
        t!("All messages").to_owned(),
        TreeRow {
            icon: assets::IconName::Mails,
            depth: 0,
            messages: None,
            account: None,
            syncs: false,
            address: None,
        },
    );
    for account in archive.accounts().unwrap_or_default() {
        let place = Place {
            account: Some(account.id),
            folder: None,
        };
        let open = expanded.contains(&account.id);
        add(
            place.tree_id(),
            account_label(&account),
            TreeRow {
                icon: assets::IconName::Mailbox,
                depth: 0,
                messages: None,
                account: Some((account.id, open)),
                syncs: !account.is_local(),
                // A local account has no address; its name colours its mark.
                address: Some(if account.is_local() {
                    account.name.clone().into()
                } else {
                    account.username.clone().into()
                }),
            },
        );
        if !open {
            continue;
        }
        for node in account_folders(archive, account.id, Listed::Archived) {
            let id = match node.id {
                Some(folder) => Place {
                    account: Some(account.id),
                    folder: Some(folder),
                }
                .tree_id(),
                // A level that is not a folder itself; it shows the account's mail.
                None => format!("group:{}:{}", account.id, node.path),
            };
            add(
                id,
                node.name,
                TreeRow {
                    icon: node.role.icon(),
                    depth: node.depth + 1,
                    messages: node.id.map(|_| node.messages),
                    account: None,
                    syncs: false,
                    address: None,
                },
            );
        }
    }
    (items, rows)
}

impl Render for MainView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.report(cx);
        let web = self.shows_page();
        if let Some(page) = &self.page {
            page.set_visible(web, cx);
        }
        // Above the folders: one click opens every account, or closes them.
        let accounts = self.tree_accounts();
        let tree_head = (!accounts.is_empty()).then(|| {
            let all_open = accounts.is_subset(&self.expanded);
            driver::say("tree-all", if all_open { "open" } else { "closed" });
            let (icon, label) = if all_open {
                (assets::IconName::ChevronsDownUp, t!("Collapse all"))
            } else {
                (assets::IconName::ChevronsUpDown, t!("Expand all"))
            };
            div()
                .flex_none()
                .h(px(32.))
                .pl_3()
                .pr_1()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(t!("Accounts and folders")),
                )
                .child(driver::named(
                    "tree-all",
                    Button::new("tree-all")
                        .ghost()
                        .small()
                        .icon(Icon::new(icon))
                        .tooltip(label)
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_all_accounts(cx))),
                ))
        });
        let view = cx.entity().downgrade();
        let rows = self.tree_rows.clone();
        let folders = tree(&self.tree, move |ix, entry, selected, _, cx| {
            let id = entry.item().id.clone();
            let view = view.clone();
            let row = rows.get(&id);
            let muted = cx.theme().muted_foreground;
            let icon = row.map_or(assets::IconName::Folder, |row| row.icon);
            if cfg!(feature = "test-driver") {
                driver::say(
                    "tree",
                    format!(
                        "{ix}|{}|{}|{}|{}",
                        row.map_or(0, |row| row.depth),
                        entry.item().label,
                        row.and_then(|row| row.messages).unwrap_or(0),
                        if selected { "selected" } else { "" }
                    ),
                );
            }
            // A size under the list item's own 16 px.
            let mut name = div()
                .flex_1()
                .truncate()
                .text_size(px(15.))
                .child(entry.item().label.clone());
            // The selected row is marked in the accent, and not by its
            // background alone.
            let mark = if selected { cx.theme().primary } else { muted };
            if selected {
                name = name.font_weight(FontWeight::SEMIBOLD);
            }
            // An account opens and closes on its arrow; the rest of its row
            // selects it, like any other row. Other rows keep the arrow's room
            // empty so that icons line up.
            let arrow = match row.and_then(|row| row.account) {
                Some((account, open)) => {
                    // Heavier than the folders under it, so a size smaller.
                    name = name.font_weight(FontWeight::SEMIBOLD).text_size(px(13.));
                    let toggler = view.clone();
                    div()
                        .id(SharedString::from(format!("toggle-{account}")))
                        .spot(format!("tree-toggle:{ix}"))
                        .flex_none()
                        .size(px(16.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .cursor_pointer()
                        .hover(|style| style.bg(cx.theme().border))
                        .child(
                            Icon::new(if open {
                                assets::IconName::ChevronDown
                            } else {
                                assets::IconName::ChevronRight
                            })
                            .xsmall()
                            .text_color(muted),
                        )
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            toggler
                                .update(cx, |this, cx| this.toggle_account(account, cx))
                                .ok();
                        })
                }
                None => div().id("no-toggle").flex_none().size(px(16.)),
            };
            let mut line = div()
                .flex()
                .items_center()
                .gap_1()
                .w_full()
                .child(arrow)
                .child(match row.and_then(|row| row.address.as_ref()) {
                    // An account is known by its own colour, not by an icon
                    // every account shares.
                    Some(address) => {
                        avatar::account(&entry.item().label, address, 18.).into_any_element()
                    }
                    None => Icon::new(icon).xsmall().text_color(mark).into_any_element(),
                })
                // One line per item: a long name is cut short, not wrapped.
                .child(name);
            if let Some((account, _)) = row.filter(|row| row.syncs).and_then(|row| row.account) {
                let syncer = view.clone();
                line = line.child(
                    Button::new(SharedString::from(format!("sync-account-{account}")))
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(assets::IconName::HardDriveDownload).text_color(muted))
                        .tooltip(t!("Archive this account's mail only"))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            syncer
                                .update(cx, |this, cx| this.start_sync(Some(account), false, cx))
                                .ok();
                        }),
                );
            }
            // An empty folder says so by having no number.
            if let Some(messages) = row.and_then(|row| row.messages).filter(|count| *count > 0) {
                line = line.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(mark)
                        .child(messages.to_string()),
                );
            }
            ListItem::new(ix)
                .selected(selected)
                .py_0()
                .h(px(28.))
                .pl(px(4. + 14. * row.map_or(0, |row| row.depth) as f32))
                .child(line.spot(format!("tree:{ix}")))
                .on_click(move |_, _, cx| {
                    let place = Place::from_tree_id(&id);
                    view.update(cx, |this, cx| this.select_place(place, cx))
                        .ok();
                })
        });

        // The list, with what a right click on a message offers.
        let asker = cx.entity().downgrade();
        let list = self.list.clone();
        let (shown, total) = {
            let messages = self.list.read(cx).delegate();
            (messages.rows.len(), messages.total)
        };
        let status: SharedString = match &self.problem {
            Some(problem) => problem.clone(),
            None if (shown as u64) < total => t!(
                "{total} messages, {shown} loaded",
                total = total,
                shown = shown
            )
            .into(),
            None => t!("{total} messages", total = total).into(),
        };
        let status_color = if self.problem.is_some() {
            cx.theme().red
        } else {
            cx.theme().muted_foreground
        };
        // What the list is showing, and how much of it.
        let strip = div()
            .h(px(40.))
            .flex_none()
            .px(px(14.))
            .flex()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_none()
                    .max_w(px(180.))
                    .truncate()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.place_name()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_right()
                    .text_xs()
                    .text_color(status_color)
                    .child(status),
            );
        let messages = div()
            .flex_1()
            .min_h_0()
            .child(List::new(&self.list))
            // Delete removes what is marked; Ctrl+A marks everything loaded.
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let keys = &event.keystroke;
                if keys.key == "delete" {
                    this.ask_delete_marked(cx);
                } else if keys.key == "a" && keys.modifiers.secondary(cx) {
                    this.mark_all(cx);
                }
            }))
            // The menu may reach over the message; the web view would
            // cover it.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.page_covered = true;
                    cx.notify();
                }),
            )
            .context_menu(move |menu, _, cx| {
                // A right click on one of several marked rows is about all
                // of them; anywhere else it is about the row under it.
                let clicked = {
                    let messages = list.read(cx).delegate();
                    messages
                        .right_clicked
                        .map(|row| messages.acted_on(row))
                        .unwrap_or_default()
                };
                if clicked.is_empty() {
                    return menu;
                }
                let label = if clicked.len() > 1 {
                    t!(
                        "Delete {count} messages from the archive…",
                        count = clicked.len()
                    )
                } else {
                    t!("Delete from the archive…").to_owned()
                };
                let asker = asker.clone();
                let exporter = asker.clone();
                let exported: Vec<ContentHash> = clicked.iter().map(|(hash, _)| *hash).collect();
                let export = if clicked.len() > 1 {
                    t!("Export {count} messages…", count = clicked.len())
                } else {
                    t!("Export…").to_owned()
                };
                // One message can be handed to the mail program; several
                // would open a window each.
                let menu = match clicked.as_slice() {
                    [(hash, subject)] => {
                        let (hash, subject) = (*hash, subject.clone());
                        let opener = asker.clone();
                        menu.item(
                            PopupMenuItem::new(t!("Open in the default mail program"))
                                .icon(Icon::new(assets::IconName::ExternalLink))
                                .on_click(move |_, _, cx| {
                                    opener
                                        .update(cx, |this, cx| {
                                            this.hand_to_mail_program(hash, &subject, cx)
                                        })
                                        .ok();
                                }),
                        )
                    }
                    _ => menu,
                };
                menu.item(
                    PopupMenuItem::new(export)
                        .icon(Icon::new(assets::IconName::Upload))
                        .on_click(move |_, window, cx| {
                            let exported = exported.clone();
                            exporter
                                .update(cx, |this, cx| {
                                    this.open_transfer(Some(exported), window, cx)
                                })
                                .ok();
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new(label)
                        .icon(Icon::new(assets::IconName::Trash).text_color(cx.theme().red))
                        .on_click(move |_, _, cx| {
                            let clicked = clicked.clone();
                            asker
                                .update(cx, |this, cx| this.ask_delete(clicked, cx))
                                .ok();
                        }),
                )
            });

        let messages = div()
            .size_full()
            .flex()
            .flex_col()
            .child(strip)
            .child(messages);

        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                TitleBar::new()
                    .h(px(brand::TITLE_BAR_HEIGHT))
                    // The mark is the app's own menu. Like the cog, it
                    // occludes so that Windows leaves it its clicks.
                    .child(
                        div().flex_none().occlude().child(driver::named(
                            "app-menu",
                            Button::new("app-menu")
                                .ghost()
                                .small()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(brand::mark(20., cx.theme().mode.is_dark()))
                                        .child("ImapBro")
                                        .child(
                                            Icon::new(assets::IconName::ChevronDown)
                                                .xsmall()
                                                .text_color(cx.theme().muted_foreground),
                                        ),
                                )
                                .dropdown_menu({
                                    let view = cx.entity().downgrade();
                                    move |menu, _, _| {
                                        let log = view.clone();
                                        let errors = view.clone();
                                        let license = view.clone();
                                        let about = view.clone();
                                        menu.item(
                                            PopupMenuItem::new(t!("Archiving log"))
                                                .icon(Icon::new(assets::IconName::ScrollText))
                                                .on_click(move |_, _, cx| {
                                                    log.update(cx, |this, cx| this.open_log(cx))
                                                        .ok();
                                                }),
                                        )
                                        .item(
                                            PopupMenuItem::new(t!("Error log"))
                                                .icon(Icon::new(assets::IconName::TriangleAlert))
                                                .on_click(move |_, _, cx| {
                                                    errors
                                                        .update(cx, |this, cx| {
                                                            this.show_error_log(cx)
                                                        })
                                                        .ok();
                                                }),
                                        )
                                        .item(
                                            PopupMenuItem::new(t!("License"))
                                                .icon(Icon::new(assets::IconName::KeyRound))
                                                .on_click(move |_, window, cx| {
                                                    license
                                                        .update(cx, |this, cx| {
                                                            this.open_license(window, cx)
                                                        })
                                                        .ok();
                                                }),
                                        )
                                        .item(
                                            PopupMenuItem::new(t!("Help"))
                                                .icon(Icon::new(
                                                    assets::IconName::CircleQuestionMark,
                                                ))
                                                .on_click(|_, _, cx| brand::open_help(cx)),
                                        )
                                        .item(
                                            PopupMenuItem::new(t!("About ImapBro"))
                                                .icon(Icon::new(assets::IconName::Info))
                                                .on_click(move |_, _, cx| {
                                                    about
                                                        .update(cx, |this, cx| {
                                                            this.about = true;
                                                            cx.notify();
                                                        })
                                                        .ok();
                                                }),
                                        )
                                    }
                                }),
                        )),
                    )
                    // On the right, before the window's own buttons.
                    .child(
                        // Occluding takes it out of the area that drags the
                        // window, where Windows would keep the click.
                        div().flex_none().pr_1().occlude().child(driver::named(
                            "settings",
                            Button::new("settings")
                                .ghost()
                                .small()
                                .icon(Icon::new(assets::IconName::Settings))
                                .tooltip(t!("Settings"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_settings(window, cx)
                                })),
                        )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .p_2()
                    // A tint of the accent sets the row of tools apart
                    // from the mail below it.
                    .bg(cx.theme().primary.opacity(if cx.theme().mode.is_dark() {
                        0.14
                    } else {
                        0.08
                    }))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .flex_1()
                            .max_w(px(600.))
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div().flex_1().min_w_0().spot("search").child(
                                    Input::new(&self.search).cleanable(true).prefix(
                                        Icon::new(assets::IconName::Search)
                                            .small()
                                            .text_color(cx.theme().muted_foreground),
                                    ),
                                ),
                            )
                            .child(driver::named(
                                "advanced-search",
                                Button::new("advanced-search")
                                    .ghost()
                                    .icon(Icon::new(assets::IconName::SlidersHorizontal))
                                    .tooltip(t!("Advanced search"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_search(window, cx)
                                    })),
                            ))
                            .child(self.render_saved_searches(cx)),
                    )
                    // The actions stand apart from the search: they are about
                    // the archive, not about what is being looked for.
                    .child(
                        div()
                            .flex_none()
                            .ml_auto()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(driver::named(
                                "sync",
                                Button::new("sync")
                                    .primary()
                                    .icon(Icon::new(assets::IconName::HardDriveDownload))
                                    .label(t!("Archive mail"))
                                    .disabled(self.working || self.restore.is_some())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.start_sync(None, false, cx)
                                    })),
                            ))
                            .child(driver::named(
                                "restore",
                                Button::new("restore")
                                    .outline()
                                    .icon(Icon::new(assets::IconName::Undo2))
                                    .label(t!("Restore mail…"))
                                    .disabled(self.working || self.restore.is_some())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_restore(window, cx)
                                    })),
                            ))
                            .child(driver::named(
                                "transfer",
                                Button::new("transfer")
                                    .outline()
                                    .icon(Icon::new(assets::IconName::ArrowLeftRight))
                                    .label(t!("Import / export…"))
                                    .disabled(self.working || self.restore.is_some())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_transfer(None, window, cx)
                                    })),
                            ))
                            .child(driver::named(
                                "accounts",
                                Button::new("accounts")
                                    .outline()
                                    .icon(Icon::new(assets::IconName::Users))
                                    .label(t!("Accounts…"))
                                    .disabled(self.working || self.restore.is_some())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_account_form(window, cx)
                                    })),
                            ))
                            .child(driver::named(
                                "archive",
                                Button::new("archive")
                                    .outline()
                                    .icon(Icon::new(assets::IconName::HardDrive))
                                    .label(t!("Archive…"))
                                    .disabled(self.working || self.restore.is_some())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_archive_view(window, cx)
                                    })),
                            )),
                    ),
            )
            .children(self.render_pending(cx))
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("main")
                        .child(
                            resizable_panel()
                                .size(px(270.))
                                .size_range(px(160.)..px(500.))
                                .child(
                                    div()
                                        .size_full()
                                        .flex()
                                        .flex_col()
                                        .text_sm()
                                        .bg(cx.theme().secondary.opacity(0.45))
                                        .children(tree_head)
                                        .child(div().flex_1().min_h_0().p_1().child(folders))
                                        // When the archive was last brought
                                        // up to date, under the folders it
                                        // is about.
                                        .children(self.last_sync.map(|at| {
                                            div()
                                                .flex_none()
                                                .px_3()
                                                .py_2()
                                                .border_t_1()
                                                .border_color(cx.theme().border.opacity(0.5))
                                                .truncate()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(t!(
                                                    "Last archived: {time}",
                                                    time = list_time(Some(at), when::now())
                                                ))
                                        })),
                                ),
                        )
                        .child(
                            resizable_panel()
                                .size(px(400.))
                                .size_range(px(240.)..px(900.))
                                .child(messages),
                        )
                        .child(
                            resizable_panel().child(
                                div()
                                    .size_full()
                                    .on_mouse_move(cx.listener(|this, _, _, cx| {
                                        if this.page_covered {
                                            this.page_covered = false;
                                            cx.notify();
                                        }
                                    }))
                                    .child(self.render_preview(cx)),
                            ),
                        ),
                ),
            )
            .children(self.render_job_bar(cx))
            .children(self.render_sync_panel(cx))
            .children(self.render_confirm(cx))
            .children(self.restore.clone())
            .children(self.account_form.clone())
            .children(self.archive_view.clone())
            .children(self.settings_view.clone())
            .children(self.log_view.clone())
            .children(self.search_view.clone())
            .children(self.license_view.clone())
            .children(self.render_about(cx))
            .children(self.transfer.clone())
    }
}

/// What fills the window: an archive, or the question of which archive.
struct Shell {
    main: Option<Entity<MainView>>,
    welcome: Option<Entity<Welcome>>,
    /// An archive the welcome screen opened, on its way to being shown.
    chosen: Option<(Archive, PathBuf)>,
    _subscription: Option<Subscription>,
}

impl Shell {
    /// Opens the archive at `path`, or asks for one if there is none or it
    /// cannot be opened.
    fn new(
        path: Option<PathBuf>,
        start: Start,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut shell = Self {
            main: None,
            welcome: None,
            chosen: None,
            _subscription: None,
        };
        match path.map(|path| open_at(&path).map(|archive| (archive, path))) {
            Some(Ok((archive, dir))) => shell.show_archive(archive, dir, start, window, cx),
            Some(Err(problem)) => shell.ask(Some(problem.into()), window, cx),
            None => shell.ask(None, window, cx),
        }
        shell
    }

    fn show_archive(
        &mut self,
        archive: Archive,
        dir: PathBuf,
        start: Start,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title: SharedString = format!("ImapBro — {}", dir.display()).into();
        window.set_window_title(&title);
        self.main = Some(cx.new(|cx| MainView::new(archive, dir, title, start, window, cx)));
        self.welcome = None;
        self._subscription = None;
    }

    fn ask(&mut self, problem: Option<SharedString>, window: &mut Window, cx: &mut Context<Self>) {
        window.set_window_title("ImapBro");
        let welcome = cx.new(|cx| Welcome::new(problem, window, cx));
        self._subscription = Some(cx.subscribe_in(
            &welcome,
            window,
            |this, welcome, event: &WelcomeEvent, window, cx| {
                let WelcomeEvent::Chosen { path, create } = event;
                let opened = if *create {
                    create_at(path)
                } else {
                    open_at(path)
                };
                match opened {
                    Ok(archive) => {
                        // The main view builds a web view, and building one
                        // lets the system deliver other events meanwhile.
                        // That must not happen inside this event, with the
                        // welcome screen's blinking cursor still scheduled:
                        // let the welcome screen go first, then build.
                        this.chosen = Some((archive, path.clone()));
                        this.welcome = None;
                        this._subscription = None;
                        cx.spawn_in(window, async move |this, cx| {
                            this.update_in(cx, |this, window, cx| {
                                if let Some((archive, dir)) = this.chosen.take() {
                                    this.show_archive(archive, dir, Start::default(), window, cx);
                                }
                                cx.notify();
                            })
                            .ok();
                        })
                        .detach();
                    }
                    Err(problem) => {
                        welcome.update(cx, |welcome, cx| welcome.failed(problem.into(), cx));
                    }
                }
                cx.notify();
            },
        ));
        self.welcome = Some(welcome);
    }
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        driver::frame();
        driver::say(
            "screen",
            if self.main.is_some() {
                "archive"
            } else {
                "welcome"
            },
        );
        div()
            .size_full()
            .children(self.main.clone())
            .children(self.welcome.clone())
    }
}

/// What the command line asks for.
///
/// Usage: `imapbro-app [<archive>] [--search TEXT] [--select ROW]
/// [--background]`. Without an archive, the one that was open last is
/// opened.
fn arguments() -> (Option<PathBuf>, Start) {
    let mut path = None;
    let mut start = Start::default();
    let mut arguments = std::env::args_os().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.to_str() {
            Some("--search") => {
                start.search = arguments
                    .next()
                    .map(|text| text.to_string_lossy().into_owned());
            }
            Some("--select") => {
                start.select = arguments
                    .next()
                    .and_then(|row| row.to_str().and_then(|row| row.parse().ok()));
            }
            Some(autostart::FLAG) => start.background = true,
            _ => path = Some(PathBuf::from(argument)),
        }
    }
    let path = path.or_else(|| Settings::load().last_archive.map(PathBuf::from));
    (path, start)
}

/// Brings the archive at `path` up to date and opens it for the window to
/// read, and remembers it as the archive to open next time.
fn open_at(path: &Path) -> Result<Archive, String> {
    let cannot_open = |error: ArchiveError| {
        t!(
            "The archive {path} cannot be opened: {error}",
            path = path.display(),
            error = error_chain(&error)
        )
    };
    // Bring the archive up to date as a writer, then let go of it: the window
    // only reads. If another process is writing, read what there is.
    match Archive::open(path) {
        Ok(mut writer) => {
            writer.index_pending(&mut |_| {}).map_err(|error| {
                t!(
                    "The search index cannot be updated: {error}",
                    error = error_chain(&error)
                )
            })?;
        }
        Err(ArchiveError::Locked) => {}
        Err(ArchiveError::NotAnArchive(_)) => {
            return Err(t!("There is no archive in {path}.", path = path.display()));
        }
        Err(error) => return Err(cannot_open(error)),
    }
    let archive = Archive::open_read_only(path).map_err(cannot_open)?;
    let mut settings = Settings::load();
    let opened = path.to_string_lossy().into_owned();
    if settings.last_archive.as_deref() != Some(opened.as_str()) {
        settings.last_archive = Some(opened);
        settings.save();
    }
    Ok(archive)
}

/// Makes a new, empty archive in `path` and opens it.
fn create_at(path: &Path) -> Result<Archive, String> {
    Archive::create(path).map_err(|error| {
        t!(
            "Cannot create an archive in {path}: {error}",
            path = path.display(),
            error = error_chain(&error)
        )
    })?;
    open_at(path)
}

/// The fonts that travel with the app, so that it looks the same everywhere.
const FONTS: [&[u8]; 5] = [
    include_bytes!("../assets/fonts/IBMPlexSans-Regular.ttf"),
    include_bytes!("../assets/fonts/IBMPlexSans-Italic.ttf"),
    include_bytes!("../assets/fonts/IBMPlexSans-Medium.ttf"),
    include_bytes!("../assets/fonts/IBMPlexSans-SemiBold.ttf"),
    include_bytes!("../assets/fonts/IBMPlexSans-Bold.ttf"),
];

/// The font the app is drawn in unless the settings say otherwise.
const DEFAULT_FONT: &str = "IBM Plex Sans";

/// Environment variable that names the font to draw the app in, for trying
/// fonts out; the settings file's `font` does the same for good.
const FONT_VARIABLE: &str = "IMAPBRO_FONT";

/// Where the window opens: where it was closed, if that is known and sane.
fn window_bounds(settings: &Settings, cx: &App) -> WindowBounds {
    match settings.window {
        Some(place) if place.width >= 600. && place.height >= 400. => {
            let bounds = Bounds {
                origin: point(px(place.x), px(place.y)),
                size: size(px(place.width), px(place.height)),
            };
            if place.maximized {
                WindowBounds::Maximized(bounds)
            } else {
                WindowBounds::Windowed(bounds)
            }
        }
        _ => WindowBounds::Windowed(Bounds::centered(None, size(px(1280.), px(800.)), cx)),
    }
}

/// Remembers where the window is, when it is about to close.
fn remember_window(window: &Window) {
    // A window that was never on the screen is nowhere worth remembering.
    if tray::never_shown(window) {
        return;
    }
    let (bounds, maximized) = match window.window_bounds() {
        // A minimized window says where it will be when it comes back, but
        // not that it will fill the screen there.
        WindowBounds::Windowed(bounds) => (bounds, tray::comes_back_maximized(window)),
        WindowBounds::Maximized(bounds) => (bounds, true),
        // Full screen is not a place to come back to.
        WindowBounds::Fullscreen(bounds) => (bounds, false),
    };
    let mut settings = Settings::load();
    settings.window = Some(WindowPlace {
        x: f32::from(bounds.origin.x),
        y: f32::from(bounds.origin.y),
        width: f32::from(bounds.size.width),
        height: f32::from(bounds.size.height),
        maximized,
    });
    settings.save();
}

/// Does what the icon in the notification area, or its menu, asked for,
/// or a second start of the app (`instance.rs`).
fn tray_asked(asked: tray::Asked, shell: &WeakEntity<Shell>, window: &mut Window, cx: &mut App) {
    match asked {
        tray::Asked::Show => tray::bring_back(window),
        tray::Asked::Archive => {
            let started = shell
                .update(cx, |shell, cx| {
                    shell
                        .main
                        .as_ref()
                        .is_some_and(|main| main.update(cx, MainView::sync_from_the_tray))
                })
                .unwrap_or(false);
            if !started {
                tray::bring_back(window);
            }
        }
        tray::Asked::Quit => {
            remember_window(window);
            window.remove_window();
        }
    }
}

fn main() {
    // A start that asks for nothing, as the Start menu's does, brings up
    // the window of the app that already runs, if one does. Before
    // anything else: this start then leaves no trace, in the log or among
    // the files the first one opened.
    let asks: Vec<_> = std::env::args_os().skip(1).collect();
    if asks.is_empty() && instance::hand_over() {
        return;
    }
    // Started by Windows when the user signed in, with the app running
    // already: there is nothing to do, and no window to bring up.
    if asks.len() == 1 && asks[0] == autostart::FLAG && instance::runs() {
        return;
    }
    log::start();
    let _ = std::fs::remove_dir_all(opened_attachments_dir());
    let settings = Settings::load();
    i18n::choose_language(settings.language.as_deref());
    when::set_style(when::DateStyle::from_code(settings.date_format.as_deref()));
    when::set_zone(settings.time_zone.as_deref());
    let (path, start) = arguments();
    let mut asked = tray::listen();
    instance::serve();
    application().with_assets(assets::AllAssets).run(move |cx| {
        gpui_kit::init(cx);
        let settings = Settings::load();
        let _ = cx
            .text_system()
            .add_fonts(FONTS.iter().map(|font| (*font).into()).collect());
        let font = std::env::var(FONT_VARIABLE)
            .ok()
            .or(settings.font.clone())
            .filter(|font| !font.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_FONT.to_owned());
        Theme::global_mut(cx).font_family = font.into();
        let appearance = theme::Appearance::from_code(settings.appearance.as_deref());
        // Started by Windows, with the icon in the notification area
        // wanted: the icon is all there is to see until the user asks for
        // the window.
        let unseen = start.background && settings.minimize_to_tray;
        let options = WindowOptions {
            window_bounds: Some(window_bounds(&settings, cx)),
            show: !unseen,
            focus: !unseen,
            ..TitleBar::window_options()
        };
        let opened_window = open_window(options, cx, |window, cx| {
            theme::set(appearance, Some(window), cx);
            window
                .observe_window_appearance(theme::system_changed)
                .detach();
            window.on_window_should_close(cx, |window, _| {
                remember_window(window);
                true
            });
            driver::start(window, cx);
            let shell = cx.new(|cx| Shell::new(path, start, window, cx));
            tray::apply(cx);
            // Without the icon nobody could reach a window that is not
            // shown.
            if unseen && !tray::is_on(cx) {
                window.activate_window();
            }
            // With the icon there, a minimized window leaves the taskbar.
            window
                .observe_window_visibility(|visibility, window, cx| {
                    if !visibility.is_visible() {
                        tray::put_away(window, cx);
                    }
                })
                .detach();
            let listener = shell.downgrade();
            window
                .spawn(cx, async move |cx| {
                    while let Some(asked) = asked.next().await {
                        let reached =
                            cx.update(|window, cx| tray_asked(asked, &listener, window, cx));
                        if reached.is_err() {
                            break;
                        }
                    }
                })
                .detach();
            shell
        })
        .map(|_| ());
        opened_window.expect("failed to open the window");
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                log::note("app", "closed");
                instance::leave();
                cx.quit();
            }
        })
        .detach();
    });
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use chrono::{Local, TimeZone};

    use super::{mark, months, sync_is_due};

    #[test]
    fn a_sync_by_the_clock_waits_a_whole_interval_after_the_last_one() {
        let minutes = |count: u64| std::time::Duration::from_secs(count * 60);
        let every = minutes(30);
        // Never synced at all: now.
        assert!(sync_is_due(None, None, every));
        // Synced by someone a while ago, not yet by this window.
        assert!(!sync_is_due(None, Some(minutes(5)), every));
        assert!(sync_is_due(None, Some(minutes(31)), every));
        // Once this window has tried, its own attempt is what counts, even
        // if nothing got into the log because the attempt failed.
        assert!(!sync_is_due(Some(minutes(29)), Some(minutes(300)), every));
        assert!(sync_is_due(Some(minutes(30)), Some(minutes(1)), every));
    }

    #[test]
    fn rows_are_grouped_by_month_in_the_order_they_come() {
        let at = |year, month, day| {
            Local
                .with_ymd_and_hms(year, month, day, 12, 0, 0)
                .single()
                .map(|time| time.timestamp())
        };
        let dates = [
            at(2026, 11, 27),
            at(2026, 11, 2),
            at(2026, 10, 31),
            at(2025, 10, 5),
            None,
            None,
        ];
        let runs: Vec<_> = months(dates.into_iter())
            .into_iter()
            .map(|run| (run.when, run.start, run.len))
            .collect();
        assert_eq!(
            runs,
            vec![
                (Some((2026, 11)), 0, 2),
                (Some((2026, 10)), 2, 1),
                (Some((2025, 10)), 3, 1),
                (None, 4, 2),
            ]
        );
        assert!(months(std::iter::empty()).is_empty());
    }

    #[test]
    fn clicks_mark_one_row_some_rows_or_a_range() {
        let mut marked = BTreeSet::new();
        let mut anchor = None;
        let mut click = |row, ctrl, shift| {
            mark(&mut marked, &mut anchor, row, ctrl, shift);
            marked.iter().copied().collect::<Vec<_>>()
        };
        assert_eq!(click(3, false, false), vec![3]);
        // Ctrl adds a row, and takes it away again.
        assert_eq!(click(7, true, false), vec![3, 7]);
        assert_eq!(click(3, true, false), vec![7]);
        // Shift marks from where the marking last started, either way round.
        assert_eq!(click(5, false, true), vec![3, 4, 5]);
        assert_eq!(click(1, false, true), vec![1, 2, 3]);
        // Ctrl and Shift together add a range to what is marked.
        assert_eq!(click(9, true, false), vec![1, 2, 3, 9]);
        assert_eq!(click(11, true, true), vec![1, 2, 3, 9, 10, 11]);
        // A plain click starts over.
        assert_eq!(click(2, false, false), vec![2]);
    }
}

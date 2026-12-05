//! Putting archived mail back on an IMAP server.
//!
//! A restore is planned first and executed second. The plan maps each source
//! folder to a destination folder and works out which messages the destination
//! already holds, so that running a restore twice, or resuming one that was
//! cut short, never duplicates mail. Printing the plan is the dry run.
//!
//! A message counts as already present in a destination folder when
//!
//! - restore put it there before and the UID it got then still exists, or
//! - the archive saw it there during a sync and that UID still exists, or
//! - a message nobody told the archive about has the same Message-ID, or
//! - such a message has no Message-ID and is the same, byte for byte, or
//! - a message the archive saw there under other bytes, because the server
//!   stores mail otherwise than it is given it, has the same Message-ID.
//!
//! Each message the destination holds answers for one message to restore:
//! a folder that held the same message twice gets it back twice.

use std::collections::{HashMap, HashSet};

use crate::archive::{ArchiveError, Batch, Event, Folder, RestoreItem, Scope, now};
use crate::imap::{self, Connection, ImapError, ServerFolder, mutf7};
use crate::transfer::ExportScope;
use crate::{Archive, ContentHash};

/// Messages appended between two commits of the restore log.
const LOG_EVERY: usize = 25;
/// Messages downloaded at once to compare them by content.
const COMPARE_AT_ONCE: usize = 20;

/// What a destination folder holds, as far as that can be told: the
/// messages the archive knows by their UID, and of the others the
/// Message-IDs. Others without a Message-ID are compared by content, once
/// it is known that a message of their size is wanted.
#[derive(Debug, Default)]
struct Held {
    /// For each message known to be there, the flags of each copy.
    hashes: HashMap<ContentHash, Vec<Vec<String>>>,
    /// The same for each Message-ID of the messages nothing explains.
    ids: HashMap<String, Vec<Vec<String>>>,
    /// UID and size of messages that nothing explains and that have no
    /// Message-ID.
    nameless: Vec<(u32, u32)>,
}

impl Held {
    /// Looks at the folder that is open. `explained` says which message the
    /// archive knows to be at which UID.
    async fn look(
        connection: &mut Connection,
        explained: &HashMap<u32, ContentHash>,
    ) -> Result<Self, ImapError> {
        let mut held = Self::default();
        let mut strangers = HashMap::new();
        let mut unexplained = Vec::new();
        for message in connection.list_messages().await? {
            match explained.get(&message.uid) {
                Some(hash) => held
                    .hashes
                    .entry(*hash)
                    .or_default()
                    .push(lasting(&message.flags)),
                None => {
                    unexplained.push(message.uid);
                    strangers.insert(message.uid, message);
                }
            }
        }
        for (uid, id) in connection.message_ids(&unexplained).await? {
            let Some(message) = strangers.get(&uid) else {
                continue;
            };
            match id {
                Some(id) => held
                    .ids
                    .entry(id)
                    .or_default()
                    .push(lasting(&message.flags)),
                None => held.nameless.push((uid, message.size)),
            }
        }
        Ok(held)
    }

    /// Whether the folder has messages that can only be told by reading
    /// what is to be sent.
    fn has_strangers(&self) -> bool {
        !self.ids.is_empty() || !self.nameless.is_empty()
    }

    /// Downloads the messages without a Message-ID whose size is one of
    /// `sizes`, so that they can be told by what they are.
    async fn compare_by_content(
        &mut self,
        connection: &mut Connection,
        sizes: &HashSet<u64>,
    ) -> Result<(), ImapError> {
        let (alike, other): (Vec<_>, Vec<_>) = std::mem::take(&mut self.nameless)
            .into_iter()
            .partition(|(_, size)| sizes.contains(&u64::from(*size)));
        self.nameless = other;
        let uids: Vec<u32> = alike.iter().map(|(uid, _)| *uid).collect();
        for chunk in uids.chunks(COMPARE_AT_ONCE) {
            for message in connection.fetch_messages(chunk).await? {
                self.hashes
                    .entry(ContentHash::of(&message.raw))
                    .or_default()
                    .push(lasting(&message.flags));
            }
        }
        Ok(())
    }

    /// Whether the folder holds a copy of this message with these flags; if
    /// so, that copy is spoken for and does not answer for another.
    fn take_alike(&mut self, hash: &ContentHash, id: Option<&str>, flags: &[String]) -> bool {
        let flags = lasting(flags);
        let take = |copies: Option<&mut Vec<Vec<String>>>| {
            let Some(copies) = copies else {
                return false;
            };
            match copies.iter().position(|copy| *copy == flags) {
                Some(index) => {
                    copies.swap_remove(index);
                    true
                }
                None => false,
            }
        };
        take(self.hashes.get_mut(hash)) || id.is_some_and(|id| take(self.ids.get_mut(id)))
    }

    /// Whether the folder holds this very message, whatever its flags; if
    /// so, that copy is spoken for and does not answer for another.
    fn take_same(&mut self, hash: &ContentHash) -> bool {
        self.hashes
            .get_mut(hash)
            .is_some_and(|copies| copies.pop().is_some())
    }

    /// Whether the folder holds a message with this Message-ID that has
    /// not answered for another yet; if so, it now has.
    fn take_named(&mut self, id: &str) -> bool {
        self.ids
            .get_mut(id)
            .is_some_and(|copies| copies.pop().is_some())
    }

    /// Files the messages that are known to be there, and that no wanted
    /// message turned out to be, under their Message-IDs, read from the
    /// archive. Returns whether there were any.
    fn name_what_is_left(&mut self, archive: &Archive) -> bool {
        let mut any = false;
        for (hash, copies) in std::mem::take(&mut self.hashes) {
            if copies.is_empty() {
                continue;
            }
            let id = archive
                .read_message(&hash)
                .ok()
                .and_then(|raw| imap::message_id(&raw));
            if let Some(id) = id {
                any = true;
                self.ids.entry(id).or_default().extend(copies);
            }
        }
        any || !self.ids.is_empty()
    }
}

/// The flags that a restore carries over, in one order.
fn lasting(flags: &[String]) -> Vec<String> {
    let mut flags: Vec<String> = flags
        .iter()
        .filter(|flag| !matches!(flag.as_str(), "\\Deleted" | "\\Recent"))
        .cloned()
        .collect();
    flags.sort();
    flags
}

/// Sorts the messages wanted in a destination folder into those to send and
/// the number that are there already. `sent_here` are the messages other
/// source folders already send to that folder; what is sent is added to it.
async fn settle(
    archive: &Archive,
    connection: &mut Connection,
    mut held: Held,
    items: Vec<RestoreItem>,
    sent_here: &mut HashSet<ContentHash>,
) -> Result<(Vec<RestoreItem>, u64), ImapError> {
    let id_of = |item: &RestoreItem| {
        archive
            .read_message(&item.hash)
            .ok()
            .and_then(|raw| imap::message_id(&raw))
    };
    // The Message-IDs of what is wanted are read only when they can
    // matter: at once if the folder holds something the archive cannot
    // place, later if it holds something under other bytes.
    let mut ids: Vec<Option<Option<String>>> = if held.has_strangers() {
        items.iter().map(|item| Some(id_of(item))).collect()
    } else {
        vec![None; items.len()]
    };
    if !held.nameless.is_empty() {
        let sizes: HashSet<u64> = items
            .iter()
            .zip(&ids)
            .filter(|(_, id)| matches!(id, Some(None)))
            .map(|(item, _)| item.size)
            .collect();
        held.compare_by_content(connection, &sizes).await?;
    }

    let sent_before = sent_here.clone();
    // Where the folder holds a message more than once, each copy there
    // answers first for the wanted copy that has its flags, so that the
    // one sent is the one that is missing.
    let mut there: Vec<bool> = items
        .iter()
        .zip(&ids)
        .map(|(item, id)| {
            let id = id.as_ref().and_then(|id| id.as_deref());
            !sent_before.contains(&item.hash) && held.take_alike(&item.hash, id, &item.flags)
        })
        .collect();
    // Then by what it is, whatever its flags.
    for (item, there) in items.iter().zip(&mut there) {
        *there = *there || sent_before.contains(&item.hash) || held.take_same(&item.hash);
    }
    // A server may store a message otherwise than it was given it. Once
    // the archive has synced such a folder it knows those messages, under
    // other bytes; they answer by their Message-ID, like any the archive
    // does not know.
    if there.iter().any(|there| !there) && held.name_what_is_left(archive) {
        for ((item, id), _) in items
            .iter()
            .zip(&mut ids)
            .zip(&there)
            .filter(|(_, there)| !**there)
        {
            id.get_or_insert_with(|| id_of(item));
        }
    }
    for ((_, id), there) in items.iter().zip(&ids).zip(&mut there) {
        if !*there && let Some(Some(id)) = id {
            *there = held.take_named(id);
        }
    }

    let mut messages = Vec::new();
    let mut already_there = 0;
    for (item, there) in items.into_iter().zip(there) {
        if there {
            already_there += 1;
        } else {
            sent_here.insert(item.hash);
            messages.push(item);
        }
    }
    Ok((messages, already_there))
}

#[derive(Debug, thiserror::Error)]
pub enum RestoreError {
    #[error(transparent)]
    Imap(#[from] ImapError),
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    #[error("the source account has no folder named {0:?}")]
    UnknownFolder(String),
    #[error("{0} holds imported mail and has no server to restore to")]
    LocalDestination(String),
}

/// Refuses an account that mail cannot be restored into: a local account can
/// be the source of a restore, never its destination. [`plan`] checks this
/// itself; a front end calls it to say so before it tries to connect.
pub fn check_destination(archive: &Archive, account_id: i64) -> Result<(), RestoreError> {
    let accounts = archive.accounts()?;
    match accounts.iter().find(|account| account.id == account_id) {
        Some(account) if account.is_local() => {
            Err(RestoreError::LocalDestination(account.name.clone()))
        }
        Some(_) => Ok(()),
        None => Err(ArchiveError::UnknownAccount(account_id).into()),
    }
}

/// What to restore and where.
#[derive(Debug, Clone)]
pub struct Request {
    /// Account whose archived mail is restored.
    pub source_account: i64,
    /// Account the plan's connection is logged in to.
    pub destination_account: i64,
    /// Source folders by name, decoded or as stored; empty means all of them.
    pub folders: Vec<String>,
    pub scope: Scope,
    /// Restore everything below this destination folder instead of into the
    /// folders of the same name.
    pub into: Option<String>,
    /// Source folder name → destination folder name, overriding the mapping.
    pub mappings: Vec<(String, String)>,
}

/// One source folder's part of a plan.
#[derive(Debug, Clone)]
pub struct FolderPlan {
    pub source: Folder,
    /// Destination folder, named as the server spells or will spell it.
    pub destination: String,
    pub destination_exists: bool,
    /// Messages to append, oldest first.
    pub messages: Vec<RestoreItem>,
    /// Messages in scope that the destination folder already holds.
    pub already_there: u64,
}

impl FolderPlan {
    pub fn bytes(&self) -> u64 {
        self.messages.iter().map(|message| message.size).sum()
    }
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub destination_account: i64,
    pub folders: Vec<FolderPlan>,
    layout: Layout,
    existing: HashSet<String>,
}

/// How far the restore of a folder has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub restored: u64,
    pub to_restore: u64,
}

/// A message the server would not take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub hash: ContentHash,
    pub reason: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FolderReport {
    /// The destination folder did not exist and was created.
    pub created: bool,
    pub restored: u64,
    pub restored_bytes: u64,
    pub failed: Vec<Failure>,
}

#[derive(Debug)]
pub struct FolderOutcome {
    /// Index into [`Plan::folders`].
    pub folder: usize,
    pub result: Result<FolderReport, RestoreError>,
}

/// How an account names its folders: the hierarchy separator and the prefix
/// every folder but INBOX carries on servers that keep personal folders under
/// INBOX (`INBOX.Sent` on Courier and many cPanel hosts).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Layout {
    delimiter: Option<String>,
    prefix: String,
}

impl Layout {
    fn of<'a>(folders: impl Iterator<Item = (&'a str, Option<&'a str>)> + Clone) -> Self {
        let delimiter = folders
            .clone()
            .find_map(|(_, delimiter)| delimiter)
            .map(str::to_owned);
        let mut prefix = String::new();
        if let Some(delimiter) = &delimiter {
            let under_inbox = format!("INBOX{delimiter}");
            let mut others = folders
                .map(|(name, _)| name)
                .filter(|name| !name.eq_ignore_ascii_case("INBOX"))
                .peekable();
            if others.peek().is_some() && others.all(|name| name.starts_with(&under_inbox)) {
                prefix = under_inbox;
            }
        }
        Self { delimiter, prefix }
    }

    /// Splits a folder name of this account into decoded path components,
    /// without the account's prefix.
    fn components(&self, name: &str) -> Vec<String> {
        let bare = name.strip_prefix(&self.prefix).unwrap_or(name);
        let decoded = imap::display_name(bare);
        match &self.delimiter {
            Some(delimiter) => decoded
                .split(delimiter.as_str())
                .map(str::to_owned)
                .collect(),
            None => vec![decoded],
        }
    }

    /// Builds this account's name for a folder with the given components.
    fn name(&self, components: &[String]) -> String {
        if let [only] = components
            && only.eq_ignore_ascii_case("INBOX")
        {
            return "INBOX".to_owned();
        }
        let delimiter = self.delimiter.as_deref().unwrap_or("_");
        // A component must not contain the separator, or it would turn into
        // extra levels of hierarchy.
        let safe: Vec<String> = components
            .iter()
            .map(|component| component.replace(delimiter, "_"))
            .collect();
        format!("{}{}", self.prefix, mutf7::encode(&safe.join(delimiter)))
    }

    /// Names of the folders above `name`, outermost first.
    fn ancestors(&self, name: &str) -> Vec<String> {
        let components = self.components(name);
        (1..components.len())
            .map(|depth| self.name(&components[..depth]))
            .collect()
    }
}

fn same_folder(a: &str, b: &str) -> bool {
    a == b
        || (a.eq_ignore_ascii_case("INBOX") && b.eq_ignore_ascii_case("INBOX"))
        || imap::display_name(a) == imap::display_name(b)
}

/// Works out the destination folder for a source folder.
fn destination_for(
    source: &Folder,
    source_layout: &Layout,
    destination_layout: &Layout,
    listed: &[ServerFolder],
    request: &Request,
) -> String {
    let display = imap::display_name(&source.path);
    let mapped = request
        .mappings
        .iter()
        .find(|(from, _)| *from == display || *from == source.path);
    if let Some((_, to)) = mapped {
        return mutf7::encode(to);
    }

    let mut components = source_layout.components(&source.path);
    if let Some(parent) = &request.into {
        let mut below = destination_layout.components(&mutf7::encode(parent));
        below.append(&mut components);
        return destination_layout.name(&below);
    }
    // A folder with a role goes to the folder with that role, whatever the
    // two servers call it: "Sent" here may be "Poslano" there.
    if let Some(role) = &source.special_use
        && let Some(same_role) = listed
            .iter()
            .find(|folder| folder.selectable && folder.special_use == Some(role.as_str()))
    {
        return same_role.name.clone();
    }
    destination_layout.name(&components)
}

/// Plans a restore. `connection` is logged in to the destination account and
/// is only read from.
pub async fn plan(
    archive: &Archive,
    connection: &mut Connection,
    request: &Request,
) -> Result<Plan, RestoreError> {
    check_destination(archive, request.destination_account)?;
    let sources = archive.folders(request.source_account)?;
    for wanted in &request.folders {
        let known = sources
            .iter()
            .any(|folder| *wanted == folder.path || *wanted == imap::display_name(&folder.path));
        if !known {
            return Err(RestoreError::UnknownFolder(wanted.clone()));
        }
    }

    let listed = connection.list_folders().await?;
    let source_layout = Layout::of(
        sources
            .iter()
            .map(|folder| (folder.path.as_str(), folder.delimiter.as_deref())),
    );
    let destination_layout = Layout::of(
        listed
            .iter()
            .map(|folder| (folder.name.as_str(), folder.delimiter.as_deref())),
    );
    // What the archive itself knows about the destination account's folders.
    let synced = archive.folders(request.destination_account)?;

    let mut folders = Vec::new();
    let mut planned: HashMap<String, HashSet<ContentHash>> = HashMap::new();
    for source in sources {
        let display = imap::display_name(&source.path);
        let named = request
            .folders
            .iter()
            .any(|wanted| *wanted == source.path || *wanted == display);
        if !request.folders.is_empty() && !named {
            continue;
        }
        let items = archive.copies(source.id, request.scope)?;
        if items.is_empty() && !named {
            continue;
        }

        let wanted = destination_for(
            &source,
            &source_layout,
            &destination_layout,
            &listed,
            request,
        );
        let existing = listed
            .iter()
            .find(|folder| folder.selectable && same_folder(&folder.name, &wanted));
        let destination = existing.map_or(wanted, |folder| folder.name.clone());

        let mut held = Held::default();
        if existing.is_some() {
            let mailbox = connection.examine(&destination).await?;
            let uidvalidity = mailbox.uid_validity;
            if mailbox.exists > 0 {
                let mut explained = archive.restored_by_uid(
                    request.destination_account,
                    &destination,
                    uidvalidity,
                )?;
                let synced_folder = synced.iter().find(|folder| {
                    folder.path == destination && folder.uidvalidity == Some(uidvalidity)
                });
                if let Some(folder) = synced_folder {
                    explained.extend(archive.hashes_by_uid(folder.id, uidvalidity)?);
                }
                held = Held::look(connection, &explained).await?;
            }
        }

        let sent_here = planned.entry(destination.clone()).or_default();
        let (messages, already_there) = settle(archive, connection, held, items, sent_here).await?;
        folders.push(FolderPlan {
            source,
            destination,
            destination_exists: existing.is_some(),
            messages,
            already_there,
        });
    }

    Ok(Plan {
        destination_account: request.destination_account,
        folders,
        layout: destination_layout,
        existing: listed.into_iter().map(|folder| folder.name).collect(),
    })
}

/// Carries out a plan on the destination account `connection` is logged in to.
///
/// A message the server refuses is reported and skipped. A folder that fails
/// altogether does not stop the others. Every appended message is recorded in
/// the archive, so running the same restore again continues after it.
pub async fn execute(
    archive: &mut Archive,
    connection: &mut Connection,
    plan: &Plan,
    progress: &mut dyn FnMut(&FolderPlan, Progress),
) -> Vec<FolderOutcome> {
    execute_until(archive, connection, plan, &|| false, progress).await
}

/// [`execute`] that can be stopped: `stopped` is asked before every folder
/// and every message, and once it says yes nothing more is sent. What was
/// appended is recorded, so the same restore run again goes on from there.
/// The folders not reached have no outcome.
pub async fn execute_until(
    archive: &mut Archive,
    connection: &mut Connection,
    plan: &Plan,
    stopped: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(&FolderPlan, Progress),
) -> Vec<FolderOutcome> {
    let mut created: HashSet<String> = HashSet::new();
    let mut outcomes = Vec::new();
    for (index, folder) in plan.folders.iter().enumerate() {
        if stopped() {
            break;
        }
        let result = restore_folder(
            archive,
            connection,
            plan,
            folder,
            &mut created,
            stopped,
            &mut |update| progress(folder, update),
        )
        .await;
        outcomes.push(FolderOutcome {
            folder: index,
            result,
        });
    }
    outcomes
}

async fn restore_folder(
    archive: &mut Archive,
    connection: &mut Connection,
    plan: &Plan,
    folder: &FolderPlan,
    created: &mut HashSet<String>,
    stopped: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(Progress),
) -> Result<FolderReport, RestoreError> {
    let mut report = FolderReport::default();
    let name = &folder.destination;

    if !folder.destination_exists && !created.contains(name) {
        // Some servers want the levels above created first; others create them
        // on their own and then object, which does not matter.
        for ancestor in plan.layout.ancestors(name) {
            if !plan.existing.contains(&ancestor) && created.insert(ancestor.clone()) {
                let _ = connection.create_folder(&ancestor).await;
            }
        }
        connection.create_folder(name).await?;
        created.insert(name.clone());
        report.created = true;
    }
    if folder.messages.is_empty() {
        return Ok(report);
    }

    let uidvalidity = connection.examine(name).await?.uid_validity;
    let to_restore = folder.messages.len() as u64;
    let mut log = Batch::new();
    for (index, item) in folder.messages.iter().enumerate() {
        if stopped() {
            // Keep what was done, so that the next run continues from here.
            archive.commit(log)?;
            return Ok(report);
        }
        let raw = match archive.read_message(&item.hash) {
            Ok(raw) => raw,
            Err(error) => {
                report.failed.push(Failure {
                    hash: item.hash,
                    reason: format!("cannot be read from the archive: {error}"),
                });
                continue;
            }
        };
        match append(connection, name, item, &raw).await {
            Ok(uid) => {
                report.restored += 1;
                report.restored_bytes += raw.len() as u64;
                log.push(Event::Restored {
                    account_id: plan.destination_account,
                    folder: name.clone(),
                    uidvalidity,
                    uid,
                    hash: item.hash,
                    at: now(),
                });
            }
            Err(ImapError::Rejected(reason)) => report.failed.push(Failure {
                hash: item.hash,
                reason,
            }),
            Err(error) => {
                // The connection is gone. Keep what was done, so that the
                // next run continues from here.
                archive.commit(log)?;
                return Err(error.into());
            }
        }
        if (index + 1).is_multiple_of(LOG_EVERY) {
            archive.commit(std::mem::take(&mut log))?;
        }
        // After every message: one may be large, and whoever watches
        // wants to see that the restore is alive.
        progress(Progress {
            restored: index as u64 + 1,
            to_restore,
        });
    }
    archive.commit(log)?;
    Ok(report)
}

/// Appends one message with the flags it had, minus the ones that make no
/// sense on a restored message.
async fn append(
    connection: &mut Connection,
    folder: &str,
    item: &RestoreItem,
    raw: &[u8],
) -> Result<Option<u32>, ImapError> {
    // A message waiting to be expunged would vanish again; `\Recent` is the
    // server's to give.
    let flags: Vec<String> = item
        .flags
        .iter()
        .filter(|flag| !matches!(flag.as_str(), "\\Deleted" | "\\Recent"))
        .cloned()
        .collect();
    let result = connection
        .append(folder, &flags, item.internal_date, raw)
        .await;
    let system_only: Vec<String> = flags
        .iter()
        .filter(|flag| flag.starts_with('\\'))
        .cloned()
        .collect();
    match result {
        // Not every server accepts keywords it has not seen before.
        Err(ImapError::Rejected(_)) if system_only.len() < flags.len() => {
            connection
                .append(folder, &system_only, item.internal_date, raw)
                .await
        }
        other => other,
    }
}

/// What to send to a mailbox that is not an account of the archive.
#[derive(Debug, Clone)]
pub struct ExportRequest {
    pub scope: ExportScope,
    /// Put everything below this destination folder instead of into folders
    /// of the same name.
    pub into: Option<String>,
}

/// The destination folder for hand-picked messages when none is named: they
/// come from anywhere, so no folder of theirs can stand for all of them.
pub const PICKED_FOLDER: &str = "ImapBro";

/// One destination folder's part of an export plan.
#[derive(Debug, Clone)]
pub struct ExportFolder {
    /// What is sent there, as people name it: the account and the folder.
    /// Empty for hand-picked messages.
    pub source: String,
    /// Destination folder, named as the server spells or will spell it.
    pub destination: String,
    pub destination_exists: bool,
    /// Messages to append, oldest first.
    pub messages: Vec<RestoreItem>,
    /// Messages the destination folder already holds.
    pub already_there: u64,
}

impl ExportFolder {
    pub fn bytes(&self) -> u64 {
        self.messages.iter().map(|item| item.size).sum()
    }
}

/// What an export sends where.
#[derive(Debug, Clone)]
pub struct ExportPlan {
    pub folders: Vec<ExportFolder>,
    layout: Layout,
    existing: HashSet<String>,
}

/// Plans an export to the mailbox `connection` is logged in to, which is only
/// read from. The mailbox need not be, and is not treated as, an account of
/// the archive: what it already holds is told by Message-ID alone, and the
/// export is not recorded in the archive.
///
/// Folders keep their names, a folder with a role going to the destination's
/// folder with that role. Mail of several accounts goes below a folder per
/// account, so that their inboxes are not poured into one.
pub async fn plan_export(
    archive: &Archive,
    connection: &mut Connection,
    request: &ExportRequest,
) -> Result<ExportPlan, RestoreError> {
    let listed = connection.list_folders().await?;
    let layout = Layout::of(
        listed
            .iter()
            .map(|folder| (folder.name.as_str(), folder.delimiter.as_deref())),
    );
    let below: Vec<String> = match request.into.as_deref().map(str::trim) {
        Some(parent) if !parent.is_empty() => layout.components(&mutf7::encode(parent)),
        _ => Vec::new(),
    };

    // What is sent, as (source, wanted destination, messages).
    let mut parts: Vec<(String, String, Vec<RestoreItem>)> = Vec::new();
    match &request.scope {
        ExportScope::Messages(hashes) => {
            let components = if below.is_empty() {
                vec![PICKED_FOLDER.to_owned()]
            } else {
                below.clone()
            };
            parts.push((
                String::new(),
                layout.name(&components),
                archive.items_of(hashes)?,
            ));
        }
        scope => {
            let accounts = archive.accounts()?;
            if let ExportScope::Account(id) = scope
                && !accounts.iter().any(|account| account.id == *id)
            {
                return Err(ArchiveError::UnknownAccount(*id).into());
            }
            let mut chosen = Vec::new();
            for account in &accounts {
                if matches!(scope, ExportScope::Account(id) if *id != account.id) {
                    continue;
                }
                let folders = archive.folders(account.id)?;
                let source_layout = Layout::of(
                    folders
                        .iter()
                        .map(|folder| (folder.path.as_str(), folder.delimiter.as_deref())),
                );
                for folder in folders {
                    if matches!(scope, ExportScope::Folder(id) if *id != folder.id) {
                        continue;
                    }
                    // What the archive holds, mail since deleted on the
                    // server included, as the export to files has it.
                    let items = archive.copies(folder.id, Scope::Everything)?;
                    if !items.is_empty() {
                        chosen.push((account, source_layout.clone(), folder, items));
                    }
                }
            }
            let several = chosen
                .iter()
                .map(|(account, ..)| account.id)
                .collect::<HashSet<_>>()
                .len()
                > 1;
            for (account, source_layout, folder, items) in chosen {
                let mut components = below.clone();
                if several {
                    components.push(account.name.clone());
                }
                // Only a folder that goes to its own name can go to the
                // folder with its role instead.
                let by_role = match &folder.special_use {
                    Some(role) if components.is_empty() => listed
                        .iter()
                        .find(|there| there.selectable && there.special_use == Some(role.as_str()))
                        .map(|there| there.name.clone()),
                    _ => None,
                };
                components.extend(source_layout.components(&folder.path));
                let wanted = by_role.unwrap_or_else(|| layout.name(&components));
                let source = format!("{} / {}", account.name, imap::display_name(&folder.path));
                parts.push((source, wanted, items));
            }
        }
    }

    let mut folders = Vec::new();
    let mut planned: HashMap<String, HashSet<ContentHash>> = HashMap::new();
    for (source, wanted, items) in parts {
        let existing = listed
            .iter()
            .find(|folder| folder.selectable && same_folder(&folder.name, &wanted));
        let destination = existing.map_or(wanted, |folder| folder.name.clone());

        // The archive knows nothing of this mailbox: everything in the
        // folder is told by its Message-ID, or else by what it is.
        let mut held = Held::default();
        if existing.is_some() && connection.examine(&destination).await?.exists > 0 {
            held = Held::look(connection, &HashMap::new()).await?;
        }

        let sent_here = planned.entry(destination.clone()).or_default();
        let (messages, already_there) = settle(archive, connection, held, items, sent_here).await?;
        folders.push(ExportFolder {
            source,
            destination,
            destination_exists: existing.is_some(),
            messages,
            already_there,
        });
    }

    Ok(ExportPlan {
        folders,
        layout,
        existing: listed.into_iter().map(|folder| folder.name).collect(),
    })
}

/// Carries out an export plan on the mailbox `connection` is logged in to.
/// The archive is only read.
///
/// A message the server refuses is reported and skipped. A folder that fails
/// altogether does not stop the others. `progress` is told the index of the
/// folder in [`ExportPlan::folders`] and how far it has got.
///
/// `cancelled` is asked before every message; once it says yes nothing more
/// is sent, and the folders not reached have no outcome. What was sent
/// stays, and the next plan finds it there.
pub async fn execute_export(
    archive: &Archive,
    connection: &mut Connection,
    plan: &ExportPlan,
    progress: &mut dyn FnMut(usize, Progress),
    cancelled: &dyn Fn() -> bool,
) -> Vec<FolderOutcome> {
    let mut created: HashSet<String> = HashSet::new();
    let mut outcomes = Vec::new();
    for (index, folder) in plan.folders.iter().enumerate() {
        if cancelled() {
            break;
        }
        let result = export_folder(
            archive,
            connection,
            plan,
            folder,
            &mut created,
            &mut |update| progress(index, update),
            cancelled,
        )
        .await;
        outcomes.push(FolderOutcome {
            folder: index,
            result,
        });
    }
    outcomes
}

async fn export_folder(
    archive: &Archive,
    connection: &mut Connection,
    plan: &ExportPlan,
    folder: &ExportFolder,
    created: &mut HashSet<String>,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<FolderReport, RestoreError> {
    let mut report = FolderReport::default();
    let name = &folder.destination;

    if !folder.destination_exists && !created.contains(name) {
        for ancestor in plan.layout.ancestors(name) {
            if !plan.existing.contains(&ancestor) && created.insert(ancestor.clone()) {
                let _ = connection.create_folder(&ancestor).await;
            }
        }
        connection.create_folder(name).await?;
        created.insert(name.clone());
        report.created = true;
    }

    let to_restore = folder.messages.len() as u64;
    for (index, item) in folder.messages.iter().enumerate() {
        if cancelled() {
            break;
        }
        let raw = match archive.read_message(&item.hash) {
            Ok(raw) => raw,
            Err(error) => {
                report.failed.push(Failure {
                    hash: item.hash,
                    reason: format!("cannot be read from the archive: {error}"),
                });
                continue;
            }
        };
        match append(connection, name, item, &raw).await {
            Ok(_) => {
                report.restored += 1;
                report.restored_bytes += raw.len() as u64;
            }
            Err(ImapError::Rejected(reason)) => report.failed.push(Failure {
                hash: item.hash,
                reason,
            }),
            // The connection is gone. What was sent stays; the next run
            // finds it there by its Message-ID.
            Err(error) => return Err(error.into()),
        }
        if (index + 1).is_multiple_of(LOG_EVERY) || index as u64 + 1 == to_restore {
            progress(Progress {
                restored: index as u64 + 1,
                to_restore,
            });
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(delimiter: &str, prefix: &str) -> Layout {
        Layout {
            delimiter: Some(delimiter.to_owned()),
            prefix: prefix.to_owned(),
        }
    }

    fn folder(path: &str, delimiter: &str, special_use: Option<&str>) -> Folder {
        Folder {
            id: 1,
            account_id: 1,
            path: path.to_owned(),
            delimiter: Some(delimiter.to_owned()),
            special_use: special_use.map(str::to_owned),
            selected: true,
            decided: true,
            uidvalidity: Some(1),
            last_uid: 0,
            gone_at: None,
        }
    }

    fn listed(name: &str, special_use: Option<&'static str>) -> ServerFolder {
        ServerFolder {
            name: name.to_owned(),
            display_name: imap::display_name(name),
            delimiter: Some("/".to_owned()),
            special_use,
            selectable: true,
        }
    }

    fn request() -> Request {
        Request {
            source_account: 1,
            destination_account: 2,
            folders: Vec::new(),
            scope: Scope::Current,
            into: None,
            mappings: Vec::new(),
        }
    }

    #[test]
    fn a_local_account_can_be_restored_from_but_not_into() {
        let dir = tempfile::tempdir().unwrap();
        let mut archive = Archive::create(dir.path().join("arhiva")).unwrap();
        let server = archive
            .add_account(
                crate::archive::NewAccount {
                    name: "Ured".into(),
                    host: "mail.example.com".into(),
                    port: 993,
                    username: "ured@example.com".into(),
                    security: crate::archive::Security::Tls,
                    auth: crate::archive::AuthKind::Password,
                },
                100,
            )
            .unwrap();
        let local = archive.add_local_account("Uvezeno", 100).unwrap();

        assert!(check_destination(&archive, server).is_ok());
        let refused = check_destination(&archive, local).unwrap_err();
        assert!(matches!(&refused, RestoreError::LocalDestination(name) if name == "Uvezeno"));
        assert_eq!(
            refused.to_string(),
            "Uvezeno holds imported mail and has no server to restore to"
        );
        assert!(matches!(
            check_destination(&archive, 99),
            Err(RestoreError::Archive(ArchiveError::UnknownAccount(99)))
        ));
    }

    #[test]
    fn the_inbox_prefix_is_recognised_only_when_every_folder_has_it() {
        let courier = [
            ("INBOX", Some(".")),
            ("INBOX.Sent", Some(".")),
            ("INBOX.Trash", Some(".")),
        ];
        assert_eq!(Layout::of(courier.into_iter()), layout(".", "INBOX."));

        let dovecot = [
            ("INBOX", Some("/")),
            ("Sent", Some("/")),
            ("INBOX/Stari", Some("/")),
        ];
        assert_eq!(Layout::of(dovecot.into_iter()), layout("/", ""));

        let only_inbox = [("INBOX", Some("."))];
        assert_eq!(Layout::of(only_inbox.into_iter()), layout(".", ""));
    }

    #[test]
    fn folder_names_are_translated_between_separators_and_prefixes() {
        let courier = layout(".", "INBOX.");
        let dovecot = layout("/", "");

        let components = courier.components("INBOX.Ra&AQ0-uni.2024");
        assert_eq!(components, vec!["Računi", "2024"]);
        assert_eq!(dovecot.name(&components), "Ra&AQ0-uni/2024");
        assert_eq!(
            courier.name(&dovecot.components("Ra&AQ0-uni/2024")),
            "INBOX.Ra&AQ0-uni.2024"
        );

        // INBOX is INBOX everywhere and never gets the prefix.
        assert_eq!(courier.name(&dovecot.components("INBOX")), "INBOX");
        assert_eq!(dovecot.name(&courier.components("INBOX")), "INBOX");

        // A dot in a name would become a level on a server that separates by dots.
        assert_eq!(
            courier.name(&dovecot.components("Verzija 1.0")),
            "INBOX.Verzija 1_0"
        );
    }

    #[test]
    fn ancestors_are_listed_outermost_first() {
        let dovecot = layout("/", "");
        assert_eq!(dovecot.ancestors("a/b/c"), vec!["a", "a/b"]);
        assert!(dovecot.ancestors("INBOX").is_empty());
        let courier = layout(".", "INBOX.");
        assert_eq!(courier.ancestors("INBOX.a.b"), vec!["INBOX.a"]);
    }

    #[test]
    fn a_folder_with_a_role_goes_to_the_destination_folder_with_that_role() {
        let source = folder("INBOX.Sent", ".", Some("\\Sent"));
        let on_server = [listed("INBOX", None), listed("Poslano", Some("\\Sent"))];
        let destination = destination_for(
            &source,
            &layout(".", "INBOX."),
            &layout("/", ""),
            &on_server,
            &request(),
        );
        assert_eq!(destination, "Poslano");

        // Without a folder of that role, the name decides.
        let destination = destination_for(
            &source,
            &layout(".", "INBOX."),
            &layout("/", ""),
            &[listed("INBOX", None)],
            &request(),
        );
        assert_eq!(destination, "Sent");
    }

    #[test]
    fn an_explicit_mapping_or_parent_folder_overrides_the_usual_mapping() {
        let source = folder("Sent", "/", Some("\\Sent"));
        let on_server = [listed("INBOX", None), listed("Sent", Some("\\Sent"))];
        let same = layout("/", "");

        let mut mapped = request();
        mapped.mappings = vec![("Sent".to_owned(), "Arhiva/Poslano".to_owned())];
        assert_eq!(
            destination_for(&source, &same, &same, &on_server, &mapped),
            "Arhiva/Poslano"
        );

        let mut below = request();
        below.into = Some("Vraćeno".to_owned());
        assert_eq!(
            destination_for(&source, &same, &same, &on_server, &below),
            "Vra&AQc-eno/Sent"
        );
        let inbox = folder("INBOX", "/", None);
        assert_eq!(
            destination_for(&inbox, &same, &same, &on_server, &below),
            "Vra&AQc-eno/INBOX"
        );
    }
}

/// Tests against the Dovecot container from `dev/docker-compose.yml`.
/// Run with `cargo test -- --ignored` while it is up.
#[cfg(test)]
mod dovecot_tests {
    use futures_util::TryStreamExt;
    use tempfile::TempDir;

    use super::*;
    use crate::archive::{AuthKind, NewAccount, Security};
    use crate::imap::test_server::{PASSWORD, TLS_PORT, fresh_user, tls};
    use crate::sync::{SyncOptions, sync_account};

    const RECEIVED: i64 = 1_700_000_000;

    fn message(subject: &str) -> Vec<u8> {
        let mut raw = format!(
            "From: Ivan <ivan@example.com>\r\nSubject: {subject}\r\n\
             Message-ID: <{}@example.com>\r\n\r\n",
            subject.replace(' ', "-")
        )
        .into_bytes();
        raw.extend_from_slice(b"Po\x9atovani, ra\xe8un je u privitku.\r\n");
        raw
    }

    struct Fixture {
        _dir: TempDir,
        archive: Archive,
        source: Connection,
        source_account: i64,
        destination: Connection,
        destination_account: i64,
    }

    impl Fixture {
        async fn new(test: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let mut archive = Archive::create(dir.path().join("arhiva")).unwrap();
            let mut accounts = Vec::new();
            for role in ["izvor", "odrediste"] {
                let user = fresh_user(&format!("{test}-{role}"));
                let id = archive
                    .add_account(
                        NewAccount {
                            name: role.to_owned(),
                            host: "127.0.0.1".to_owned(),
                            port: TLS_PORT,
                            username: user.clone(),
                            security: Security::Tls,
                            auth: AuthKind::Password,
                        },
                        now(),
                    )
                    .unwrap();
                let connection = Connection::connect(&tls(), &user, PASSWORD).await.unwrap();
                accounts.push((id, connection));
            }
            let (destination_account, destination) = accounts.pop().unwrap();
            let (source_account, source) = accounts.pop().unwrap();
            Self {
                _dir: dir,
                archive,
                source,
                source_account,
                destination,
                destination_account,
            }
        }

        async fn put(&mut self, folder: &str, flags: &[&str], raw: &[u8]) {
            let flags: Vec<String> = flags.iter().map(|flag| flag.to_string()).collect();
            self.source
                .append(folder, &flags, Some(RECEIVED), raw)
                .await
                .unwrap();
        }

        /// Selects every folder of the source account and syncs it.
        async fn archive_source(&mut self) {
            for listed in self.source.list_folders().await.unwrap() {
                if !listed.selectable {
                    continue;
                }
                let id = self
                    .archive
                    .see_folder(
                        self.source_account,
                        &listed.name,
                        listed.delimiter.as_deref(),
                        listed.special_use,
                    )
                    .unwrap();
                self.archive.select_folder(id, true).unwrap();
            }
            let outcomes = sync_account(
                &mut self.archive,
                &mut self.source,
                self.source_account,
                &SyncOptions::default(),
                &mut |_, _| {},
            )
            .await
            .unwrap();
            for outcome in outcomes {
                outcome.result.unwrap();
            }
        }

        fn request(&self) -> Request {
            Request {
                source_account: self.source_account,
                destination_account: self.destination_account,
                folders: Vec::new(),
                scope: Scope::Current,
                into: None,
                mappings: Vec::new(),
            }
        }

        async fn plan(&mut self, request: &Request) -> Plan {
            plan(&self.archive, &mut self.destination, request)
                .await
                .unwrap()
        }

        /// Plans and executes; returns restored message counts by destination.
        async fn restore(&mut self, request: &Request) -> HashMap<String, u64> {
            let plan = self.plan(request).await;
            let outcomes = execute(
                &mut self.archive,
                &mut self.destination,
                &plan,
                &mut |_, _| {},
            )
            .await;
            outcomes
                .into_iter()
                .map(|outcome| {
                    let report = outcome.result.unwrap();
                    assert_eq!(report.failed, Vec::new());
                    (
                        plan.folders[outcome.folder].destination.clone(),
                        report.restored,
                    )
                })
                .filter(|(_, restored)| *restored > 0)
                .collect()
        }

        /// What a destination folder holds: content hash, flags and date.
        async fn contents(&mut self, folder: &str) -> Vec<(ContentHash, Vec<String>, Option<i64>)> {
            let mailbox = self.destination.examine(folder).await.unwrap();
            if mailbox.exists == 0 {
                return Vec::new();
            }
            let uids: Vec<u32> = self
                .destination
                .list_messages()
                .await
                .unwrap()
                .iter()
                .map(|message| message.uid)
                .collect();
            self.destination
                .fetch_messages(&uids)
                .await
                .unwrap()
                .into_iter()
                .map(|message| {
                    (
                        ContentHash::of(&message.raw),
                        message.flags,
                        message.internal_date,
                    )
                })
                .collect()
        }
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn a_whole_account_is_restored_into_an_empty_one_and_only_once() {
        let mut fixture = Fixture::new("restore-all").await;
        let (one, two, sent, bill) = (
            message("prva"),
            message("druga"),
            message("poslana"),
            message("racun"),
        );
        let nested = mutf7::encode("Računi/2024");
        fixture.source.create_folder(&nested).await.unwrap();
        fixture.put("INBOX", &["\\Seen"], &one).await;
        fixture.put("INBOX", &["\\Flagged", "$Vazno"], &two).await;
        fixture.put("Sent", &["\\Seen", "\\Answered"], &sent).await;
        fixture.put(&nested, &[], &bill).await;
        fixture.archive_source().await;

        let request = fixture.request();
        let plan = fixture.plan(&request).await;
        let planned: Vec<(&str, bool, usize)> = plan
            .folders
            .iter()
            .map(|folder| {
                (
                    folder.destination.as_str(),
                    folder.destination_exists,
                    folder.messages.len(),
                )
            })
            .collect();
        assert_eq!(
            planned,
            vec![
                ("INBOX", true, 2),
                (nested.as_str(), false, 1),
                ("Sent", true, 1)
            ]
        );
        // Planning changes nothing on the server.
        assert!(fixture.contents("INBOX").await.is_empty());

        let restored = fixture.restore(&request).await;
        assert_eq!(restored.values().sum::<u64>(), 4);

        // Same bytes, flags and received dates as on the source.
        assert_eq!(
            fixture.contents("INBOX").await,
            vec![
                (
                    ContentHash::of(&one),
                    vec!["\\Seen".to_owned()],
                    Some(RECEIVED)
                ),
                (
                    ContentHash::of(&two),
                    vec!["$Vazno".to_owned(), "\\Flagged".to_owned()],
                    Some(RECEIVED)
                ),
            ]
        );
        assert_eq!(
            fixture.contents("Sent").await,
            vec![(
                ContentHash::of(&sent),
                vec!["\\Answered".to_owned(), "\\Seen".to_owned()],
                Some(RECEIVED)
            )]
        );
        assert_eq!(fixture.contents(&nested).await[0].0, ContentHash::of(&bill));

        // A second run finds everything in place.
        let again = fixture.plan(&request).await;
        for folder in &again.folders {
            assert!(folder.messages.is_empty(), "{folder:?}");
            assert!(folder.destination_exists);
        }
        assert_eq!(
            again
                .folders
                .iter()
                .map(|folder| folder.already_there)
                .sum::<u64>(),
            4
        );
        assert!(fixture.restore(&request).await.is_empty());
        assert_eq!(fixture.contents("INBOX").await.len(), 2);
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn mail_deleted_on_the_server_comes_back_without_duplicating_the_rest() {
        let mut fixture = Fixture::new("restore-same").await;
        let (kept, lost) = (message("ostaje"), message("obrisana"));
        fixture.put("INBOX", &[], &kept).await;
        fixture.put("INBOX", &["\\Seen"], &lost).await;
        fixture.archive_source().await;

        // The second message is deleted on the server and the next sync sees it.
        let session = &mut fixture.source.session;
        session.select("INBOX").await.unwrap();
        let _: Vec<_> = session
            .uid_store("2", "+FLAGS (\\Deleted)")
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        let _: Vec<_> = session
            .expunge()
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        fixture.archive_source().await;

        // Restore into the account the mail came from.
        let Fixture {
            archive,
            source,
            source_account,
            ..
        } = &mut fixture;
        let mut request = Request {
            source_account: *source_account,
            destination_account: *source_account,
            folders: Vec::new(),
            scope: Scope::Current,
            into: None,
            mappings: Vec::new(),
        };
        // The current state is what the server has: nothing to do.
        let current = plan(archive, source, &request).await.unwrap();
        assert!(
            current
                .folders
                .iter()
                .all(|folder| folder.messages.is_empty())
        );

        // Everything ever archived: only the deleted message is missing.
        request.scope = Scope::Everything;
        let everything = plan(archive, source, &request).await.unwrap();
        assert_eq!(everything.folders.len(), 1);
        assert_eq!(everything.folders[0].already_there, 1);
        assert_eq!(everything.folders[0].messages.len(), 1);
        assert_eq!(
            everything.folders[0].messages[0].hash,
            ContentHash::of(&lost)
        );

        let outcomes = execute(archive, source, &everything, &mut |_, _| {}).await;
        assert_eq!(outcomes[0].result.as_ref().unwrap().restored, 1);
        let mailbox = source.examine("INBOX").await.unwrap();
        assert_eq!(mailbox.exists, 2);

        let after = plan(archive, source, &request).await.unwrap();
        assert!(after.folders[0].messages.is_empty());
        assert_eq!(after.folders[0].already_there, 2);
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn mail_that_reached_the_destination_some_other_way_is_not_duplicated() {
        let mut fixture = Fixture::new("restore-foreign").await;
        let (there, missing) = (message("vec tamo"), message("nedostaje"));
        fixture.put("INBOX", &[], &there).await;
        fixture.put("INBOX", &[], &missing).await;
        fixture.archive_source().await;
        // Someone copied one message to the destination by other means, and
        // the server holds one more that the archive has never seen.
        fixture
            .destination
            .append("INBOX", &[], None, &there)
            .await
            .unwrap();
        fixture
            .destination
            .append("INBOX", &[], None, &message("tudja"))
            .await
            .unwrap();

        let request = fixture.request();
        let plan = fixture.plan(&request).await;
        assert_eq!(plan.folders[0].already_there, 1);
        assert_eq!(plan.folders[0].messages.len(), 1);
        assert_eq!(plan.folders[0].messages[0].hash, ContentHash::of(&missing));

        fixture.restore(&request).await;
        assert_eq!(fixture.contents("INBOX").await.len(), 3);
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn chosen_folders_can_be_restored_below_a_parent_folder() {
        let mut fixture = Fixture::new("restore-into").await;
        fixture.put("INBOX", &[], &message("ulazna")).await;
        fixture.put("Sent", &[], &message("poslana")).await;
        fixture
            .put("Drafts", &["\\Deleted"], &message("skica"))
            .await;
        fixture.archive_source().await;

        let mut request = fixture.request();
        request.folders = vec!["INBOX".to_owned(), "Drafts".to_owned()];
        request.into = Some("Vraćeno 2026".to_owned());
        let restored = fixture.restore(&request).await;

        let parent = mutf7::encode("Vraćeno 2026");
        assert_eq!(
            restored,
            HashMap::from([
                (format!("{parent}/INBOX"), 1),
                (format!("{parent}/Drafts"), 1)
            ])
        );
        // The real folders are untouched.
        assert!(fixture.contents("INBOX").await.is_empty());
        assert!(fixture.contents("Sent").await.is_empty());
        // A message that was waiting to be expunged comes back without that mark.
        let drafts = fixture.contents(&format!("{parent}/Drafts")).await;
        assert_eq!(drafts[0].1, Vec::<String>::new());

        let unknown = Request {
            folders: vec!["Nema".to_owned()],
            ..fixture.request()
        };
        assert!(matches!(
            plan(&fixture.archive, &mut fixture.destination, &unknown).await,
            Err(RestoreError::UnknownFolder(_))
        ));
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn each_message_at_the_destination_answers_for_one_and_is_told_by_content_without_an_id()
    {
        let mut fixture = Fixture::new("restore-copies").await;
        let twin = message("dvaput u mapi");
        // Two messages without a Message-ID, of the same size.
        let nameless = b"From: a@example.com\r\nSubject: bez oznake\r\n\r\nprva\r\n".to_vec();
        let other_nameless = b"From: a@example.com\r\nSubject: bez oznake\r\n\r\ndruga\r\n";
        let other_nameless = other_nameless[..other_nameless.len() - 3].to_vec();
        let other_nameless = [other_nameless.as_slice(), b"\r\n"].concat();
        assert_eq!(nameless.len(), other_nameless.len());
        // Two versions of a draft: the same Message-ID, different text.
        let version = |text: &str| {
            format!("Subject: skica\r\nMessage-ID: <skica@example.com>\r\n\r\n{text}\r\n")
                .into_bytes()
        };
        let (first, second) = (version("prva verzija"), version("druga verzija"));
        fixture.put("INBOX", &["\\Flagged"], &twin).await;
        for raw in [&twin, &nameless, &other_nameless, &first, &second] {
            fixture.put("INBOX", &[], raw).await;
        }
        fixture.archive_source().await;
        // The destination got one of each kind some other way.
        for raw in [&twin, &nameless, &first] {
            fixture
                .destination
                .append("INBOX", &[], None, raw)
                .await
                .unwrap();
        }

        let request = fixture.request();
        let plan = fixture.plan(&request).await;
        let inbox = &plan.folders[0];
        assert_eq!((inbox.messages.len(), inbox.already_there), (3, 3));
        let export = ExportRequest {
            scope: ExportScope::Account(fixture.source_account),
            into: None,
        };
        let exported = plan_export(&fixture.archive, &mut fixture.destination, &export)
            .await
            .unwrap();
        let there = &exported.folders[0];
        assert_eq!((there.messages.len(), there.already_there), (3, 3));

        assert_eq!(fixture.restore(&request).await["INBOX"], 3);
        // Of the two copies it is the flagged one that was missing.
        let twin_hash = ContentHash::of(&twin);
        let mut twin_flags: Vec<Vec<String>> = fixture
            .contents("INBOX")
            .await
            .into_iter()
            .filter(|(hash, _, _)| *hash == twin_hash)
            .map(|(_, flags, _)| flags)
            .collect();
        twin_flags.sort();
        assert_eq!(twin_flags, vec![vec![], vec!["\\Flagged".to_owned()]]);
        let mut now_there: Vec<ContentHash> = fixture
            .contents("INBOX")
            .await
            .into_iter()
            .map(|(hash, _, _)| hash)
            .collect();
        now_there.sort_by_key(|hash| *hash.as_bytes());
        let mut wanted: Vec<ContentHash> =
            [&twin, &twin, &nameless, &other_nameless, &first, &second]
                .into_iter()
                .map(|raw| ContentHash::of(raw))
                .collect();
        wanted.sort_by_key(|hash| *hash.as_bytes());
        assert_eq!(now_there, wanted);

        // Nothing is left to do, by the restore log or, for an export,
        // without it.
        let again = fixture.plan(&request).await;
        assert_eq!(
            (
                again.folders[0].messages.len(),
                again.folders[0].already_there
            ),
            (0, 6)
        );
        let again = plan_export(&fixture.archive, &mut fixture.destination, &export)
            .await
            .unwrap();
        assert_eq!(
            (
                again.folders[0].messages.len(),
                again.folders[0].already_there
            ),
            (0, 6)
        );
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn mail_is_exported_to_a_mailbox_by_message_id_and_only_once() {
        let mut fixture = Fixture::new("export-imap").await;
        let (one, sent, bill) = (message("prva"), message("poslana"), message("racun"));
        let nested = mutf7::encode("Računi/2024");
        fixture.source.create_folder(&nested).await.unwrap();
        fixture.put("INBOX", &["\\Seen"], &one).await;
        fixture.put("Sent", &["\\Seen"], &sent).await;
        fixture.put(&nested, &["\\Flagged"], &bill).await;
        fixture.archive_source().await;
        // One of the messages is at the destination already.
        fixture
            .destination
            .append("INBOX", &[], None, &one)
            .await
            .unwrap();

        let request = ExportRequest {
            scope: ExportScope::Account(fixture.source_account),
            into: None,
        };
        let plan = plan_export(&fixture.archive, &mut fixture.destination, &request)
            .await
            .unwrap();
        let planned: Vec<(&str, bool, usize, u64)> = plan
            .folders
            .iter()
            .map(|folder| {
                (
                    folder.destination.as_str(),
                    folder.destination_exists,
                    folder.messages.len(),
                    folder.already_there,
                )
            })
            .collect();
        assert_eq!(
            planned,
            vec![
                ("INBOX", true, 0, 1),
                (nested.as_str(), false, 1, 0),
                ("Sent", true, 1, 0)
            ]
        );

        let outcomes = execute_export(
            &fixture.archive,
            &mut fixture.destination,
            &plan,
            &mut |_, _| {},
            &|| false,
        )
        .await;
        let sent_there: u64 = outcomes
            .iter()
            .map(|outcome| outcome.result.as_ref().unwrap().restored)
            .sum();
        assert_eq!(sent_there, 2);
        let there = fixture.contents(&nested).await;
        assert_eq!(there.len(), 1);
        assert!(there[0].1.contains(&"\\Flagged".to_owned()));

        // A second export finds everything there and sends nothing.
        let again = plan_export(&fixture.archive, &mut fixture.destination, &request)
            .await
            .unwrap();
        assert!(
            again
                .folders
                .iter()
                .all(|folder| folder.messages.is_empty())
        );
        assert_eq!(
            again
                .folders
                .iter()
                .map(|folder| folder.already_there)
                .sum::<u64>(),
            3
        );

        // Hand-picked messages go to one folder, below the one that is named.
        let picked = ExportRequest {
            scope: ExportScope::Messages(vec![ContentHash::of(&bill), ContentHash::of(&sent)]),
            into: Some("Izvoz".to_owned()),
        };
        let plan = plan_export(&fixture.archive, &mut fixture.destination, &picked)
            .await
            .unwrap();
        assert_eq!(plan.folders.len(), 1);
        assert_eq!(plan.folders[0].destination, "Izvoz");
        assert_eq!(plan.folders[0].messages.len(), 2);
        execute_export(
            &fixture.archive,
            &mut fixture.destination,
            &plan,
            &mut |_, _| {},
            &|| false,
        )
        .await;
        assert_eq!(fixture.contents("Izvoz").await.len(), 2);
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn an_interrupted_restore_continues_where_it_stopped() {
        let mut fixture = Fixture::new("restore-resume").await;
        for number in 0..6 {
            fixture
                .put("INBOX", &[], &message(&format!("poruka {number}")))
                .await;
        }
        fixture.archive_source().await;
        let request = fixture.request();

        // Restore only the first half, as an interrupted run would have.
        let mut half = fixture.plan(&request).await;
        half.folders[0].messages.truncate(3);
        let outcomes = execute(
            &mut fixture.archive,
            &mut fixture.destination,
            &half,
            &mut |_, _| {},
        )
        .await;
        assert_eq!(outcomes[0].result.as_ref().unwrap().restored, 3);

        // The restore log survives a rebuild of the database.
        let dir = fixture.archive.dir().to_path_buf();
        let Fixture {
            _dir,
            archive,
            mut destination,
            ..
        } = fixture;
        drop(archive);
        let mut archive = Archive::rebuild(&dir).unwrap();

        let rest = plan(&archive, &mut destination, &request).await.unwrap();
        assert_eq!(rest.folders[0].already_there, 3);
        assert_eq!(rest.folders[0].messages.len(), 3);
        let mut updates = Vec::new();
        let outcomes = execute(&mut archive, &mut destination, &rest, &mut |_, update| {
            updates.push(update)
        })
        .await;
        assert_eq!(outcomes[0].result.as_ref().unwrap().restored, 3);
        assert_eq!(
            updates,
            (1..=3)
                .map(|restored| Progress {
                    restored,
                    to_restore: 3
                })
                .collect::<Vec<_>>()
        );
        assert_eq!(destination.examine("INBOX").await.unwrap().exists, 6);
    }
}

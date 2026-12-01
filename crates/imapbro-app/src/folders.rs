//! How folders are shown: their roles and icons, their order, and the
//! hierarchy read out of their names.

use std::collections::BTreeMap;

use gpui_kit::assets::IconName;

/// What a folder is for. The order is the order folders are listed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    Inbox,
    Drafts,
    Sent,
    Archive,
    Junk,
    Trash,
    Plain,
}

impl Role {
    /// Works out the role from what the server declares, or failing that from
    /// the names mail servers and programs commonly give these folders.
    pub fn of(name: &str, whole_path: &str, special_use: Option<&str>) -> Self {
        match special_use {
            Some("\\Drafts") => return Self::Drafts,
            Some("\\Sent") => return Self::Sent,
            Some("\\Archive" | "\\All") => return Self::Archive,
            Some("\\Junk") => return Self::Junk,
            Some("\\Trash") => return Self::Trash,
            _ => {}
        }
        if whole_path.eq_ignore_ascii_case("INBOX") {
            return Self::Inbox;
        }
        match name.to_lowercase().as_str() {
            "drafts" | "draft" | "skice" | "nacrti" => Self::Drafts,
            "sent" | "sent items" | "sent messages" | "sent mail" | "poslano"
            | "poslane poruke" | "poslana pošta" => Self::Sent,
            "archive" | "archives" | "arhiva" => Self::Archive,
            "junk" | "spam" | "junk e-mail" | "junk email" | "bulk mail" | "neželjena pošta" => {
                Self::Junk
            }
            "trash" | "deleted items" | "deleted messages" | "bin" | "smeće" | "obrisano"
            | "otpad" => Self::Trash,
            _ => Self::Plain,
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            Self::Inbox => IconName::Inbox,
            Self::Drafts => IconName::FilePen,
            Self::Sent => IconName::Send,
            Self::Archive => IconName::Archive,
            Self::Junk => IconName::ShieldAlert,
            Self::Trash => IconName::Trash,
            Self::Plain => IconName::Folder,
        }
    }

    /// Whether a restore leaves the folder out unless the user asks for it:
    /// nobody wants their spam and their deleted mail back by default.
    pub fn off_by_default(self) -> bool {
        matches!(self, Self::Junk | Self::Trash)
    }
}

/// A folder as the archive knows it, ready to be arranged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderInfo {
    pub id: i64,
    /// The name as stored in the archive.
    pub path: String,
    /// The whole name as people read it, levels included.
    pub shown: String,
    pub delimiter: Option<String>,
    pub special_use: Option<String>,
    /// Messages archived from the folder.
    pub messages: u64,
}

/// A row of a folder tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderNode {
    /// The folder's id; `None` for a level that only exists as a parent.
    pub id: Option<i64>,
    /// The name as stored in the archive; for a parent-only level, its shown
    /// path.
    pub path: String,
    /// The last level of the name.
    pub name: String,
    pub depth: usize,
    pub role: Role,
    pub messages: u64,
}

#[derive(Default)]
struct Branch {
    folder: Option<FolderInfo>,
    children: BTreeMap<String, Branch>,
}

/// Puts folders in the order and hierarchy of a mail program: Inbox first,
/// then the folders with a role, then the rest by name, each with its
/// subfolders below it.
pub fn arrange(folders: Vec<FolderInfo>) -> Vec<FolderNode> {
    let mut root = Branch::default();
    for folder in folders {
        let levels: Vec<String> = match folder.delimiter.as_deref() {
            Some(delimiter) if !delimiter.is_empty() => {
                folder.shown.split(delimiter).map(str::to_owned).collect()
            }
            _ => vec![folder.shown.clone()],
        };
        let mut branch = &mut root;
        for level in levels {
            branch = branch.children.entry(level).or_default();
        }
        branch.folder = Some(folder);
    }
    let mut nodes = Vec::new();
    flatten(root, "", 0, &mut nodes);
    nodes
}

/// The folders that hold mail, each still below the levels it is in. A
/// folder that holds none but has such folders below it stays as a level
/// that only groups them; without it they would be drawn below whatever
/// happened to come before.
pub fn with_mail(nodes: Vec<FolderNode>) -> Vec<FolderNode> {
    let mut kept: Vec<FolderNode> = Vec::new();
    // From the end, so that a level knows whether anything below it stays.
    for mut node in nodes.into_iter().rev() {
        let holds = node.id.is_some() && node.messages > 0;
        let groups = kept.last().is_some_and(|below| below.depth > node.depth);
        if holds {
            kept.push(node);
        } else if groups {
            node.id = None;
            kept.push(node);
        }
    }
    kept.reverse();
    kept
}

fn flatten(branch: Branch, parent_path: &str, depth: usize, nodes: &mut Vec<FolderNode>) {
    let mut children: Vec<(Role, String, String, Branch)> = branch
        .children
        .into_iter()
        .map(|(name, child)| {
            let shown = match &child.folder {
                Some(folder) => folder.shown.clone(),
                None if parent_path.is_empty() => name.clone(),
                None => format!("{parent_path}/{name}"),
            };
            let special_use = child
                .folder
                .as_ref()
                .and_then(|folder| folder.special_use.as_deref());
            (Role::of(&name, &shown, special_use), name, shown, child)
        })
        .collect();
    children.sort_by_key(|child| (child.0, child.1.to_lowercase()));

    for (role, name, shown, mut child) in children {
        let folder = child.folder.take();
        nodes.push(FolderNode {
            id: folder.as_ref().map(|folder| folder.id),
            path: folder
                .as_ref()
                .map_or_else(|| shown.clone(), |folder| folder.path.clone()),
            name,
            depth,
            role,
            messages: folder.as_ref().map_or(0, |folder| folder.messages),
        });
        flatten(child, &shown, depth + 1, nodes);
    }
}

#[cfg(test)]
mod tests {
    use super::{FolderInfo, Role, arrange, with_mail};

    fn folder(id: i64, shown: &str, special_use: Option<&str>) -> FolderInfo {
        FolderInfo {
            id,
            path: shown.to_owned(),
            shown: shown.to_owned(),
            delimiter: Some("/".to_owned()),
            special_use: special_use.map(str::to_owned),
            messages: id as u64,
        }
    }

    #[test]
    fn roles_come_from_the_server_first_and_from_common_names_otherwise() {
        assert_eq!(Role::of("Poslano", "Poslano", Some("\\Sent")), Role::Sent);
        assert_eq!(Role::of("Kanta", "Kanta", Some("\\Trash")), Role::Trash);
        assert_eq!(Role::of("inbox", "inbox", None), Role::Inbox);
        assert_eq!(Role::of("Sent Items", "Sent Items", None), Role::Sent);
        assert_eq!(Role::of("Smeće", "Smeće", None), Role::Trash);
        assert_eq!(Role::of("SPAM", "SPAM", None), Role::Junk);
        assert_eq!(Role::of("Skice", "Skice", None), Role::Drafts);
        // A name that merely contains such a word is an ordinary folder.
        assert_eq!(Role::of("Spam stari", "Spam stari", None), Role::Plain);
        // Only the account's own INBOX is the inbox.
        assert_eq!(Role::of("INBOX", "Arhiva/INBOX", None), Role::Plain);
        assert!(Role::Junk.off_by_default() && Role::Trash.off_by_default());
        assert!(!Role::Sent.off_by_default() && !Role::Plain.off_by_default());
    }

    #[test]
    fn a_folder_without_mail_stays_only_as_the_level_above_folders_with_mail() {
        let mut folders = vec![
            folder(1, "Archive", None),
            folder(2, "Clients", None),
            folder(3, "Clients/Hotel", None),
            folder(4, "Clients/Old", None),
            folder(5, "Clients/Old/2020", None),
            folder(6, "Empty", None),
            folder(7, "Empty/Also empty", None),
            folder(8, "Loose/Deep", None),
        ];
        for id in [2, 4, 6, 7] {
            folders[id - 1].messages = 0;
        }
        let nodes = with_mail(arrange(folders));
        let shown: Vec<(usize, &str, bool)> = nodes
            .iter()
            .map(|node| (node.depth, node.name.as_str(), node.id.is_some()))
            .collect();
        assert_eq!(
            shown,
            [
                (0, "Archive", true),
                // Holds nothing itself: a level, with nothing to tick.
                (0, "Clients", false),
                (1, "Hotel", true),
                (1, "Old", false),
                (2, "2020", true),
                // "Empty" and what is below it are gone altogether.
                (0, "Loose", false),
                (1, "Deep", true),
            ]
        );
    }

    #[test]
    fn folders_are_ordered_like_a_mail_program_with_subfolders_below() {
        let nodes = arrange(vec![
            folder(1, "Trash", Some("\\Trash")),
            folder(2, "Računi/2026", None),
            folder(3, "Sent", Some("\\Sent")),
            folder(4, "aaa", None),
            folder(5, "INBOX", None),
            folder(6, "Računi", None),
            folder(7, "Projekti/Kuća/Nacrti", None),
            folder(8, "Drafts", Some("\\Drafts")),
        ]);
        let listed: Vec<(usize, &str, Option<i64>)> = nodes
            .iter()
            .map(|node| (node.depth, node.name.as_str(), node.id))
            .collect();
        assert_eq!(
            listed,
            vec![
                (0, "INBOX", Some(5)),
                (0, "Drafts", Some(8)),
                (0, "Sent", Some(3)),
                (0, "Trash", Some(1)),
                (0, "aaa", Some(4)),
                // Levels that are not folders themselves still hold the tree up.
                (0, "Projekti", None),
                (1, "Kuća", None),
                (2, "Nacrti", Some(7)),
                (0, "Računi", Some(6)),
                (1, "2026", Some(2)),
            ]
        );
        assert_eq!(nodes[7].path, "Projekti/Kuća/Nacrti");
        assert_eq!(nodes[6].path, "Projekti/Kuća");
        assert_eq!(nodes[9].messages, 2);
    }
}

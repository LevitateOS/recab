//! What each root has of its own: every root against the last copy
//! ([`crate::base`]). A program or release that changed explains its files
//! (Recipe's receipt says what it wrote); every other difference was made by
//! hand. What both roots have alike is no difference, and neither are the
//! files recab and Recipe keep for themselves.
//!
//! `recab changes` reads both roots. `recab status` gives that answer again
//! while nothing was written to the other root since ([`crate::written`]).
//! Else it compares the two receipts with the base and adds the hand changes
//! the last full check of this boot found ([`CACHE`]).

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::ab::{Running, Status};
use crate::base::{Accounts, Base, Manifest, ACCOUNT_FILES};
use crate::inventory::{Inventory, Node};
use crate::other::{Mounted, OTHER_MOUNT};
use crate::other_record::{Overwrite, Record};
use crate::receipt::{Receipt, Version, Versions, HIDDEN, RELEASE};
use crate::target::require_root;
use crate::written::Mark;
use crate::Slot;

/// The schema of [`Changes`].
pub const CHANGES_SCHEMA_VERSION: u32 = 1;
/// The last full check of this boot, for `status`.
const CACHE: &str = "/run/recab/changes.json";
/// From this many files on, hand changes in one folder are one entry.
const GROUPED: usize = 4;
/// The paths one entry names; the rest is counted in `more`.
const LISTED_PATHS: usize = 200;
/// With more entries than this for one root, files are grouped by higher
/// folders.
const LISTED_ENTRIES: usize = 200;

/// Which root has changes the other lacks.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Relation {
    /// Neither.
    Same,
    /// Only the other root.
    Ahead,
    /// Only the booted root.
    Behind,
    /// Both, different ones.
    Both,
    /// It cannot be told: there was no copy yet since recab keeps track, or
    /// the other root cannot be read or is half-written.
    Unknown,
}

impl Relation {
    fn of(booted: bool, other: bool) -> Self {
        match (booted, other) {
            (false, false) => Relation::Same,
            (false, true) => Relation::Ahead,
            (true, false) => Relation::Behind,
            (true, true) => Relation::Both,
        }
    }
}

#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    /// A program, by its package name.
    Package,
    /// The release; `count` is how many of its packages came with it.
    Release,
    /// One file, link or folder.
    File,
    /// Several files in the folder `name`.
    Files,
}

#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeAction {
    Installed,
    Updated,
    Removed,
    Changed,
    Added,
}

/// One change a root has of its own.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    /// The root that has it.
    pub root: Slot,
    pub kind: ChangeKind,
    /// The package, or the absolute path.
    pub name: String,
    pub action: ChangeAction,
    /// The version before and after, for a package or release.
    pub from: Option<String>,
    pub to: Option<String>,
    /// Made by hand, not by Recipe or recab.
    pub by_hand: bool,
    /// The packages or files it stands for.
    pub count: u64,
    /// The files of a `files` entry, and how many are not named.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl Change {
    /// One line for a person.
    pub fn line(&self) -> String {
        let action = match self.action {
            ChangeAction::Installed => "installed",
            ChangeAction::Updated => "updated",
            ChangeAction::Removed => "removed",
            ChangeAction::Changed => "changed",
            ChangeAction::Added => "added",
        };
        let hand = if self.by_hand { " by hand" } else { "" };
        match self.kind {
            ChangeKind::Files => format!("{}: {} files {action}{hand}", self.name, self.count),
            ChangeKind::File => format!("{}: {action}{hand}", self.name),
            ChangeKind::Package | ChangeKind::Release => {
                let name = match self.kind {
                    ChangeKind::Release => "the release",
                    _ => &self.name,
                };
                match (&self.from, &self.to) {
                    (Some(from), Some(to)) if from != to => {
                        format!("{name}: {action} from {from} to {to}")
                    }
                    (_, Some(version)) | (Some(version), None) => {
                        format!("{name} {version}: {action}")
                    }
                    (None, None) => format!("{name}: {action}"),
                }
            }
        }
    }
}

/// What did not finish in the other root, so it is not whole.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Unfinished {
    /// A copy or an update.
    Copy,
    /// A system change by Recipe.
    Recipe,
}

/// `recab changes --json`: one call says all a front end shows.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct ChangesAnswer {
    #[serde(flatten)]
    pub found: Changes,
    /// `false`: the roots could not be compared (`note` says why), and
    /// `changes` holds what is known without that.
    pub by_hand_checked: bool,
    pub unfinished: Option<Unfinished>,
    /// What `recab status --json` prints, taken after the check.
    pub status: Status,
}

/// The changes of both roots, as a check found them.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Changes {
    pub schema_version: u32,
    pub booted: Slot,
    pub other: Slot,
    pub relation: Relation,
    pub changes: Vec<Change>,
    /// Why the relation cannot be told, with the way forward.
    pub note: Option<String>,
}

/// A package a root holds in another version than at the last copy.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PackageChange {
    pub name: String,
    pub from: Option<Version>,
    pub to: Option<Version>,
}

impl PackageChange {
    pub fn action(&self) -> ChangeAction {
        match (&self.from, &self.to) {
            (None, _) => ChangeAction::Installed,
            (_, None) => ChangeAction::Removed,
            _ => ChangeAction::Updated,
        }
    }

    pub fn change(&self, root: Slot, count: u64) -> Change {
        let version = |v: &Option<Version>| v.as_ref().map(|v| v.version.clone());
        Change {
            root,
            kind: match self.name.as_str() {
                RELEASE => ChangeKind::Release,
                _ => ChangeKind::Package,
            },
            name: self.name.clone(),
            action: self.action(),
            from: version(&self.from),
            to: version(&self.to),
            by_hand: false,
            count,
            paths: Vec::new(),
            more: 0,
        }
    }

    /// Both roots only moved this package forward since the last copy, and
    /// `beside`, the other one's change of it, has the newer version. Then a
    /// copy takes that one, and the root with it lacks nothing of this.
    pub fn is_older_than(&self, beside: &PackageChange) -> bool {
        let (Some(own), Some(newer)) = (&self.to, &beside.to) else {
            return false;
        };
        let forward = |to: &Version| {
            let from = self.from.as_ref();
            from.is_none_or(|from| crate::version::is_older(&from.version, &to.version))
        };
        self.name == beside.name
            && self.name != RELEASE
            && forward(own)
            && forward(newer)
            && crate::version::is_older(&own.version, &newer.version)
    }
}

/// `own` without the packages that `beside`, the changes of the other root,
/// has in a newer version.
fn not_older(own: &[PackageChange], beside: &[PackageChange]) -> Vec<PackageChange> {
    own.iter()
        .filter(|package| !beside.iter().any(|newer| package.is_older_than(newer)))
        .cloned()
        .collect()
}

/// What made a file differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cause {
    Hand,
    /// A changed package, as its receipt says.
    Package,
    /// A folder that is there, or gone, with what is in it.
    Contents,
}

/// A file, link or folder that differs from the last copy.
#[derive(Debug, Clone)]
pub(crate) struct FileChange {
    pub path: Vec<u8>,
    pub action: ChangeAction,
    /// What it is; `None` when it is gone.
    pub now: Option<Node>,
    /// What it was; `None` when it is new.
    was: Option<Node>,
    pub cause: Cause,
}

impl FileChange {
    /// What it is, or was when it is gone.
    pub fn node(&self) -> &Node {
        self.now
            .as_ref()
            .or(self.was.as_ref())
            .expect("a change has a file before or after")
    }
}

/// One root, read whole.
pub(crate) struct Side {
    pub slot: Slot,
    pub root: PathBuf,
    pub files: Inventory,
    pub receipt: Receipt,
    pub accounts: Accounts,
}

impl Side {
    fn read(
        slot: Slot,
        root: &Path,
        boundaries: &BTreeSet<Vec<u8>>,
        before: Option<&Inventory>,
    ) -> Result<Self> {
        let known = before.map(Inventory::known);
        Ok(Side {
            slot,
            root: root.to_path_buf(),
            files: Inventory::capture_with_known(root, boundaries, known.as_ref())?,
            receipt: Receipt::read(crate::receipt::text(root)?.as_deref())?,
            accounts: crate::base::accounts(root)?,
        })
    }
}

/// What one root has of its own.
#[derive(Debug, Clone, Default)]
pub(crate) struct Own {
    pub packages: Vec<PackageChange>,
    pub files: Vec<FileChange>,
}

impl Own {
    /// The changes for a person, as those of root `slot`.
    pub fn changes(&self, slot: Slot) -> Vec<Change> {
        let mut changes = package_changes(slot, &self.packages);
        changes.extend(file_changes(slot, self));
        changes
    }

    pub fn by_hand(&self) -> impl Iterator<Item = &FileChange> {
        self.files.iter().filter(|file| file.cause == Cause::Hand)
    }
}

/// Both roots compared with the last copy.
pub(crate) struct Checked {
    pub booted: Side,
    pub other: Side,
    pub booted_own: Own,
    pub other_own: Own,
    /// What both changed alike since the last copy.
    pub alike: Own,
    /// There is a base to compare with.
    pub based: bool,
    /// Why there is none.
    no_base: String,
    /// Where the other root is read, when it is mounted for this alone.
    mounted: Option<Mounted>,
}

impl Checked {
    /// The packages of `own` that `beside` does not have, not in a newer
    /// version either.
    fn lacking(&self, own: &Own, beside: &Own) -> Vec<PackageChange> {
        // Without a base nobody knows which version came from which.
        match self.based {
            true => not_older(&own.packages, &beside.packages),
            false => own.packages.clone(),
        }
    }

    pub fn relation(&self) -> Relation {
        let has = |own: &Own, beside: &Own| {
            !self.lacking(own, beside).is_empty() || own.by_hand().next().is_some()
        };
        let (booted, other) = (&self.booted_own, &self.other_own);
        match Relation::of(has(booted, other), has(other, booted)) {
            Relation::Same => Relation::Same,
            _ if !self.based => Relation::Unknown,
            relation => relation,
        }
    }

    pub fn changes(&self) -> Vec<Change> {
        let of = |slot: Slot, own: &Own, beside: &Own| {
            let mut changes = package_changes(slot, &self.lacking(own, beside));
            changes.extend(file_changes(slot, own));
            changes
        };
        let mut changes = of(self.booted.slot, &self.booted_own, &self.other_own);
        changes.extend(of(self.other.slot, &self.other_own, &self.booted_own));
        changes
    }

    pub fn answer(&self) -> Changes {
        let relation = self.relation();
        Changes {
            schema_version: CHANGES_SCHEMA_VERSION,
            booted: self.booted.slot,
            other: self.other.slot,
            relation,
            changes: self.changes(),
            note: (relation == Relation::Unknown).then(|| self.no_base.clone()),
        }
    }
}

const NO_BASE: &str = "recab has no record of the last copy, so it cannot tell which root made which change. Look at both; the next copy starts the record.";

/// Why there is no base, and what gives one.
fn no_base(running: &Running) -> Result<String> {
    let (default, known) = running.esp.default_for_everyone()?;
    if (known || default.is_some()) && default != Some(running.booted) {
        return Ok(format!(
            "recab has no record of the last copy, so it cannot tell yet which root made which change. After an update by an older recab it starts the record when root {} becomes the boot default.",
            running.booted
        ));
    }
    Ok(NO_BASE.to_string())
}

// ---- comparing ----

/// The same file for a person: folders and links of any age, and files of
/// any age with the same content. A change of the time alone is none.
pub(crate) fn same(a: &Node, b: &Node) -> bool {
    a.kind == b.kind
        && a.uid == b.uid
        && a.gid == b.gid
        && (a.kind == "link" || a.mode == b.mode)
        && a.xattrs == b.xattrs
        && a.link == b.link
        && a.content == b.content
}

/// The same in both roots: a root's own names in its slot files apart.
pub(crate) fn same_in_both(a: &Node, b: &Node) -> bool {
    if a.normalized.is_none() || a.normalized != b.normalized {
        return same(a, b);
    }
    let bare = |node: &Node| Node {
        content: None,
        ..node.clone()
    };
    same(&bare(a), &bare(b))
}

/// Files recab and Recipe keep for themselves in a root.
fn kept_by_tools(path: &str, node: &Node) -> bool {
    const FILES: &[&str] = &[
        recinit::installed::IMMUTABLE_CONFIG,
        ".recipe-target-metadata.json",
        "etc/ld.so.cache",
        "usr/lib/recipe/system.json",
        "usr/lib/recipe/system.json.new",
        "usr/lib/recipe/change.json",
        "usr/lib/recipe/effects-due",
        "usr/lib/recipe/ldconfig-due",
        "usr/lib/recipe/modes-checked",
        "usr/lib/recipe/profile",
    ];
    let name = path.rsplit('/').next().unwrap_or_default();
    FILES.contains(&path)
        || path
            .split('/')
            .any(|part| part.starts_with(".recipe-write-") || part.starts_with(".recipe-old-"))
        || name == crate::runtime::POLICY_FILE
        || (path == "etc/mtab" && node.kind == "link")
        || (path == "etc/resolv.conf"
            && node.link.as_deref() == Some(crate::runtime::NM_RESOLV.as_bytes()))
}

/// The files of a finished copy, for its base: `now`, read after recab wrote
/// its own files into the copy that was verified as `verified`. What differs
/// otherwise somebody else wrote meanwhile. It stays in the base as verified,
/// so the next check lists it as changed by hand; `true` when there is any.
/// `clock`: [`crate::runtime::clock_without_block`] of the booted root.
pub(crate) fn as_copied(
    verified: Inventory,
    now: Inventory,
    clock: Option<&str>,
) -> (Inventory, bool) {
    let version = now.version;
    let mut pairs: BTreeMap<Vec<u8>, (Option<Node>, Option<Node>)> = BTreeMap::new();
    for node in verified.entries {
        let path = node.path.clone();
        pairs.entry(path).or_default().0 = Some(node);
    }
    for node in now.entries {
        let path = node.path.clone();
        pairs.entry(path).or_default().1 = Some(node);
    }
    // What recab wrote now, not what was there: a unit file changed meanwhile
    // is somebody's change.
    let wrote = |pair: &(Option<Node>, Option<Node>)| {
        pair.1.as_ref().is_some_and(crate::package::is_recabs)
    };
    let recabs = |path: &[u8], node: &Node| {
        kept_by_tools(&String::from_utf8_lossy(path), node)
            || (path == crate::runtime::HWCLOCK.as_bytes()
                && node.kind == "file"
                && node.mode == 0o644
                && clock.is_some()
                && node.content.as_deref() == clock)
    };
    // Folders that came or went with a file of recab's.
    let mut with_recabs: HashSet<Vec<u8>> = HashSet::new();
    for (path, pair) in &pairs {
        if let (Some(node), None) | (None, Some(node)) = pair {
            if recabs(path, node) || wrote(pair) {
                with_recabs.extend(above(path).map(<[u8]>::to_vec));
            }
        }
    }
    let mut changed = false;
    let mut entries = Vec::new();
    for (path, pair) in pairs {
        let copied = wrote(&pair)
            || match (&pair.0, &pair.1) {
                (Some(was), Some(is)) => same(was, is) || recabs(&path, was) || recabs(&path, is),
                (Some(node), None) | (None, Some(node)) => {
                    recabs(&path, node) || (node.kind == "dir" && with_recabs.contains(&path))
                }
                (None, None) => true,
            };
        let (was, is) = pair;
        changed |= !copied;
        entries.extend(if copied { is } else { was });
    }
    (Inventory { version, entries }, changed)
}

pub(crate) fn at_or_below(path: &[u8], folder: &[u8]) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.is_empty() || rest[0] == b'/')
}

/// The folders above `path`, nearest first.
pub(crate) fn above(path: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut path = path;
    std::iter::from_fn(move || {
        path = &path[..path.iter().rposition(|byte| *byte == b'/')?];
        Some(path)
    })
}

/// What a root was at the last copy.
struct Was<'a> {
    files: &'a Inventory,
    receipt: &'a Receipt,
    accounts: &'a Accounts,
}

/// Every file of `now` that is not as it was. `boundaries` were not read.
fn differing(was: &Was, now: &Side, boundaries: &BTreeSet<Vec<u8>>) -> Vec<FileChange> {
    let mut pairs: BTreeMap<&[u8], (Option<&Node>, Option<&Node>)> = BTreeMap::new();
    for node in &was.files.entries {
        if !boundaries.iter().any(|b| at_or_below(&node.path, b)) {
            pairs.entry(&node.path).or_default().0 = Some(node);
        }
    }
    for node in &now.files.entries {
        pairs.entry(&node.path).or_default().1 = Some(node);
    }
    let mut found = Vec::new();
    // Folders something came into or went from.
    let mut full: HashSet<(Vec<u8>, ChangeAction)> = HashSet::new();
    for (path, pair) in pairs {
        let action = match pair {
            (Some(old), Some(new)) if same(old, new) => continue,
            (Some(_), Some(_)) => ChangeAction::Changed,
            (None, _) => ChangeAction::Added,
            (_, None) => ChangeAction::Removed,
        };
        let text = String::from_utf8_lossy(path);
        if pair
            .0
            .or(pair.1)
            .is_some_and(|node| kept_by_tools(&text, node))
            || pair
                .1
                .is_some_and(|node| kept_by_tools(&text, node) || crate::package::is_recabs(node))
        {
            full.extend(above(path).map(|folder| (folder.to_vec(), action)));
            continue;
        }
        found.push(FileChange {
            path: path.to_vec(),
            action,
            now: pair.1.cloned(),
            was: pair.0.cloned(),
            cause: match explained(was, now, &text, pair.1) {
                true => Cause::Package,
                false => Cause::Hand,
            },
        });
    }
    // A folder that came or went with its contents is no change of its own.
    for file in &found {
        full.extend(above(&file.path).map(|folder| (folder.to_vec(), file.action)));
    }
    let folders = folders(was.files, &now.files);
    for file in &mut found {
        if file.cause == Cause::Hand
            && file.action != ChangeAction::Changed
            && folders.contains(&file.path)
            && full.contains(&(file.path.clone(), file.action))
        {
            file.cause = Cause::Contents;
        }
    }
    found
}

fn folders(a: &Inventory, b: &Inventory) -> HashSet<Vec<u8>> {
    a.entries
        .iter()
        .chain(&b.entries)
        .filter(|node| node.kind == "dir")
        .map(|node| node.path.clone())
        .collect()
}

/// Whether the packages that changed since `was` explain what `path` is now.
fn explained(was: &Was, now: &Side, path: &str, node: Option<&Node>) -> bool {
    let changed = |name: &str| {
        HIDDEN.contains(&name) || was.receipt.versions.get(name) != now.receipt.versions.get(name)
    };
    // Another release came with another recab, and that wrote its services.
    if changed(RELEASE) && crate::package::is_recabs_path(path.as_bytes()) {
        return true;
    }
    if ACCOUNT_FILES.contains(&path) {
        return accounts_explained(was, now, path, &changed);
    }
    // A new version of a settings file that was changed by hand is put
    // beside it.
    let beside = path
        .strip_suffix(".recipe-new")
        .filter(|path| path.starts_with("etc/"));
    if let Some(config) = beside {
        let owners = now.receipt.owners(config.as_bytes());
        return match node {
            Some(node) => owners
                .iter()
                .any(|(name, file)| changed(name) && file.sha256 == node.content),
            None => {
                let old = was.receipt.owners(config.as_bytes());
                owners.iter().chain(old).any(|(name, _)| changed(name))
            }
        };
    }
    let owners = now.receipt.owners(path.as_bytes());
    match node {
        Some(node) => owners.iter().any(|(name, file)| {
            changed(name) && (HIDDEN.contains(&name.as_str()) || file.matches(node))
        }),
        None => {
            let owned = |receipt: &Receipt, path: &[u8], files_only: bool| {
                receipt
                    .owners(path)
                    .iter()
                    .any(|(name, file)| changed(name) && !(files_only && file.is_folder()))
            };
            // Or it was in a folder that stood where a package has a file.
            owners.is_empty()
                && (owned(was.receipt, path.as_bytes(), false)
                    || above(path.as_bytes()).any(|folder| {
                        owned(was.receipt, folder, true) || owned(&now.receipt, folder, true)
                    }))
        }
    }
}

/// Every line of an account file that differs is of an account a changed
/// package brought.
fn accounts_explained(was: &Was, now: &Side, path: &str, changed: &dyn Fn(&str) -> bool) -> bool {
    let (Some(before), Some(after)) = (was.accounts.get(path), now.accounts.get(path)) else {
        return false;
    };
    let brought: HashSet<&str> = now
        .receipt
        .accounts
        .iter()
        .filter(|(package, _)| changed(package))
        .flat_map(|(_, accounts)| accounts)
        .flat_map(|account| [Some(account.name.as_str()), account.group.as_deref()])
        .flatten()
        .collect();
    let names: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    let mut differing = names
        .into_iter()
        .filter(|name| before.get(*name) != after.get(*name))
        .peekable();
    // The same lines in another order, or another owner of the file.
    differing.peek().is_some()
        && differing.all(|name| {
            brought.contains(name.as_str())
                || (changed(RELEASE) && !before.contains_key(name.as_str()))
        })
}

/// The packages `now` holds otherwise than `was`.
fn differing_packages(was: &Versions, now: &Versions) -> Vec<PackageChange> {
    let names: BTreeSet<&String> = was.keys().chain(now.keys()).collect();
    names
        .into_iter()
        .filter(|name| !HIDDEN.contains(&name.as_str()) && was.get(*name) != now.get(*name))
        .map(|name| PackageChange {
            name: name.clone(),
            from: was.get(name).cloned(),
            to: now.get(name).cloned(),
        })
        .collect()
}

/// Compare both roots with `manifest`, the last copy. Without one, what the
/// roots have alike stands for it: then a difference is known, but not which
/// root made it.
pub(crate) fn compare(
    manifest: Option<Manifest>,
    booted: Side,
    other: Side,
    boundaries: &BTreeSet<Vec<u8>>,
) -> Result<Checked> {
    let based = manifest.is_some();
    let (was, accounts, roots) = match manifest {
        Some(manifest) => (
            Receipt::read(manifest.receipt.as_deref())?,
            manifest.accounts,
            manifest.roots,
        ),
        None => alike(&booted, &other)?,
    };
    // What `side` has of its own, and what it changed as `beside` did.
    let own = |side: &Side, beside: &Side| -> (Own, Own) {
        let theirs: HashMap<&[u8], &Node> = beside
            .files
            .entries
            .iter()
            .map(|node| (node.path.as_slice(), node))
            .collect();
        let empty = Inventory {
            version: 1,
            entries: Vec::new(),
        };
        let was = Was {
            files: roots.get(&side.slot).unwrap_or(&empty),
            receipt: &was,
            accounts: &accounts,
        };
        let (files, alike_files) =
            differing(&was, side, boundaries)
                .into_iter()
                .partition(|file| match (&file.now, theirs.get(file.path.as_slice())) {
                    (Some(ours), Some(theirs)) => !same_in_both(ours, theirs),
                    (None, None) => false,
                    _ => true,
                });
        let (packages, alike_packages) =
            differing_packages(&was.receipt.versions, &side.receipt.versions)
                .into_iter()
                .partition(|package| {
                    side.receipt.versions.get(&package.name)
                        != beside.receipt.versions.get(&package.name)
                });
        let alike = Own {
            packages: alike_packages,
            files: alike_files,
        };
        (Own { packages, files }, alike)
    };
    let (booted_own, alike) = own(&booted, &other);
    let (other_own, _) = own(&other, &booted);
    Ok(Checked {
        booted_own,
        other_own,
        alike,
        booted,
        other,
        based,
        no_base: NO_BASE.to_string(),
        mounted: None,
    })
}

/// What two roots have alike, in place of a base: the packages of the same
/// version, and each file that is the same in both or is, in one of them,
/// as such a package brought it.
fn alike(a: &Side, b: &Side) -> Result<(Receipt, Accounts, BTreeMap<Slot, Inventory>)> {
    let mut receipt = Receipt::read(crate::receipt::text(&a.root)?.as_deref())?;
    receipt.retain(|name| a.receipt.versions.get(name) == b.receipt.versions.get(name));
    let as_brought = |node: &Node| {
        receipt
            .owners(&node.path)
            .iter()
            .any(|(_, file)| file.matches(node))
    };
    let index = |side: &Side| -> HashMap<Vec<u8>, Node> {
        side.files
            .entries
            .iter()
            .map(|node| (node.path.clone(), node.clone()))
            .collect()
    };
    let (in_a, in_b) = (index(a), index(b));
    let mut roots = BTreeMap::new();
    for (side, own, theirs) in [(a, &in_a, &in_b), (b, &in_b, &in_a)] {
        let paths: BTreeSet<&Vec<u8>> = own.keys().chain(theirs.keys()).collect();
        let entries = paths
            .into_iter()
            .filter_map(|path| {
                let (own, theirs) = (own.get(path), theirs.get(path));
                match (own, theirs) {
                    (Some(own), Some(theirs)) if same_in_both(own, theirs) => Some(own),
                    _ => [own, theirs]
                        .into_iter()
                        .flatten()
                        .find(|node| as_brought(node)),
                }
            })
            .cloned()
            .collect();
        roots.insert(
            side.slot,
            Inventory {
                version: 1,
                entries,
            },
        );
    }
    Ok((receipt, b.accounts.clone(), roots))
}

// ---- telling ----

/// `packages` of root `slot` for a person. With another release, the release
/// packages it updated are counted in it.
fn package_changes(slot: Slot, packages: &[PackageChange]) -> Vec<Change> {
    let release = packages.iter().any(|package| package.name == RELEASE);
    let came_along = |package: &&PackageChange| {
        release
            && package.name != RELEASE
            && package.action() == ChangeAction::Updated
            && package.to.as_ref().is_some_and(Version::of_release)
    };
    let along = packages.iter().filter(came_along).count() as u64;
    let mut changes: Vec<Change> = packages
        .iter()
        .filter(|package| !came_along(package))
        .map(|package| {
            let count = if package.name == RELEASE {
                1 + along
            } else {
                1
            };
            package.change(slot, count)
        })
        .collect();
    changes.sort_by_key(|change| change.kind != ChangeKind::Release);
    changes
}

pub(crate) fn shown(path: &[u8]) -> String {
    format!("/{}", String::from_utf8_lossy(path))
}

/// The hand change `file` of root `slot`, alone.
pub(crate) fn file_change(slot: Slot, file: &FileChange) -> Change {
    Change {
        root: slot,
        kind: ChangeKind::File,
        name: shown(&file.path),
        action: file.action,
        from: None,
        to: None,
        by_hand: true,
        count: 1,
        paths: Vec::new(),
        more: 0,
    }
}

/// The hand changes of root `slot`, many in one folder as one entry.
fn file_changes(slot: Slot, own: &Own) -> Vec<Change> {
    // New and gone folders: what is in them is told under the topmost.
    let whole: HashSet<(&[u8], ChangeAction)> = own
        .files
        .iter()
        .filter(|file| file.cause == Cause::Contents)
        .map(|file| (file.path.as_slice(), file.action))
        .collect();
    let files: Vec<(&[u8], &FileChange)> = own
        .by_hand()
        .map(|file| {
            let mut folders = above(&file.path);
            let nearest = folders.next().unwrap_or_default();
            let topmost = std::iter::once(nearest)
                .chain(folders)
                .filter(|folder| whole.contains(&(*folder, file.action)))
                .last();
            (topmost.unwrap_or(nearest), file)
        })
        .collect();
    let mut depth = files
        .iter()
        .map(|(folder, _)| folder.split(|byte| *byte == b'/').count())
        .max()
        .unwrap_or_default();
    loop {
        let changes = grouped(slot, &files, depth);
        if changes.len() <= LISTED_ENTRIES || depth == 0 {
            return changes;
        }
        // One step up from very deep joins little.
        depth = (depth - 1).min(4);
    }
}

/// `files` grouped by action and folder, folders cut to `depth` names.
fn grouped(slot: Slot, files: &[(&[u8], &FileChange)], depth: usize) -> Vec<Change> {
    let mut groups: BTreeMap<(Vec<u8>, ChangeAction), Vec<&FileChange>> = BTreeMap::new();
    for (folder, file) in files {
        let names: Vec<&[u8]> = folder.split(|byte| *byte == b'/').take(depth).collect();
        let key = (names.join(&b'/'), file.action);
        groups.entry(key).or_default().push(file);
    }
    let mut changes = Vec::new();
    for ((folder, _), files) in groups {
        if files.len() < GROUPED {
            changes.extend(files.iter().map(|file| file_change(slot, file)));
            continue;
        }
        changes.push(Change {
            kind: ChangeKind::Files,
            name: shown(&folder),
            count: files.len() as u64,
            paths: files
                .iter()
                .take(LISTED_PATHS)
                .map(|file| shown(&file.path))
                .collect(),
            more: files.len().saturating_sub(LISTED_PATHS) as u64,
            ..file_change(slot, files[0])
        });
    }
    changes.sort_by(|a, b| a.name.cmp(&b.name));
    changes
}

// ---- reading ----

fn step(events: bool, id: &str, status: &str) {
    if events {
        crate::stop::step(id, status);
    }
}

/// Read both roots and compare them with the last copy (the caller holds
/// the lock). Only files whose identity changed since are read again.
/// `events`: tell the three steps of `recab changes`. The result is kept for
/// `status`.
pub(crate) fn check(running: &Running, events: bool) -> Result<Checked> {
    check_at(running, other_root(running)?, events)
}

/// Where the other root can be read: where it is mounted, else mounted
/// read-only for this run.
pub(crate) fn other_root(running: &Running) -> Result<(PathBuf, Option<Mounted>)> {
    if let Some(point) = running.other_mount()? {
        return Ok((point, None));
    }
    let device = crate::other::device(running.record.uuid(running.other()))?;
    let device = crate::luks::open_other(&device, &format!("root {}", running.other()))?;
    let point = Path::new(OTHER_MOUNT).with_file_name("changes");
    let mounted = Mounted::new(&device, &point, "ro,noload,nosuid,nodev,noexec")?;
    Ok((point, Some(mounted)))
}

pub(crate) fn check_at(
    running: &Running,
    (point, mounted): (PathBuf, Option<Mounted>),
    events: bool,
) -> Result<Checked> {
    let source = running.bare_root()?;
    let boundaries = crate::booted::boundaries(Some(&point))?;
    let state_dir = &running.target.state_dir;
    let stored = || -> Result<(Option<Base>, Option<Manifest>)> {
        let base = crate::base::read(running)?;
        let manifest = match &base {
            Some(base) => crate::base::manifest(state_dir, base)?,
            None => None,
        };
        Ok((base, manifest))
    };
    let (mut base, mut manifest) = stored()?;
    // Before reading: what is written meanwhile is not in the answer.
    let mark = Mark::take(&point);
    let read = |id: &str, slot: Slot, root: &Path| -> Result<Side> {
        step(events, id, "running");
        let before = manifest.as_ref().and_then(|m| m.roots.get(&slot));
        let side = Side::read(slot, root, &boundaries, before)?;
        crate::stop::check()?;
        step(events, id, "done");
        Ok(side)
    };
    let booted = read("running", running.booted, &source)?;
    let other = read("other", running.other(), &point)?;
    step(events, "compare", "running");
    let record = crate::other_record::read(running)?;
    // The fingerprint is taken after the root was read: equal, it was read as
    // it was copied.
    if base.is_none() && record.as_ref().is_some_and(unsettled) {
        let now = crate::other_record::fingerprint(&point)?;
        if record.as_ref().and_then(|r| r.fingerprint.as_ref()) == Some(&now) {
            crate::base::write_after_update(running, &booted, &other)?;
            (base, manifest) = stored()?;
        }
    }
    let mut checked = compare(manifest, booted, other, &boundaries)?;
    if !checked.based {
        checked.no_base = no_base(running)?;
    }
    checked.mounted = mounted;
    keep(running, base.as_ref(), &checked.answer(), mark);
    step(events, "compare", "done");
    Ok(checked)
}

/// The base can be made from the other root as it is recorded.
fn unsettled(record: &Record) -> bool {
    record.as_copied && !record.changed_by_hand && record.writing.is_none()
}

/// After an update by a recab that kept no base: make it, once, before the
/// other root is changed (the caller holds the lock). Reads both roots.
pub(crate) fn settle(running: &Running) -> Result<()> {
    let record = crate::other_record::read(running)?;
    if record.as_ref().is_some_and(unsettled) && crate::base::read(running)?.is_none() {
        check(running, false)?;
    }
    Ok(())
}

/// `recab changes`: what each root has of its own, hand changes included.
/// A root that is not whole, or that cannot be mounted, is not compared: the
/// answer then says so and holds what is known.
pub fn changes(events: bool) -> Result<ChangesAnswer> {
    require_root("changes")?;
    let running = Running::read()?;
    let _lock = running.target.lock()?;
    if events {
        crate::stop::plan(&[
            ("running", "Read the booted root"),
            ("other", "Read the other root"),
            ("compare", "Compare them with the last copy"),
        ]);
    }
    let record = crate::other_record::read(&running)?;
    let mut no_mount = None;
    let found = if half_written(record.as_ref()).is_some() {
        None
    } else {
        match other_root(&running) {
            Ok(root) => Some(check_at(&running, root, events)?.answer()),
            Err(err) => {
                crate::stop::check()?;
                no_mount = Some(format!(
                    "Root {other} could not be mounted, so what it holds is not known ({err:#}). If nothing in it matters, 'recab copy --fresh' overwrites it.",
                    other = running.other()
                ));
                None
            }
        }
    };
    let mut status = crate::ab::status_of(&running)?;
    if no_mount.is_some() {
        status.relation = Relation::Unknown;
        status.relation_note = no_mount;
        status.by_hand_checked = false;
    }
    let by_hand_checked = found.is_some();
    let found = found.unwrap_or_else(|| Changes {
        schema_version: CHANGES_SCHEMA_VERSION,
        booted: status.booted,
        other: status.other,
        relation: status.relation,
        changes: status.changes.clone(),
        note: status.relation_note.clone(),
    });
    if events {
        crate::stop::done();
    }
    Ok(ChangesAnswer {
        found,
        by_hand_checked,
        unfinished: status.unfinished,
        status,
    })
}

/// Why the other root is not whole.
pub(crate) enum Half {
    /// A copy or update into it did not finish: nothing in it is anyone's.
    Copy,
    /// So did one that had saved what the root had of its own.
    Merge,
    /// A Recipe change into it did not finish.
    Recipe(crate::other_record::Writing),
}

impl Half {
    fn unfinished(&self) -> Unfinished {
        match self {
            Half::Copy | Half::Merge => Unfinished::Copy,
            Half::Recipe(_) => Unfinished::Recipe,
        }
    }

    /// What happened and how to go on.
    pub fn text(&self, other: Slot) -> String {
        match self {
            Half::Copy => format!("A copy into root {other} did not finish. Run 'recab copy' again."),
            Half::Merge => format!(
                "The last copy did not finish: root {other} does not have all of its changes back yet, and recab keeps them. Run 'recab copy' again to finish it."
            ),
            Half::Recipe(writing) => format!(
                "A system change into root {other} did not finish{}. Run the same command again to finish it.",
                writing
                    .by
                    .as_deref()
                    .map(|by| format!(" ('{by}')"))
                    .unwrap_or_default()
            ),
        }
    }
}

/// Whether the other root is not whole, as recorded. `status` takes no lock,
/// so there a write may also still be running.
pub(crate) fn half_written(record: Option<&Record>) -> Option<Half> {
    let record = record?;
    match record.overwriting {
        Some(Overwrite::Merge) => Some(Half::Merge),
        Some(Overwrite::Copy) => Some(Half::Copy),
        None => record.writing.clone().map(Half::Recipe),
    }
}

/// What can be told without reading the roots.
pub(crate) struct Quick {
    pub relation: Relation,
    pub changes: Vec<Change>,
    /// The changes are of a full check, and nothing was written to the other
    /// root since.
    pub by_hand_checked: bool,
    pub note: Option<String>,
    pub unfinished: Option<Unfinished>,
}

/// The two receipts against the base, and the hand changes the last full
/// check of this boot found. Works without root.
pub(crate) fn quick(running: &Running, record: Option<&Record>) -> Result<Quick> {
    let base = crate::base::read(running)?;
    let half = half_written(record);
    let point = running.other_mount()?;
    let kept = kept(running, base.as_ref());
    // The last check knows it all while nothing was written since. It also
    // knows more than can be read now of a root that is not mounted, but not
    // whether that root was mounted and written in between.
    if let Some(Kept { changes, mark, .. }) = kept
        .as_ref()
        .filter(|kept| half.is_none() && kept.record == record_digest(running))
    {
        let by_hand_checked = match (&point, mark) {
            (Some(point), Some(mark)) => mark.holds(point),
            _ => false,
        };
        if by_hand_checked || point.is_none() {
            return Ok(Quick {
                relation: changes.relation,
                changes: changes.changes.clone(),
                by_hand_checked,
                note: changes.note.clone(),
                unfinished: None,
            });
        }
    }
    let booted = versions(&running.target.root);
    let other = point
        .and_then(|point| versions(&point))
        .filter(|_| !matches!(half, Some(Half::Copy)));
    let was = match (&base, record) {
        (Some(base), _) => Some(&base.packages),
        // Still what the booted root was copied from.
        (None, Some(record)) if unsettled(record) => other.as_ref(),
        _ => None,
    };
    let of = |own: Option<&Versions>, beside: Option<&Versions>| -> Vec<PackageChange> {
        let Some(own) = own else {
            return Vec::new();
        };
        let was = match (was, beside) {
            (Some(was), _) => was.clone(),
            (None, Some(beside)) => own
                .iter()
                .filter(|(name, version)| beside.get(*name) == Some(version))
                .map(|(name, version)| (name.clone(), version.clone()))
                .collect(),
            (None, None) => return Vec::new(),
        };
        let mut packages = differing_packages(&was, own);
        if let Some(beside) = beside {
            packages.retain(|package| own.get(&package.name) != beside.get(&package.name));
        }
        packages
    };
    let mut ours = of(booted.as_ref(), other.as_ref());
    let mut theirs = of(other.as_ref(), booted.as_ref());
    if was.is_some() {
        (ours, theirs) = (not_older(&ours, &theirs), not_older(&theirs, &ours));
    }
    let mut changes = package_changes(running.booted, &ours);
    changes.extend(package_changes(running.other(), &theirs));
    if let Some(kept) = kept.filter(|_| half.is_none()) {
        changes.extend(kept.changes.changes.into_iter().filter(|c| c.by_hand));
    }
    let has = |slot: Slot| changes.iter().any(|change| change.root == slot);
    let relation = Relation::of(has(running.booted), has(running.other()));
    // Changed by hand, says the record, and nobody looked what it is.
    let flagged = record.is_some_and(|record| record.changed_by_hand)
        && !changes
            .iter()
            .any(|c| c.by_hand && c.root == running.other());
    let mut note = half.as_ref().map(|half| half.text(running.other()));
    let unfinished = half.as_ref().map(Half::unfinished);
    let relation = match half {
        Some(Half::Copy) => Relation::Behind,
        Some(_) => Relation::Unknown,
        None if booted.is_none() || other.is_none() => {
            note = Some(format!(
                "What root {} holds could not be read. 'recab changes' (as root) reads it.",
                running.other()
            ));
            Relation::Unknown
        }
        None if flagged => {
            note = Some(format!(
                "Root {} was changed by hand. 'recab changes' (as root) says what.",
                running.other()
            ));
            Relation::Unknown
        }
        None if was.is_none() && relation != Relation::Same => {
            note = Some(no_base(running)?);
            Relation::Unknown
        }
        None => relation,
    };
    Ok(Quick {
        relation,
        changes,
        by_hand_checked: false,
        note,
        unfinished,
    })
}

/// The packages of the root at `root`; `None` when that cannot be read here
/// or it has no receipt.
fn versions(root: &Path) -> Option<Versions> {
    let text = crate::receipt::text(root).ok()??;
    crate::receipt::versions(Some(&text)).ok()
}

/// [`CACHE`].
#[derive(Serialize, Deserialize)]
struct Kept {
    boot_id: String,
    /// The base it was compared with.
    base: Option<String>,
    /// The digest of `other.json` then: every write recab knows of changes it.
    record: String,
    /// The other root when it was read. Every write into it changes it.
    #[serde(default)]
    mark: Option<Mark>,
    changes: Changes,
}

fn record_digest(running: &Running) -> String {
    let record = std::fs::read(crate::other_record::path(running)).unwrap_or_default();
    format!("{:x}", Sha256::digest(record))
}

/// Keep `changes`, found with both roots read, for `status`. `mark` was taken
/// before the other root was read.
fn keep(running: &Running, base: Option<&Base>, changes: &Changes, mark: Option<Mark>) {
    let kept = Kept {
        boot_id: crate::proven::boot_id(running),
        base: base.map(|base| base.id.clone()),
        record: record_digest(running),
        mark,
        changes: changes.clone(),
    };
    if let Err(err) = crate::proven::write_json(Path::new(CACHE), &kept) {
        crate::stop::emit(&format!("recab: warning: {err:#}"));
    }
}

/// The last full check of this boot, when it was against `base`.
fn kept(running: &Running, base: Option<&Base>) -> Option<Kept> {
    crate::proven::read_json::<Kept>(Path::new(CACHE)).filter(|kept| {
        kept.boot_id == crate::proven::boot_id(running)
            && kept.base.as_ref() == base.map(|base| &base.id)
            && kept.changes.booted == running.booted
    })
}

/// The other root is a fresh copy: nothing differs. `mark` was taken before
/// the copy was read for the base.
pub(crate) fn keep_same(running: &Running, mark: Option<Mark>) -> Result<()> {
    let base = crate::base::read(running)?;
    let same = Changes {
        schema_version: CHANGES_SCHEMA_VERSION,
        booted: running.booted,
        other: running.other(),
        relation: Relation::Same,
        changes: Vec::new(),
        note: None,
    };
    keep(running, base.as_ref(), &same, mark);
    Ok(())
}

/// At most `most` of `changes` as indented lines, for a refusal.
pub(crate) fn list(changes: &[Change], most: usize) -> String {
    let mut text: String = changes
        .iter()
        .take(most)
        .map(|change| format!("\n  {}", change.line()))
        .collect();
    if changes.len() > most {
        text.push_str(&format!("\n  and {} more", changes.len() - most));
    }
    text
}

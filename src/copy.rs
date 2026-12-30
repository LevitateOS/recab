//! `recab copy` makes the other root an exact copy of the booted root. When
//! that erases something only the other root has, it names it and asks first;
//! `--yes` answers for a run without a person. `recab merge` makes the same
//! copy and gives the other root back what it had of its own:
//!
//! 1. Both roots are compared with the last copy. What both changed
//!    differently is a clash, which `--take` answers. A program that both
//!    only moved forward is none: the newer version is taken.
//! 2. What the other root has of its own is saved in [`DIR`] (only root reads
//!    it): the files, Recipe's receipt, and last `plan.json`, by rename.
//! 3. The booted root is copied over the other one, without a boot entry.
//!    Right before the entries go, `other.json` says `merge`: from there on
//!    the plan is what counts. Until then the next run looks at both roots
//!    again.
//! 4. Files of no returning program are put back, `recipe replay` puts the
//!    programs back, then the files changed by hand in those. Recipe refuses
//!    to write over a file someone changed by hand; where the other root's
//!    program was picked over such a file, it is cleared away before.
//! 5. The boot entries are written, the root is recorded and the saved
//!    folder is removed.
//!
//! With nothing of its own, or with `--fresh`, only the copy is made. `recab
//! update` merges too, and applies the release before the last files.
//!
//! A run that was cut off once the other root's entries were being removed is
//! finished by the next one from the saved plan: every step can be done again,
//! and the plan says which are done.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::ab::{copy_locked, CopyRun, Fresh, Running};
use crate::changes::{
    above, at_or_below, half_written, shown, Cause, Change, ChangeAction, ChangeKind, Checked,
    FileChange, Half, Own, PackageChange, Relation, Side,
};
use crate::error::{classified, error_class, refuse, refuse_clashes, refuse_loss, ErrorClass};
use crate::filesystem::Root;
use crate::inventory::{Inventory, Node};
use crate::other::OTHER_MOUNT;
use crate::other_record::Holds;
use crate::receipt::{Receipt, Recorded, Version, RECEIPT as SYSTEM_RECEIPT, RELEASE};
use crate::sync::SyncReport;
use crate::target::{require_root, Lock};
use crate::Slot;

/// The schema of [`CopyPlan`] and [`Copied`].
pub const COPY_SCHEMA_VERSION: u32 = 1;
/// The clash that stands for all of the other root.
const ROOT: &str = "root";
/// The saved folder, in recab's folder on the shared `/var`. Recipe keeps the
/// recipes it needs while there is something in it.
const DIR: &str = "combine";
const PLAN: &str = "plan.json";
const RECEIPT: &str = "receipt.json";
const RECIPE_PLAN: &str = "recipe-plan.json";
const FILES: &str = "files";
/// Kept free on `/var` beside what is saved.
const ROOM: u64 = 64 * 1024 * 1024;
/// Text files up to this size show how they differ.
const TEXT_BYTES: u64 = 64 * 1024;
const TEXT_LINES: usize = 20;
const TEXT_WIDTH: usize = 200;

/// What a copy does with a change.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Fate {
    /// The booted root has it; it comes with the copy.
    Copied,
    /// The other root has it; it is put back after the copy.
    PutBack,
    /// Both have it.
    Same,
    /// Both changed it, differently: `--take` picks one.
    Clash,
}

#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct CopyItem {
    /// `package:NAME` or `file:PATH`.
    pub id: String,
    pub fate: Fate,
    /// The version of the other of the two roots, when both only moved this
    /// program forward and this is the newer one, which is kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newer_than: Option<String>,
    #[serde(flatten)]
    pub change: Change,
}

/// What one root has of a clash.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Default, Serialize)]
pub struct ClashSide {
    /// A program's version.
    pub version: Option<String>,
    /// In words, for a file or a program that is gone.
    pub description: Option<String>,
    /// The lines only this root has, of a small text file everyone may read.
    pub lines: Vec<String>,
}

#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct Clash {
    /// `package:NAME`, `file:PATH`, or `root`: what the other root has of its
    /// own cannot be told.
    pub id: String,
    #[serde(rename = "A")]
    pub a: ClashSide,
    #[serde(rename = "B")]
    pub b: ClashSide,
    /// The root `--take` picked.
    pub picked: Option<Slot>,
}

/// `recab copy --dry-run --json`.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct CopyPlan {
    pub schema_version: u32,
    /// The root that gets both roots' changes: the other one.
    pub into: Slot,
    /// The root that is copied: the booted one.
    pub from: Slot,
    pub items: Vec<CopyItem>,
    pub clashes: Vec<Clash>,
}

/// What only the other root has, so that an exact copy erases it: `recab copy
/// --dry-run --json`.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct CopyLoss {
    pub schema_version: u32,
    pub from: Slot,
    pub into: Slot,
    pub changes: Vec<Change>,
    /// Why it cannot be told what the other root has of its own.
    pub unknown: Option<String>,
}

impl CopyLoss {
    pub fn is_nothing(&self) -> bool {
        self.changes.is_empty() && self.unknown.is_none()
    }

    /// For a person.
    pub fn text(&self) -> String {
        let CopyLoss { from, into, .. } = self;
        if let Some(why) = &self.unknown {
            return format!(
                "Copying root {from} to root {into} erases everything in root {into}, and recab cannot tell what it has of its own: {why}"
            );
        }
        if self.changes.is_empty() {
            return format!("Root {into} becomes an exact copy of root {from}. Nothing is lost.");
        }
        let lines: String = self
            .changes
            .iter()
            .map(|change| format!("\n  {}", change.line()))
            .collect();
        format!("Copying root {from} to root {into} erases what only root {into} has:{lines}")
    }
}

/// `recab copy --json` and `recab merge --json`.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct Copied {
    pub schema_version: u32,
    pub from: Slot,
    pub into: Slot,
    /// The other root's filesystem was created anew first.
    pub recreated: bool,
    /// Why it was created anew.
    pub recreated_because: Option<String>,
    /// What the other root had of its own and has again, by its ID.
    pub put_back: Vec<String>,
    /// What the other root had of its own and gave up for the booted root's.
    pub given_up: Vec<String>,
    /// Facts about the run.
    pub notes: Vec<String>,
    pub report: SyncReport,
}

impl Copied {
    /// Nothing done yet.
    pub(crate) fn new(from: Slot) -> Self {
        Copied {
            schema_version: COPY_SCHEMA_VERSION,
            from,
            into: from.other(),
            recreated: false,
            recreated_because: None,
            put_back: Vec::new(),
            given_up: Vec::new(),
            notes: Vec::new(),
            report: SyncReport::default(),
        }
    }
}

/// The flags of `recab copy`.
#[derive(Debug, Clone, Default)]
pub struct CopyOptions {
    /// Answers to clashes: the root whose side stays, and the ID.
    pub take: Vec<(Slot, String)>,
    /// Keep nothing of the other root and create its filesystem anew.
    pub fresh: bool,
}

/// A file to put back into the other root.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedFile {
    /// What it was; without `is_there`, only its path counts: it is removed.
    node: Node,
    is_there: bool,
    /// The name of its content in [`FILES`].
    content: Option<String>,
    /// It belongs to a program that is put back, so it comes after that.
    after_programs: bool,
    /// It was picked with this program, and is given up with it.
    program: Option<String>,
}

/// A file of the booted root that gives way to a program of the other one.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GivenUp {
    program: String,
    path: String,
    /// A folder that stays, as the program had it.
    folder: Option<Node>,
    /// The program's own version is put there before Recipe runs: Recipe
    /// leaves out of a signed update some files the root does not have.
    #[serde(default)]
    in_place: bool,
    /// Nobody changed it: it needs no question.
    #[serde(skip)]
    as_delivered: bool,
}

impl GivenUp {
    /// Whether what is at `path` goes with it.
    fn covers(&self, path: &[u8]) -> bool {
        match self.folder {
            Some(_) => path == self.path.as_bytes(),
            None => at_or_below(path, self.path.as_bytes()),
        }
    }
}

/// `plan.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Saved {
    schema_version: u32,
    into: Slot,
    from: Slot,
    /// The answered clashes.
    taken: BTreeMap<String, Slot>,
    /// What the answer names.
    put_back: Vec<String>,
    gone: Vec<String>,
    programs: Programs,
    files: Vec<SavedFile>,
    given_up: Vec<GivenUp>,
    /// Steps that are done.
    copied: bool,
    cleared: bool,
    programs_done: bool,
}

/// The plan of `recipe replay`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Programs {
    schema_version: u32,
    put_back: Vec<String>,
    remove: Vec<String>,
}

impl Programs {
    fn is_empty(&self) -> bool {
        self.put_back.is_empty() && self.remove.is_empty()
    }
}

fn dir(running: &Running) -> PathBuf {
    running.target.state_dir.join(DIR)
}

/// Remove the saved folder: its plan is finished or given up. Recipe keeps
/// the recipes it names as long as the folder is there.
pub(crate) fn forget(running: &Running) -> Result<()> {
    let dir = dir(running);
    match std::fs::remove_dir_all(&dir) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            Err(err).with_context(|| format!("removing '{}'", dir.display()))
        }
        _ => Ok(()),
    }
}

// ---- planning ----

fn package_id(name: &str) -> String {
    format!("package:{name}")
}

fn change_id(change: &Change) -> String {
    match change.kind {
        ChangeKind::Package | ChangeKind::Release => package_id(&change.name),
        _ => format!("file:{}", change.name),
    }
}

fn file_id(path: &[u8]) -> String {
    format!("file:{}", shown(path))
}

/// Whether the file entry `id` is `path` or a folder above it.
fn names(id: &str, path: &[u8]) -> bool {
    id.strip_prefix("file:").is_some_and(|folder| {
        folder == "/" || at_or_below(shown(path).as_bytes(), folder.as_bytes())
    })
}

/// A program the other root changed, and the booted root too: the program,
/// or files of it by hand.
struct PackageClash<'a> {
    theirs: &'a PackageChange,
    /// Files of the booted root that the other root's change of the program
    /// cannot keep.
    given_up: Vec<GivenUp>,
}

/// The time every file of an image has (`IMAGE_TIMESTAMP` in LevitateOS's
/// `distro/builder/src/artifact/rootfs.rs`): 2026-01-01 00:00:00 UTC.
const IMAGE_TIME: (i64, i64) = (1_767_225_600, 0);

/// Whether `now`, which no package of the booted root owns, is still what the
/// image put there: it has the image's time, it is what the last copy left,
/// and nothing but its contents gives way to `wanted`. The last copy alone
/// does not tell: it may have been changed before that.
fn as_delivered(checked: &Checked, now: &Node, wanted: &Recorded) -> bool {
    let differs = |own: &Own| own.files.iter().any(|file| file.path == now.path);
    checked.based
        && (now.modified, now.modified_ns) == IMAGE_TIME
        && wanted.matches_but_contents(now)
        && !differs(&checked.booted_own)
        && !differs(&checked.alike)
}

/// The files of the booted root that Recipe would refuse to write over, or
/// that would silently come back, when the other root's change of `package`
/// is made again there. A file in `etc/` that was changed by hand is not
/// one: Recipe keeps it, and puts the program's beside it.
fn in_the_way<'a>(
    checked: &'a Checked,
    booted: &HashMap<&[u8], &Node>,
    package: &'a PackageChange,
) -> Vec<GivenUp> {
    let name = package.name.as_str();
    let files = |receipt: &'a Receipt| receipt.files(name).collect::<BTreeMap<_, _>>();
    let held = files(&checked.booted.receipt);
    let wanted = match package.to {
        Some(_) => files(&checked.other.receipt),
        None => BTreeMap::new(),
    };
    let paths: BTreeSet<&str> = held.keys().chain(wanted.keys()).copied().collect();
    let mut found: Vec<GivenUp> = Vec::new();
    for path in paths {
        if found.iter().any(|file| file.covers(path.as_bytes())) {
            continue;
        }
        let (held, wanted) = (held.get(path), wanted.get(path));
        let now = booted.get(path.as_bytes()).copied();
        let is_setting = path.starts_with("etc/")
            && [held, wanted]
                .into_iter()
                .flatten()
                .all(|file| !file.is_folder())
            && now.is_none_or(|node| node.kind != "dir");
        let keeps = match (held, now) {
            (Some(held), Some(now)) => held.matches(now) || is_setting,
            (Some(_), None) => is_setting && wanted.is_none(),
            (None, Some(now)) => {
                let fits = |wanted: &&Recorded| match wanted.is_folder() {
                    true => now.kind == "dir",
                    false => wanted.matches(now) || is_setting,
                };
                // Another program's file is not one changed by hand.
                wanted.is_none_or(fits)
                    || !checked.booted.receipt.owners(path.as_bytes()).is_empty()
            }
            (None, None) => true,
        };
        if !keeps {
            found.push(GivenUp {
                program: name.to_string(),
                path: path.to_string(),
                folder: held
                    .zip(now)
                    .filter(|(held, now)| held.is_folder() && now.kind == "dir")
                    .map(|(held, now)| held.restored(now)),
                in_place: false,
                as_delivered: held.is_none()
                    && now
                        .zip(wanted)
                        .is_some_and(|(now, wanted)| as_delivered(checked, now, wanted)),
            });
        }
    }
    found
}

/// Both roots' changes sorted: what is copied, put back or clashes.
struct Sorted<'a> {
    checked: &'a Checked,
    /// Changes only the other root has.
    packages: Vec<&'a PackageChange>,
    files: Vec<&'a FileChange>,
    /// Files of the image that give way to `packages`.
    delivered: Vec<GivenUp>,
    /// Programs both roots only moved forward: name to the root with the newer
    /// version, which is taken, and the older one.
    newer: BTreeMap<&'a str, (Slot, String)>,
    /// Changed in both.
    package_clashes: Vec<PackageClash<'a>>,
    file_clashes: Vec<&'a FileChange>,
}

/// `taken` are the `--take` answers: one about a program whose newer version
/// would be taken anyway makes it a clash with that answer.
fn sort<'a>(checked: &'a Checked, taken: &BTreeMap<String, Slot>) -> Sorted<'a> {
    let (ours, theirs) = (&checked.booted_own, &checked.other_own);
    let mut sorted = Sorted {
        checked,
        packages: Vec::new(),
        files: Vec::new(),
        delivered: Vec::new(),
        newer: BTreeMap::new(),
        package_clashes: Vec::new(),
        file_clashes: Vec::new(),
    };
    let changed: BTreeSet<&[u8]> = ours
        .files
        .iter()
        .filter(|file| file.cause != Cause::Contents)
        .map(|file| file.path.as_slice())
        .collect();
    let booted: HashMap<&[u8], &Node> = checked
        .booted
        .files
        .entries
        .iter()
        .map(|node| (node.path.as_slice(), node))
        .collect();
    for package in &theirs.packages {
        let own = ours.packages.iter().find(|own| own.name == package.name);
        let given_up = in_the_way(checked, &booted, package);
        let newer = own
            .filter(|_| checked.based && !taken.contains_key(&package_id(&package.name)))
            .and_then(|own| {
                let version = |of: &PackageChange| of.to.as_ref().map(|to| to.version.clone());
                if package.is_older_than(own) {
                    Some((checked.booted.slot, version(package)?))
                } else if own.is_older_than(package) {
                    Some((checked.other.slot, version(own)?))
                } else {
                    None
                }
            });
        let by_hand = given_up.iter().any(|file| !file.as_delivered);
        if !by_hand && (own.is_none() || newer.is_some()) {
            let ours_is_newer = newer.as_ref().is_some_and(|(slot, _)| *slot == checked.booted.slot);
            if !ours_is_newer {
                sorted.packages.push(package);
                sorted.delivered.extend(given_up);
            }
            sorted.newer.extend(newer.map(|newer| (package.name.as_str(), newer)));
        } else {
            sorted.package_clashes.push(PackageClash {
                theirs: package,
                given_up,
            });
        }
    }
    for file in theirs.by_hand() {
        // Its program's clash decides it.
        if sorted.given_up_with(&file.path).is_some() {
            continue;
        }
        // A folder of this path is something else in the booted root, or
        // this file takes the place of a folder the booted root changed.
        let in_the_way = file.now.is_some()
            && above(&file.path).any(|folder| booted.get(folder).is_some_and(|n| n.kind != "dir"));
        let over_changes = file.now.as_ref().is_some_and(|node| node.kind != "dir")
            && booted
                .get(file.path.as_slice())
                .is_some_and(|n| n.kind == "dir")
            && changed
                .iter()
                .any(|path| above(path).any(|folder| folder == file.path));
        if changed.contains(file.path.as_slice()) || in_the_way || over_changes {
            sorted.file_clashes.push(file);
        } else {
            sorted.files.push(file);
        }
    }
    sorted
}

/// `packages` and the files `picked` of `own`, with the folders that came or
/// went.
fn part<'a>(
    own: &'a Own,
    packages: Vec<PackageChange>,
    picked: impl Iterator<Item = &'a FileChange>,
) -> Own {
    let folders = own
        .files
        .iter()
        .filter(|file| file.cause == Cause::Contents);
    Own {
        packages,
        files: folders.chain(picked).cloned().collect(),
    }
}

impl<'a> Sorted<'a> {
    /// The other root has nothing that is put back or asked about.
    fn is_empty(&self) -> bool {
        self.packages.is_empty()
            && self.files.is_empty()
            && self.package_clashes.is_empty()
            && self.file_clashes.is_empty()
    }

    /// The programs of the other root that give way to a newer version.
    fn older(&self) -> impl Iterator<Item = String> + '_ {
        let booted = self.checked.booted.slot;
        let newer = self.newer.iter().filter(move |(_, (slot, _))| *slot == booted);
        newer.map(|(name, _)| package_id(name))
    }

    /// The clash about a program whose answer decides what is at `path`.
    fn given_up_with(&self, path: &[u8]) -> Option<&PackageClash<'a>> {
        self.package_clashes
            .iter()
            .find(|clash| clash.given_up.iter().any(|file| file.covers(path)))
    }

    /// The program of `clash` as the root that changed the files `by_hand`
    /// has it.
    fn package_side(&self, clash: &PackageClash, side: &Side, own: &Own) -> ClashSide {
        let version = side.receipt.versions.get(&clash.theirs.name);
        let version = version.map(|version| version.version.clone());
        // Gone in both: here only by hand when the program should have it.
        let alike = self.checked.alike.by_hand().filter(|file| {
            let owners = side.receipt.owners(&file.path);
            file.now.is_some() || owners.iter().any(|(name, _)| *name == clash.theirs.name)
        });
        let mut files: Vec<String> = own
            .by_hand()
            .chain(alike)
            .filter(|file| clash.given_up.iter().any(|given| given.covers(&file.path)))
            .map(|file| crate::changes::file_change(side.slot, file).line())
            .collect();
        if files.is_empty() && side.slot == self.checked.booted.slot {
            // Changed before the last copy.
            files = clash
                .given_up
                .iter()
                .filter(|file| !file.as_delivered)
                .map(|file| format!("/{}: changed by hand", file.path))
                .collect();
        }
        if files.is_empty() {
            return ClashSide {
                description: version.is_none().then(|| "removed".to_string()),
                version,
                lines: Vec::new(),
            };
        }
        let what = version.unwrap_or_else(|| "not installed".to_string());
        let hand = match files.as_slice() {
            [file] => file.replacen(": ", " ", 1),
            files => format!("{} files changed by hand", files.len()),
        };
        if files.len() > TEXT_LINES {
            let more = files.len() - TEXT_LINES;
            files.truncate(TEXT_LINES);
            files.push(format!("(and {more} more files)"));
        }
        ClashSide {
            version: None,
            description: Some(format!("{what}, with {hand}")),
            lines: files,
        }
    }

    fn plan(&self, taken: &BTreeMap<String, Slot>) -> CopyPlan {
        let (from, into) = (self.checked.booted.slot, self.checked.other.slot);
        let mut items = Vec::new();
        let mut add = |fate: Fate, change: Change| {
            let newer = self.newer.get(change.name.as_str());
            items.push(CopyItem {
                id: change_id(&change),
                fate,
                newer_than: newer
                    .filter(|(slot, _)| change.kind == ChangeKind::Package && *slot == change.root)
                    .map(|(_, older)| older.clone()),
                change,
            });
        };
        let clashing: BTreeSet<&str> = self
            .package_clashes
            .iter()
            .map(|clash| clash.theirs.name.as_str())
            .collect();
        let clashing_files: BTreeSet<&[u8]> = self
            .file_clashes
            .iter()
            .map(|file| file.path.as_slice())
            .collect();
        let ours = &self.checked.booted_own;
        let packages: Vec<PackageChange> = ours
            .packages
            .iter()
            .filter(|package| {
                let name = package.name.as_str();
                !clashing.contains(name) && self.newer.get(name).is_none_or(|(slot, _)| *slot == from)
            })
            .cloned()
            .collect();
        let files = ours.by_hand().filter(|file| {
            !clashing_files.contains(file.path.as_slice())
                && self.given_up_with(&file.path).is_none()
        });
        for change in part(ours, packages, files).changes(from) {
            add(Fate::Copied, change);
        }
        let theirs = part(
            &self.checked.other_own,
            self.packages
                .iter()
                .map(|package| (*package).clone())
                .collect(),
            self.files.iter().copied(),
        );
        for change in theirs.changes(into) {
            add(Fate::PutBack, change);
        }
        for change in self.checked.alike.changes(from) {
            add(Fate::Same, change);
        }
        let mut clashes = Vec::new();
        let mut clash = |id: String, ours: ClashSide, theirs: ClashSide| {
            let (a, b) = match from {
                Slot::A => (ours, theirs),
                Slot::B => (theirs, ours),
            };
            let picked = taken.get(&id).copied();
            clashes.push(Clash { id, a, b, picked });
        };
        let (booted, other) = (&self.checked.booted, &self.checked.other);
        for package in &self.package_clashes {
            add(Fate::Clash, package.theirs.change(into, 1));
            clash(
                package_id(&package.theirs.name),
                self.package_side(package, booted, ours),
                self.package_side(package, other, &self.checked.other_own),
            );
        }
        for file in &self.file_clashes {
            add(Fate::Clash, crate::changes::file_change(into, file));
            let (ours, theirs) = self.file_sides(file);
            clash(file_id(&file.path), ours, theirs);
        }
        CopyPlan {
            schema_version: COPY_SCHEMA_VERSION,
            into,
            from,
            items,
            clashes,
        }
    }

    /// What the two roots have at the path of `file`.
    fn file_sides(&self, file: &FileChange) -> (ClashSide, ClashSide) {
        let node = |files: &crate::inventory::Inventory| {
            files
                .entries
                .iter()
                .find(|node| node.path == file.path)
                .cloned()
        };
        let (booted, other) = (&self.checked.booted, &self.checked.other);
        let (ours, theirs) = (node(&booted.files), node(&other.files));
        let texts = (|| {
            Some((
                text(&booted.root, ours.as_ref()?)?,
                text(&other.root, theirs.as_ref()?)?,
            ))
        })();
        let (our_lines, their_lines) = match texts {
            Some((ours, theirs)) => (only_in(&ours, &theirs), only_in(&theirs, &ours)),
            None => Default::default(),
        };
        let side = |node: Option<Node>, lines| ClashSide {
            version: None,
            description: Some(described(node.as_ref())),
            lines,
        };
        (side(ours, our_lines), side(theirs, their_lines))
    }

    /// The plan to save, once `taken` answers every clash.
    fn decide(&self, taken: &BTreeMap<String, Slot>) -> (Programs, Vec<SavedFile>, Vec<GivenUp>) {
        let into = self.checked.other.slot;
        let mut programs = Programs {
            schema_version: 1,
            ..Programs::default()
        };
        let theirs = |id: &str| taken.get(id) == Some(&into);
        let clashing = self.package_clashes.iter().map(|clash| clash.theirs);
        for package in self.packages.iter().copied().chain(clashing) {
            let clash = self
                .package_clashes
                .iter()
                .any(|clash| clash.theirs.name == package.name);
            if clash && !theirs(&package_id(&package.name)) {
                continue;
            }
            let list = if package.to.is_some() {
                &mut programs.put_back
            } else {
                &mut programs.remove
            };
            list.push(package.name.clone());
        }
        let other_by_hand = self.checked.other_own.by_hand();
        let other_by_hand = other_by_hand.chain(self.checked.alike.by_hand());
        let picked: Vec<&FileChange> = self
            .files
            .iter()
            .copied()
            .chain(
                self.file_clashes
                    .iter()
                    .copied()
                    .filter(|file| theirs(&file_id(&file.path))),
            )
            .chain(other_by_hand.filter(|file| {
                self.given_up_with(&file.path)
                    .is_some_and(|clash| theirs(&package_id(&clash.theirs.name)))
            }))
            .collect();
        let mut given_up: Vec<GivenUp> = self
            .package_clashes
            .iter()
            .filter(|clash| theirs(&package_id(&clash.theirs.name)))
            .flat_map(|clash| clash.given_up.iter())
            .chain(&self.delivered)
            .cloned()
            .collect();
        let in_place = self.put_in_place(&mut given_up);
        // The new folders the files are in come with them.
        let needed: BTreeSet<&[u8]> = picked
            .iter()
            .filter(|file| file.now.is_some())
            .flat_map(|file| above(&file.path))
            .collect();
        let gone: BTreeSet<&[u8]> = picked
            .iter()
            .filter(|file| file.now.is_none())
            .flat_map(|file| above(&file.path))
            .collect();
        let folders = self.checked.other_own.files.iter().filter(|file| {
            file.cause == Cause::Contents
                && match file.now {
                    Some(_) => needed.contains(file.path.as_slice()),
                    None => gone.contains(file.path.as_slice()),
                }
        });
        let mut files: Vec<SavedFile> = picked
            .iter()
            .copied()
            .chain(folders)
            .map(|file| {
                let owners = self.checked.other.receipt.owners(&file.path);
                let returning = owners
                    .iter()
                    .find(|(name, _)| programs.put_back.contains(name));
                SavedFile {
                    is_there: file.now.is_some(),
                    node: file.node().clone(),
                    content: None,
                    after_programs: returning.is_some(),
                    // Leaving that program out leaves this file out. A folder
                    // may hold other files too.
                    program: self
                        .given_up_with(&file.path)
                        .map(|clash| clash.theirs.name.clone())
                        .or_else(|| {
                            returning
                                .filter(|_| file.cause != Cause::Contents)
                                .map(|(name, _)| name.to_string())
                        }),
                }
            })
            .chain(in_place)
            .collect();
        files.sort_by(|a, b| a.node.path.cmp(&b.node.path));
        for (at, file) in files.iter_mut().enumerate() {
            if file.is_there && file.node.kind == "file" {
                file.content = Some(at.to_string());
            }
        }
        (programs, files, given_up)
    }

    /// Mark what the other root's version takes the place of before Recipe
    /// runs, and return those files. Only files of signed updates, which Recipe
    /// makes the same again, and only as the program there brought them.
    fn put_in_place(&self, given_up: &mut [GivenUp]) -> Vec<SavedFile> {
        let (booted, other) = (&self.checked.booted, &self.checked.other);
        let mut files = Vec::new();
        for given in given_up.iter_mut().filter(|given| given.folder.is_none()) {
            let (name, path) = (&given.program, given.path.as_bytes());
            let version = other.receipt.versions.get(name);
            let shared = booted
                .receipt
                .owners(path)
                .iter()
                .any(|(owner, _)| owner != name);
            let owners = other.receipt.owners(path);
            let brought = owners.iter().find(|(owner, _)| owner == name);
            let node = brought
                .filter(|(_, file)| !file.is_folder())
                .filter(|_| !shared && version.is_some_and(Version::of_signed_update))
                .and_then(|(_, file)| {
                    let mut entries = other.files.entries.iter();
                    entries.find(|node| node.path == path && file.matches(node))
                });
            if let Some(node) = node {
                given.in_place = true;
                files.push(SavedFile {
                    node: node.clone(),
                    is_there: true,
                    content: None,
                    after_programs: false,
                    program: Some(name.clone()),
                });
            }
        }
        files
    }
}

fn described(node: Option<&Node>) -> String {
    match node {
        None => "removed".into(),
        Some(node) => match node.kind.as_str() {
            "dir" => "a folder".into(),
            "link" => format!(
                "a link to {}",
                String::from_utf8_lossy(node.link.as_deref().unwrap_or_default())
            ),
            _ => format!("{} bytes, mode {:o}", node.size, node.mode),
        },
    }
}

/// The text of `node`, when it is a small text file everyone may read.
fn text(root: &Path, node: &Node) -> Option<String> {
    if node.kind != "file" || node.size > TEXT_BYTES || node.mode & 0o004 == 0 {
        return None;
    }
    let path = Path::new(OsStr::from_bytes(&node.path));
    let text = Root::open(root).ok()?.optional_text(path).ok()??;
    (!text.contains('\0')).then_some(text)
}

/// The lines of `text` that `beside` does not have, as many as fit.
fn only_in(text: &str, beside: &str) -> Vec<String> {
    let mut left: HashMap<&str, usize> = HashMap::new();
    for line in beside.lines() {
        *left.entry(line).or_default() += 1;
    }
    let mut lines = Vec::new();
    for line in text.lines() {
        match left.get_mut(line) {
            Some(count) if *count > 0 => *count -= 1,
            _ => lines.push(line.chars().take(TEXT_WIDTH).collect()),
        }
    }
    if lines.len() > TEXT_LINES {
        let more = lines.len() - TEXT_LINES;
        lines.truncate(TEXT_LINES);
        lines.push(format!("(and {more} more lines)"));
    }
    lines
}

/// `--take` answers as a map; one root per id.
fn answers(take: &[(Slot, String)]) -> Result<BTreeMap<String, Slot>> {
    let mut taken = BTreeMap::new();
    for (slot, id) in take {
        if taken
            .insert(id.clone(), *slot)
            .is_some_and(|before| before != *slot)
        {
            return Err(refuse(format!(
                "'--take' names both roots for {id}; pick one"
            )));
        }
    }
    Ok(taken)
}

fn require_answers(plan: &CopyPlan, taken: &BTreeMap<String, Slot>) -> Result<()> {
    if let Some(id) = taken
        .keys()
        .find(|id| plan.clashes.iter().all(|c| &c.id != *id))
    {
        return Err(refuse(format!(
            "'{id}' is not something both roots changed. 'recab merge --dry-run' lists what is."
        )));
    }
    let open: Vec<&Clash> = plan.clashes.iter().filter(|c| c.picked.is_none()).collect();
    if open.is_empty() {
        return Ok(());
    }
    if open[0].id == ROOT {
        let (from, into) = (plan.from, plan.into);
        let side = match into {
            Slot::A => &open[0].a,
            Slot::B => &open[0].b,
        };
        return Err(refuse_clashes(
            format!(
                "What root {into} has of its own cannot be told: {}. 'recab copy' makes it an exact copy of root {from}.",
                words(side)
            ),
            plan.clone(),
        ));
    }
    let lines: String = open
        .iter()
        .map(|c| {
            format!(
                "\n  {}: root A has {}, root B has {}",
                c.id,
                words(&c.a),
                words(&c.b)
            )
        })
        .collect();
    Err(refuse_clashes(
        format!(
            "Both roots changed these, and only one of each can stay:{lines}\nNothing was changed. Pick a root for each, for example '--take A {}'.",
            open[0].id
        ),
        plan.clone(),
    ))
}

fn words(side: &ClashSide) -> &str {
    let what = side.version.as_deref().or(side.description.as_deref());
    what.unwrap_or_default()
}

/// What the other root has of its own, looked at before anything is written.
enum Look {
    /// Nothing that counts: there is only a copy to make.
    Nothing,
    /// An unfinished copy saved it.
    Saved(Saved),
    /// It cannot be told, for this reason.
    Unknown(String),
    Found(Box<Checked>),
}

/// Look at the other root for a merge (the caller holds the lock). Also says
/// that a release waits in it, which is no change of its own.
fn look(running: &Running, fresh: bool) -> Result<(Look, Option<String>)> {
    if fresh {
        return Ok((Look::Nothing, None));
    }
    let record = crate::other_record::read(running)?;
    let mut look = match half_written(record.as_ref()) {
        Some(Half::Merge) => Look::Saved(load(running)?),
        half => look_at(running, half)?,
    };
    let dropped = match &mut look {
        Look::Found(checked) => drop_release(checked),
        _ => false,
    };
    let release = dropped.then(|| {
        format!(
            "The release waiting in root {} was removed; 'recab update' puts it in again.",
            running.other()
        )
    });
    Ok((look, release))
}

/// Look at the other root itself. `half`: what is not whole about it.
fn look_at(running: &Running, half: Option<Half>) -> Result<Look> {
    match half {
        Some(Half::Copy) => return Ok(Look::Nothing),
        Some(half) => return Ok(Look::Unknown(half.text(running.other()))),
        None => {}
    }
    let other = running.other();
    let unreadable = |err: anyhow::Error| {
        if error_class(&err) == Some(ErrorClass::Stopped) {
            return err;
        }
        refuse(format!(
            "Root {other} could not be read, so it was left as it is ({err:#}). 'recab copy --fresh' overwrites it and keeps nothing of it."
        ))
    };
    let at = crate::changes::other_root(running).map_err(unreadable)?;
    // Without its receipt every program would count as removed there.
    let receipt = crate::receipt::text(&at.0).map_err(unreadable)?;
    let missing = receipt.is_none() && crate::receipt::text(&running.bare_root()?)?.is_some();
    match Receipt::read(receipt.as_deref()) {
        Err(err) => return Ok(Look::Unknown(format!("{err:#}"))),
        Ok(_) if missing => {
            return Ok(Look::Unknown(format!(
                "/{SYSTEM_RECEIPT}, the list of its programs, is gone"
            )))
        }
        Ok(_) => {}
    }
    let checked = crate::changes::check_at(running, at, false).map_err(unreadable)?;
    if checked.relation() == Relation::Unknown {
        let why = "recab has no record of the last copy".to_string();
        return Ok(Look::Unknown(why));
    }
    Ok(Look::Found(Box::new(checked)))
}

/// Take a release waiting in the other root, and what it did to the programs,
/// out of what that root has of its own. `false`: there is none.
fn drop_release(checked: &mut Checked) -> bool {
    let packages = &mut checked.other_own.packages;
    if !packages.iter().any(|package| package.name == RELEASE) {
        return false;
    }
    let (booted, other) = (&checked.booted.receipt, &checked.other.receipt);
    packages.retain(|package| {
        let of_release = match package.action() {
            _ if package.name == RELEASE => true,
            ChangeAction::Updated => package.to.as_ref().is_some_and(|to| to.of_release()),
            // Its files are the release's own now.
            ChangeAction::Removed => booted.files(&package.name).any(|(path, file)| {
                let owners = other.owners(path.as_bytes());
                !file.is_folder() && owners.iter().any(|(name, _)| name == RELEASE)
            }),
            _ => false,
        };
        !of_release
    });
    true
}

/// What a copy after `look` does.
fn plan_of(running: &Running, look: &Look, taken: &BTreeMap<String, Slot>) -> CopyPlan {
    let (from, into) = (running.booted, running.other());
    let mut plan = CopyPlan {
        schema_version: COPY_SCHEMA_VERSION,
        into,
        from,
        items: Vec::new(),
        clashes: Vec::new(),
    };
    match look {
        Look::Nothing | Look::Saved(_) => {}
        Look::Unknown(why) => {
            let known = ClashSide {
                description: Some("the running system".to_string()),
                ..ClashSide::default()
            };
            let unknown = ClashSide {
                description: Some(why.trim_end_matches('.').to_string()),
                ..ClashSide::default()
            };
            let (a, b) = match from {
                Slot::A => (known, unknown),
                Slot::B => (unknown, known),
            };
            plan.clashes.push(Clash {
                id: ROOT.to_string(),
                a,
                b,
                picked: taken.get(ROOT).copied(),
            });
        }
        Look::Found(checked) => plan = sort(checked, taken).plan(taken),
    }
    plan
}

/// `recab copy --dry-run`: what only the other root has, which an exact copy
/// erases.
pub fn copy_loss() -> Result<CopyLoss> {
    require_root("copy")?;
    let running = Running::read()?;
    let _lock = running.target.lock()?;
    Ok(loss(&running)?.0)
}

/// What an exact copy erases, and the roots it was read from (the caller holds
/// the lock).
fn loss(running: &Running) -> Result<(CopyLoss, Option<Box<Checked>>)> {
    let mut loss = CopyLoss {
        schema_version: COPY_SCHEMA_VERSION,
        from: running.booted,
        into: running.other(),
        changes: Vec::new(),
        unknown: None,
    };
    let record = crate::other_record::read(running)?;
    let checked = match look_at(running, half_written(record.as_ref()))? {
        Look::Found(checked) => {
            loss.changes = checked.changes();
            loss.changes.retain(|change| change.root == loss.into);
            Some(checked)
        }
        Look::Unknown(why) => {
            loss.unknown = Some(why);
            None
        }
        Look::Nothing | Look::Saved(_) => None,
    };
    Ok((loss, checked))
}

/// `recab merge --dry-run`: what a run would do. An unfinished merge, which
/// has its answers, is finished without a question.
pub fn merge_plan(options: &CopyOptions) -> Result<CopyPlan> {
    require_root("merge")?;
    let running = Running::read()?;
    let _lock = running.target.lock()?;
    let (look, _) = look(&running, options.fresh)?;
    Ok(plan_of(&running, &look, &answers(&options.take)?))
}

// ---- running ----

/// A copy that is decided: nothing was written for it yet.
#[derive(Default)]
pub(crate) struct Prepared {
    /// What is put back after it.
    saved: Option<Saved>,
    /// The two roots `saved` was made from; none when it is on the disk.
    checked: Option<Box<Checked>>,
    /// The other root's files as they were decided from; none when nothing
    /// was compared, or `saved` is on the disk.
    seen: Option<Inventory>,
    /// The booted root's files as that look read them.
    looked: Option<Inventory>,
    /// What the other root gives up when `saved` is none.
    given_up: Vec<String>,
    /// The release that goes, in words.
    pub release: Option<String>,
}

impl Prepared {
    pub fn puts_back(&self) -> bool {
        self.saved.is_some()
    }
}

/// Look at both roots and decide, or fail with the clashes that have no
/// answer (the caller holds the lock).
pub(crate) fn prepare(running: &Running, options: &CopyOptions) -> Result<Prepared> {
    let taken = answers(&options.take)?;
    let (look, release) = look(running, options.fresh)?;
    let mut prepared = Prepared {
        release,
        ..Prepared::default()
    };
    let checked = match look {
        Look::Saved(saved) => {
            prepared.saved = Some(resume(running, saved, &taken)?);
            return Ok(prepared);
        }
        Look::Unknown(_) => {
            require_answers(&plan_of(running, &look, &taken), &taken)?;
            if taken.get(ROOT) != Some(&running.booted) {
                return Err(refuse(format!(
                    "What root {other} has of its own cannot be told, so only root {booted}'s side can be taken: '--take {booted} root'.",
                    other = running.other(),
                    booted = running.booted
                )));
            }
            return Ok(prepared);
        }
        Look::Nothing => return Ok(prepared),
        Look::Found(checked) => checked,
    };
    let sorted = sort(&checked, &taken);
    let plan = sorted.plan(&taken);
    require_answers(&plan, &taken)?;
    prepared.seen = Some(checked.other.files.clone());
    prepared.looked = Some(checked.booted.files.clone());
    if sorted.is_empty() {
        prepared.given_up = sorted.older().collect();
        return Ok(prepared);
    }
    let (programs, files, given_up) = sorted.decide(&taken);
    if !programs.is_empty() {
        crate::update::resolve("recipe", "recab merge")?;
    }
    let ids = |wanted: &dyn Fn(&CopyItem) -> bool| -> Vec<String> {
        let items = plan.items.iter().filter(|item| wanted(item));
        items.map(|item| item.id.clone()).collect()
    };
    let theirs = |item: &CopyItem| taken.get(&item.id) == Some(&plan.into);
    prepared.saved = Some(Saved {
        schema_version: COPY_SCHEMA_VERSION,
        into: plan.into,
        from: plan.from,
        put_back: ids(&|item| {
            item.fate == Fate::PutBack || (item.fate == Fate::Clash && theirs(item))
        }),
        gone: ids(&|item| item.fate == Fate::Clash && !theirs(item))
            .into_iter()
            .chain(sorted.older())
            .collect(),
        // The versions taken by themselves too, for a run that is finished
        // with one of them named.
        taken: sorted
            .newer
            .iter()
            .map(|(name, (slot, _))| (package_id(name), *slot))
            .chain(taken.clone())
            .collect(),
        programs,
        files,
        given_up,
        copied: false,
        cleared: false,
        programs_done: false,
    });
    prepared.checked = Some(checked);
    Ok(prepared)
}

/// How `recab copy` runs.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExactCopy {
    /// Do not ask before something only the other root has is erased.
    pub yes: bool,
    /// Do not look at the other root, and create its filesystem anew.
    pub fresh: bool,
    /// Nobody is there to ask: refuse instead, with what would be erased.
    pub quiet: bool,
    /// Tell the steps on stderr.
    pub events: bool,
}

/// `recab copy`: the other root becomes exactly the booted root.
pub fn copy(how: ExactCopy) -> Result<Copied> {
    require_root("copy")?;
    let ExactCopy {
        yes,
        fresh,
        quiet,
        events,
    } = how;
    write(quiet, events, fresh, |running| {
        let mut prepared = Prepared::default();
        if fresh {
            return Ok(prepared);
        }
        let (loss, checked) = loss(running)?;
        if !yes && !loss.is_nothing() {
            agree(&loss, quiet || events)?;
        }
        prepared.given_up = loss.changes.iter().map(change_id).collect();
        if let Some(checked) = checked {
            prepared.seen = Some(checked.other.files);
            prepared.looked = Some(checked.booted.files);
        }
        Ok(prepared)
    })
}

/// Ask whether what `loss` names may be erased. An error: no, or nobody could
/// be asked; nothing was written.
fn agree(loss: &CopyLoss, quiet: bool) -> Result<()> {
    let text = loss.text();
    // SAFETY: isatty only reads the descriptor's state.
    if quiet || unsafe { libc::isatty(0) } != 1 {
        return Err(refuse_loss(
            format!(
                "{text}\nNothing was copied. 'recab copy --yes' copies without asking, and 'recab merge' keeps what root {} has.",
                loss.into
            ),
            loss.clone(),
        ));
    }
    eprint!(
        "{text}\n'recab merge' keeps it instead. Copy and erase it? [y/N] "
    );
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    match answer.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => Ok(()),
        _ => Err(refuse("Nothing was copied.")),
    }
}

/// `recab merge`: the other root becomes the booted root with its own changes;
/// see the module documentation. `events`: tell the steps on stderr.
pub fn merge(options: &CopyOptions, quiet: bool, events: bool) -> Result<Copied> {
    require_root("merge")?;
    write(quiet, events, options.fresh, |running| prepare(running, options))
}

/// Write the other root as `decide` says, and make it ready to start.
fn write(
    quiet: bool,
    events: bool,
    fresh: bool,
    decide: impl FnOnce(&Running) -> Result<Prepared>,
) -> Result<Copied> {
    let running = Running::read()?;
    let lock = running.target.lock()?;
    if events {
        crate::stop::plan(&[
            ("check", "Look at both roots"),
            ("copy", "Copy the booted root"),
            ("boot", "Make the copy ready to start"),
        ]);
    }
    step(events, "check", "running");
    let prepared = decide(&running)?;
    if events && prepared.puts_back() {
        crate::stop::plan(&[
            ("check", "Look at both roots"),
            ("save", "Save the changes of the other root"),
            ("copy", "Copy the booted root"),
            ("files", "Put changed files back"),
            ("programs", "Put programs back"),
            ("boot", "Make it ready to start"),
        ]);
    }
    step(events, "check", "done");
    let run = CopyRun {
        fresh,
        quiet,
        events,
        merge: false,
        release: None,
    };
    let (copied, fresh, merge) = fill(&running, &lock, prepared, run)?;

    // Short, and what makes the root usable: no stop from here.
    step(events, "boot", "running");
    let (from, into) = (running.booted, running.other());
    if let Some(merge) = &merge {
        merge.place_all()?;
    }
    running
        .esp
        .copy_slot(from, into, running.record.uuid(into))
        .and_then(|()| running.esp.require_bootable(into))
        // The written entries carry the trial option; the default's must not.
        .and_then(|()| running.esp.reconcile_trial().map(drop))
        .map_err(|err| {
            classified(
                ErrorClass::PartialUpdate,
                format!("root {into} holds the copy, but its boot entries could not be written; run the command again: {err:#}"),
            )
        })?;
    crate::other_record::record_written(&running, Holds::Copy, None).map_err(|err| {
        classified(
            ErrorClass::PartialUpdate,
            format!("root {into} holds the copy and its boot entries, but recording it failed: {err:#}"),
        )
    })?;
    // Changed: nothing is kept, so status does not say it was checked.
    match (merge, fresh) {
        (Some(_), _) => {
            forget(&running)?;
            let _ = crate::changes::check(&running, false);
        }
        (None, Fresh::Same(mark)) => crate::changes::keep_same(&running, mark)?,
        (None, Fresh::Changed) => {}
    }
    step(events, "boot", "done");
    if events {
        crate::stop::done();
    }
    Ok(copied)
}

fn step(events: bool, id: &str, status: &str) {
    if events {
        crate::stop::step(id, status);
    }
}

/// Save what `prepared` puts back. The other root and its record stay as they
/// are.
fn begin(running: &Running, prepared: Prepared, events: bool) -> Result<Option<Saved>> {
    let Some(saved) = prepared.saved else {
        return Ok(None);
    };
    let Some(checked) = prepared.checked else {
        return Ok(Some(saved));
    };
    step(events, "save", "running");
    crate::stop::check()?;
    if let Err(err) = save(&dir(running), &checked.other.root, &saved) {
        // Nothing depends on the folder yet.
        let _ = forget(running);
        return Err(err);
    }
    crate::stop::check()?;
    step(events, "save", "done");
    Ok(Some(saved))
}

/// Save the contents of `saved.files` from `root`, its receipt and the plans
/// in the new folder `dir`.
fn save(dir: &Path, root: &Path, saved: &Saved) -> Result<()> {
    if target_root::exists(dir)? {
        std::fs::remove_dir_all(dir).with_context(|| format!("removing '{}'", dir.display()))?;
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir.join(FILES))
        .with_context(|| format!("creating '{}'", dir.display()))?;
    let receipt = crate::receipt::text(root)?.unwrap_or_default();
    let need = receipt.len() as u64
        + saved
            .files
            .iter()
            .filter(|file| file.content.is_some())
            .map(|file| file.node.size)
            .sum::<u64>();
    let opened = Root::open(dir)?;
    let free = crate::filesystem::free_bytes(&opened)?;
    if free < need + ROOM {
        return Err(refuse(format!(
            "/var has {} MiB free, and saving the changes of root {} needs {} MiB. Free some space on /var and run the command again; nothing was changed.",
            free >> 20,
            saved.into,
            (need + ROOM) >> 20
        )));
    }
    let source = Root::open(root)?;
    for file in &saved.files {
        let Some(name) = &file.content else {
            continue;
        };
        crate::stop::check()?;
        let path = Path::new(OsStr::from_bytes(&file.node.path));
        let mut input = source.entry(path, false)?.open()?;
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join(FILES).join(name))?;
        if Some(copy_hashed(&mut input, &mut output)?) != file.node.content {
            return Err(refuse(format!(
                "'{}' changed while it was saved; stop what writes into root {} and run the command again",
                shown(&file.node.path),
                saved.into
            )));
        }
    }
    let written =
        |name: &str, bytes: &[u8]| target_root::write_durable(&dir.join(name), bytes, Some(0o600));
    written(RECEIPT, receipt.as_bytes())?;
    written(RECIPE_PLAN, &serde_json::to_vec_pretty(&saved.programs)?)?;
    crate::filesystem::flush(&opened)?;
    store(dir, saved)
}

fn store(dir: &Path, saved: &Saved) -> Result<()> {
    target_root::write_durable(&dir.join(PLAN), &serde_json::to_vec(saved)?, Some(0o600))
        .with_context(|| format!("writing '{}'", dir.join(PLAN).display()))
}

fn copy_hashed(input: &mut impl Read, output: &mut impl Write) -> Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let read = input.read(&mut buffer)?;
        if read == 0 {
            return Ok(format!("{:x}", hash.finalize()));
        }
        hash.update(&buffer[..read]);
        output.write_all(&buffer[..read])?;
    }
}

fn load(running: &Running) -> Result<Saved> {
    let path = dir(running).join(PLAN);
    let read = target_root::read_optional(&path)?
        .and_then(|text| serde_json::from_str::<Saved>(&text).ok())
        .filter(|saved| saved.schema_version == COPY_SCHEMA_VERSION);
    read.filter(|saved| saved.into == running.other())
        .ok_or_else(|| {
            refuse(format!(
                "The last merge did not finish, and its plan '{}' cannot be read. What it saved of root {} is still in that folder: take what you need from it, then run 'recab copy --fresh'.",
                path.display(),
                running.other()
            ))
        })
}

/// The saved plan. `taken` may repeat its answers, or give up a program that
/// cannot be put back by taking the booted root's.
fn resume(
    running: &Running,
    mut saved: Saved,
    taken: &BTreeMap<String, Slot>,
) -> Result<Saved> {
    for (id, slot) in taken {
        if saved.taken.get(id) == Some(slot) {
            continue;
        }
        let name = id.strip_prefix("package:").unwrap_or_default();
        let programs = &mut saved.programs;
        let held = programs.put_back.len() + programs.remove.len();
        if *slot == saved.from && !saved.programs_done {
            programs.put_back.retain(|program| program != name);
            programs.remove.retain(|program| program != name);
        }
        if programs.put_back.len() + programs.remove.len() == held {
            return Err(refuse(format!(
                "The last merge is not finished, and '--take {slot} {id}' does not fit what it saved. Run it without that to finish it first."
            )));
        }
        saved.put_back.retain(|given| given != id);
        saved.gone.push(id.clone());
        // Its files are left out with it, and the answer says so. Those of a
        // clash were never named: the answer about the program covers them.
        let (left_out, files): (Vec<_>, Vec<_>) = std::mem::take(&mut saved.files)
            .into_iter()
            .partition(|file| file.program.as_deref() == Some(name));
        saved.files = files;
        for file in left_out {
            let path = &file.node.path;
            if saved.given_up.iter().any(|given| given.covers(path)) {
                continue;
            }
            // Its own entry, or a folder it was counted in, is no longer kept
            // once nothing in there is put back.
            saved.put_back.retain(|given| {
                !names(given, path)
                    || saved.files.iter().any(|file| {
                        (file.is_there || file.node.kind != "dir") && names(given, &file.node.path)
                    })
            });
            saved.gone.push(file_id(path));
        }
        let given_up = saved.given_up.len();
        saved.given_up.retain(|file| file.program != name);
        if saved.cleared && saved.given_up.len() != given_up {
            // The booted root's files are wanted after all: copy again.
            saved.copied = false;
            saved.cleared = false;
        }
        saved.taken.insert(id.clone(), *slot);
    }
    let bytes = serde_json::to_vec_pretty(&saved.programs)?;
    target_root::write_durable(&dir(running).join(RECIPE_PLAN), &bytes, Some(0o600))?;
    store(&dir(running), &saved)?;
    Ok(saved)
}

/// What a copy still has to put back when [`fill`] is done.
pub(crate) struct Merge {
    folder: PathBuf,
    saved: Saved,
}

impl Merge {
    /// Put every saved file back, those of returning programs included. The
    /// last step before the root is made ready to start.
    pub fn place_all(&self) -> Result<()> {
        place(&self.folder, Path::new(OTHER_MOUNT), &self.saved.files, |_| true)
            .map_err(|err| unfinished(&self.saved, err))
    }

    /// Before a release goes into the root: a run cut off from here on begins
    /// again with the copy.
    pub fn begin_again(&mut self) -> Result<()> {
        self.saved.copied = false;
        self.saved.cleared = false;
        self.saved.programs_done = false;
        store(&self.folder, &self.saved)
    }
}

/// Copy the booted root over the other one and put the programs that one had
/// of its own back. The rest of its files ([`Merge::place_all`]), the boot
/// entries and the record are the caller's.
pub(crate) fn fill(
    running: &Running,
    lock: &Lock,
    mut prepared: Prepared,
    run: CopyRun,
) -> Result<(Copied, Fresh, Option<Merge>)> {
    let release = prepared.release.clone();
    let seen = prepared.seen.take();
    let looked = prepared.looked.take();
    let given_up = std::mem::take(&mut prepared.given_up);
    let Some(mut saved) = begin(running, prepared, run.events)? else {
        let (mut copied, fresh) = copy_locked(running, run, seen.as_ref(), looked.as_ref())?;
        copied.given_up = given_up;
        copied.notes.extend(release);
        return Ok((copied, fresh, None));
    };
    let mut copied = put_back(
        running,
        lock,
        &mut saved,
        run,
        seen.as_ref(),
        looked.as_ref(),
    )
    .map_err(|err| {
        // Without the mark the copy ended before it changed the other root.
        let record = crate::other_record::read(running).ok().flatten();
        match half_written(record.as_ref()) {
            Some(Half::Merge) => unfinished(&saved, err),
            _ => err,
        }
    })?;
    copied.put_back.clone_from(&saved.put_back);
    copied.given_up.clone_from(&saved.gone);
    copied.notes.extend(release);
    let folder = dir(running);
    Ok((copied, Fresh::Changed, Some(Merge { folder, saved })))
}

/// Every step the plan has left. The copy records the other root as being
/// merged.
fn put_back(
    running: &Running,
    lock: &Lock,
    saved: &mut Saved,
    run: CopyRun,
    seen: Option<&Inventory>,
    looked: Option<&Inventory>,
) -> Result<Copied> {
    let folder = dir(running);
    let point = Path::new(OTHER_MOUNT);
    let mut copied = Copied::new(saved.from);
    if !saved.copied {
        copied = copy_locked(running, CopyRun { merge: true, ..run }, seen, looked)?.0;
        saved.copied = true;
        store(&folder, saved)?;
    } else {
        crate::other_record::go_on_overwriting(running, run.release)?;
        if running.other_mount()?.is_none() {
            let device = crate::other::device(running.record.uuid(saved.into))?;
            let device = crate::luks::open_other(&device, &format!("root {}", saved.into))?;
            crate::other::unlock(&device)?;
            crate::other::mount(&device, point)?;
        }
    }
    crate::stop::check()?;
    if saved.programs_done {
        return Ok(copied);
    }
    step(run.events, "files", "running");
    // Once only: Recipe may have written the program's own since.
    if !saved.cleared {
        clear(point, &saved.given_up)?;
        saved.cleared = true;
        store(&folder, saved)?;
    }
    // Settings before the programs, which keep them. The rest comes after: a
    // release refuses to replace a file of the last one that was changed.
    place(&folder, point, &saved.files, |file| {
        let mut given_up = saved.given_up.iter();
        (!file.after_programs && file.node.path.starts_with(b"etc/"))
            || given_up.any(|given| given.in_place && given.path.as_bytes() == file.node.path)
    })?;
    step(run.events, "files", "done");
    step(run.events, "programs", "running");
    if !saved.programs.is_empty() {
        crate::stop::check()?;
        replay(lock, &folder, run.events).map_err(|err| not_put_back(saved, err))?;
    }
    saved.programs_done = true;
    store(&folder, saved)?;
    step(run.events, "programs", "done");
    Ok(copied)
}

fn unfinished(saved: &Saved, err: anyhow::Error) -> anyhow::Error {
    if matches!(
        error_class(&err),
        Some(ErrorClass::PartialUpdate | ErrorClass::Stopped)
    ) {
        return err;
    }
    classified(
        ErrorClass::PartialUpdate,
        format!(
            "Root {} does not have everything yet and cannot be started. Its changes are saved, and root {} is as it was. Run the command again to finish: {err:#}",
            saved.into, saved.from
        ),
    )
}

fn not_put_back(saved: &Saved, err: anyhow::Error) -> anyhow::Error {
    if error_class(&err) == Some(ErrorClass::Stopped) {
        return err;
    }
    classified(
        ErrorClass::PartialUpdate,
        format!(
            "Not every program of root {into} could be put back:\n{err:#}\nRoot {into} cannot be started yet; its changes are saved. Run the command again to finish, or leave a program out with '--take {from} package:NAME'.",
            into = saved.into,
            from = saved.from
        ),
    )
}

/// Run `recipe replay` with the saved receipt and plan. Its own events are
/// about its own steps; what it says in words is passed on.
fn replay(lock: &Lock, folder: &Path, events: bool) -> Result<()> {
    let program = crate::update::resolve("recipe", "recab merge")?;
    let mut command = Command::new(program);
    lock.pass_to(&mut command);
    let mut child = command
        .arg("replay")
        .arg("--receipt")
        .arg(folder.join(RECEIPT))
        .arg("--plan")
        .arg(folder.join(RECIPE_PLAN))
        .arg("--machine-events")
        .stdin(Stdio::null())
        // Its last answer says only what the events and its status say.
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("cannot run recipe replay")?;
    crate::stop::set_child(Some(child.id()));
    // A stop asked right before the child was known.
    if crate::stop::is_stopped() {
        // SAFETY: a signal to this process's own running child.
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    }
    let mut said = Vec::new();
    let stderr = child.stderr.take().expect("stderr is piped");
    // By bytes: a build may print some that are not UTF-8, and Recipe stops
    // when nobody reads it any more.
    let mut stderr = BufReader::new(stderr);
    let mut bytes = Vec::new();
    while stderr.read_until(b'\n', &mut bytes).is_ok_and(|read| read > 0) {
        let line = String::from_utf8_lossy(&bytes)
            .trim_end_matches(['\n', '\r'])
            .to_string();
        bytes.clear();
        if line.starts_with('{') {
            continue;
        }
        if events {
            crate::stop::line(&line);
        } else {
            crate::stop::emit(&line);
        }
        said.push(line);
    }
    crate::stop::set_child(None);
    let status = child.wait().context("waiting for recipe replay")?;
    if status.success() {
        return Ok(());
    }
    crate::stop::check()?;
    // Recipe names each program it could not carry over; without such a line
    // the last ones say why.
    let named = |line: &&String| line.contains(" was not carried over: ");
    let mut why: Vec<&str> = said.iter().filter(named).map(String::as_str).collect();
    if why.is_empty() {
        let from = said.len().saturating_sub(12);
        why = said[from..].iter().map(String::as_str).collect();
    }
    let why = why.join("\n");
    Err(anyhow::anyhow!(
        "{} (recipe replay: {})",
        why.trim(),
        target_root::status_text(status)
    ))
}

/// Clear away what is given up for the other root's programs in the root at
/// `point`, a copy of the booted one: the files go, and so does the note that
/// the program there owns them. Recipe then finds nothing changed. A file
/// that another program there owns too stays, for Recipe to decide, and so
/// does one that [`place`] writes over. Can be done again, until Recipe has
/// written.
fn clear(point: &Path, given_up: &[GivenUp]) -> Result<()> {
    if given_up.is_empty() {
        return Ok(());
    }
    let root = Root::open(point)?;
    let text = crate::receipt::text(point)?.unwrap_or_default();
    let receipt = Receipt::read(Some(&text))?;
    let mut disowned: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for file in given_up.iter().filter(|file| !file.in_place) {
        let path = Path::new(&file.path);
        if let Some(folder) = &file.folder {
            let mut report = SyncReport::default();
            crate::sync::metadata(folder, &root.entry(path, false)?, &mut report)?;
            continue;
        }
        let shared = receipt
            .owners(file.path.as_bytes())
            .iter()
            .any(|(name, _)| *name != file.program);
        if !shared && root.file_type(path)?.is_some() {
            root.entry(path, false)?
                .remove()
                .with_context(|| format!("removing '/{}'", file.path))?;
        }
        disowned
            .entry(&file.program)
            .or_default()
            .insert(&file.path);
    }
    let text = crate::receipt::without(&text, &disowned)?;
    let path = point.join(SYSTEM_RECEIPT);
    target_root::write_durable(&path, text.as_bytes(), Some(0o644))
        .with_context(|| format!("writing '{}'", path.display()))?;
    crate::filesystem::flush(&root)
}

/// Put the saved files into the root at `point`: removals first, deepest
/// first, then folders, files and links. Can be done again.
fn place(
    folder: &Path,
    point: &Path,
    files: &[SavedFile],
    wanted: impl Fn(&SavedFile) -> bool,
) -> Result<()> {
    let root = Root::open(point)?;
    let files = || files.iter().filter(|file| wanted(file));
    let path = |file: &SavedFile| PathBuf::from(OsStr::from_bytes(&file.node.path));
    for file in files().rev().filter(|file| !file.is_there) {
        let path = path(file);
        let Some(kind) = root.file_type(&path)? else {
            continue;
        };
        let entry = root.entry(&path, false)?;
        if kind != libc::S_IFDIR {
            entry.remove_file()?;
            continue;
        }
        // A folder the booted root put something into stays.
        match std::fs::remove_dir(entry.path()) {
            Err(err) if err.raw_os_error() != Some(libc::ENOTEMPTY) => return Err(err.into()),
            _ => {}
        }
    }
    let mut report = SyncReport::default();
    for file in files().filter(|file| file.is_there) {
        let node = &file.node;
        let path = path(file);
        (|| -> Result<()> {
            // Something else in the place of a folder gives way: that is
            // what was picked.
            for above in above(&node.path).collect::<Vec<_>>().into_iter().rev() {
                let above = Path::new(OsStr::from_bytes(above));
                if root
                    .file_type(above)?
                    .is_some_and(|kind| kind != libc::S_IFDIR)
                {
                    root.entry(above, false)?.remove_file()?;
                }
            }
            let entry = root.entry(&path, true)?;
            let is_folder = entry.file_type()? == Some(libc::S_IFDIR);
            match node.kind.as_str() {
                "dir" if is_folder => {}
                "dir" => {
                    entry.remove()?;
                    std::fs::create_dir(entry.path())?;
                }
                "link" => {
                    entry.remove()?;
                    let target = node.link.as_deref().context("a saved link has no target")?;
                    entry.symlink(Path::new(OsStr::from_bytes(target)))?;
                }
                _ => {
                    let name = file
                        .content
                        .as_ref()
                        .context("a saved file has no content")?;
                    let mut input = std::fs::File::open(folder.join(FILES).join(name))?;
                    entry.remove()?;
                    let mut output = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(entry.path())?;
                    std::io::copy(&mut input, &mut output)?;
                }
            }
            crate::sync::metadata(node, &entry, &mut report)
        })()
        .with_context(|| format!("putting '{}' back", shown(&node.path)))?;
    }
    crate::filesystem::flush(&root)
}

impl CopyItem {
    /// One line for a person.
    pub fn line(&self) -> String {
        let fate = match self.fate {
            Fate::Copied => "comes with the copy",
            Fate::PutBack => "is put back",
            Fate::Same => "is in both",
            Fate::Clash => "both roots changed it",
        };
        let newer = match &self.newer_than {
            Some(older) => format!(", newer than {older} in root {}", self.change.root.other()),
            None => String::new(),
        };
        format!("{} ({fate}{newer})", self.change.line())
    }
}

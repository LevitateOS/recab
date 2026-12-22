//! `recab combine`: the other root becomes a copy of the booted root and gets
//! back what it had of its own, so it holds both roots' changes.
//!
//! 1. Both roots are compared with the last copy. What both changed
//!    differently is a clash, which `--take` answers.
//! 2. What the other root has of its own is saved in [`DIR`] (only root reads
//!    it): the files, Recipe's receipt, and last `plan.json`, by rename. Then
//!    `other.json` says `combining`: from there on the plan is what counts.
//! 3. The booted root is copied over the other one, without a boot entry.
//! 4. Files of no returning program are put back, `recipe replay` puts the
//!    programs back, then the files changed by hand in those. Recipe refuses
//!    to write over a file someone changed by hand; where the other root's
//!    program was picked over such a file, it is cleared away before.
//! 5. The boot entries are written, the root is recorded and the saved
//!    folder is removed.
//!
//! A run that was cut off is finished by the next one from the saved plan:
//! every step can be done again, and the plan says which are done.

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

use crate::ab::{copy_locked, CopyRun, Running};
use crate::changes::{
    above, at_or_below, half_written, shown, Cause, Change, ChangeKind, Checked, FileChange, Half,
    Own, PackageChange, Side,
};
use crate::error::{classified, error_class, refuse, ErrorClass};
use crate::filesystem::Root;
use crate::guard::Guarded;
use crate::inventory::Node;
use crate::other::OTHER_MOUNT;
use crate::other_record::Holds;
use crate::receipt::{Receipt, Recorded, RECEIPT as SYSTEM_RECEIPT, RELEASE};
use crate::target::{require_root, LOCK_FD_ENV};
use crate::Slot;

/// The schema of [`CombinePlan`] and [`Combined`].
pub const COMBINE_SCHEMA_VERSION: u32 = 1;
/// The saved folder, in recab's folder on the shared `/var`.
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

/// What happens to a change when the roots are combined.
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
pub struct CombineItem {
    /// `package:NAME` or `file:PATH`.
    pub id: String,
    pub fate: Fate,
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
    pub id: String,
    #[serde(rename = "A")]
    pub a: ClashSide,
    #[serde(rename = "B")]
    pub b: ClashSide,
    /// The root `--take` picked.
    pub picked: Option<Slot>,
}

/// `recab combine --dry-run --json`.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct CombinePlan {
    pub schema_version: u32,
    /// The root that gets both roots' changes: the other one.
    pub into: Slot,
    /// The root that is copied: the booted one.
    pub from: Slot,
    pub items: Vec<CombineItem>,
    pub clashes: Vec<Clash>,
}

/// `recab combine --json`.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct Combined {
    pub schema_version: u32,
    pub into: Slot,
    pub from: Slot,
    /// `false`: the other root already had everything, nothing was written.
    pub changed: bool,
    pub notes: Vec<String>,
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
    /// Tells this run's plan from another's.
    id: String,
    into: Slot,
    from: Slot,
    /// The answered clashes.
    taken: BTreeMap<String, Slot>,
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
    /// Changes of the other root that are given up.
    drop: Vec<String>,
}

impl Programs {
    fn is_empty(&self) -> bool {
        self.put_back.is_empty() && self.remove.is_empty() && self.drop.is_empty()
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

fn file_id(path: &[u8]) -> String {
    format!("file:{}", shown(path))
}

/// A program the other root changed, and the booted root too: the program,
/// or files of it by hand.
struct PackageClash<'a> {
    theirs: &'a PackageChange,
    /// Files of the booted root that the other root's change of the program
    /// cannot keep.
    given_up: Vec<GivenUp>,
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
    /// Changed in both.
    package_clashes: Vec<PackageClash<'a>>,
    file_clashes: Vec<&'a FileChange>,
}

fn sort(checked: &Checked) -> Sorted<'_> {
    let (ours, theirs) = (&checked.booted_own, &checked.other_own);
    let mut sorted = Sorted {
        checked,
        packages: Vec::new(),
        files: Vec::new(),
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
        let in_both = ours.packages.iter().any(|own| own.name == package.name);
        // Without changes of the booted root there is nothing to combine, and
        // the other root stays as it is.
        let given_up = match ours.is_empty() {
            true => Vec::new(),
            false => in_the_way(checked, &booted, package),
        };
        if !in_both && given_up.is_empty() {
            sorted.packages.push(package);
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

    /// Refuse what cannot be combined.
    fn require_possible(&self) -> Result<()> {
        let (booted, other) = (self.checked.booted.slot, self.checked.other.slot);
        if !self.checked.based {
            return Err(refuse(format!(
                "recab has no record of the last copy, so it cannot tell which root made which change. 'recab compare' lists what differs. Make the changes you want to keep from root {other} again in one root, then run 'recab copy --discard-changes'."
            )));
        }
        let release = |own: &Own| own.packages.iter().any(|package| package.name == RELEASE);
        if release(&self.checked.other_own) {
            return Err(refuse(format!(
                "Root {other} holds another release that root {booted} does not have. A release cannot be put back into a copy. Start root {other} ('recab boot-other --older') and run 'recab combine' there, or drop its changes with 'recab copy --discard-changes' and run 'recab update' after that."
            )));
        }
        Ok(())
    }

    fn plan(&self, taken: &BTreeMap<String, Slot>) -> CombinePlan {
        let (from, into) = (self.checked.booted.slot, self.checked.other.slot);
        let mut items = Vec::new();
        let mut add = |fate: Fate, change: Change| {
            let id = match change.kind {
                ChangeKind::Package | ChangeKind::Release => package_id(&change.name),
                _ => format!("file:{}", change.name),
            };
            items.push(CombineItem { id, fate, change });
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
            .filter(|package| !clashing.contains(package.name.as_str()))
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
        CombinePlan {
            schema_version: COMBINE_SCHEMA_VERSION,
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
            let list = if clash && !theirs(&package_id(&package.name)) {
                &mut programs.drop
            } else if package.to.is_some() {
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
        let given_up = self
            .package_clashes
            .iter()
            .filter(|clash| theirs(&package_id(&clash.theirs.name)))
            .flat_map(|clash| clash.given_up.iter().cloned())
            .collect();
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
            .map(|file| SavedFile {
                is_there: file.now.is_some(),
                node: file.node().clone(),
                content: None,
                after_programs: self
                    .checked
                    .other
                    .receipt
                    .owners(&file.path)
                    .iter()
                    .any(|(name, _)| programs.put_back.contains(name)),
                program: self
                    .given_up_with(&file.path)
                    .map(|clash| clash.theirs.name.clone()),
            })
            .collect();
        files.sort_by(|a, b| a.node.path.cmp(&b.node.path));
        for (at, file) in files.iter_mut().enumerate() {
            if file.is_there && file.node.kind == "file" {
                file.content = Some(at.to_string());
            }
        }
        (programs, files, given_up)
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

fn require_answers(plan: &CombinePlan, taken: &BTreeMap<String, Slot>) -> Result<()> {
    if let Some(id) = taken
        .keys()
        .find(|id| plan.clashes.iter().all(|c| &c.id != *id))
    {
        return Err(refuse(format!(
            "'{id}' is not something both roots changed. 'recab combine --dry-run' lists what is."
        )));
    }
    let open: Vec<&Clash> = plan.clashes.iter().filter(|c| c.picked.is_none()).collect();
    if open.is_empty() {
        return Ok(());
    }
    let words = |side: &ClashSide| -> String {
        side.version
            .clone()
            .or(side.description.clone())
            .unwrap_or_default()
    };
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
    Err(refuse(format!(
        "Both roots changed these, and only one of each can stay:{lines}\nPick a root for each, for example 'recab combine --take A {}'.",
        open[0].id
    )))
}

/// `recab combine --dry-run`: what a run would do.
pub fn combine_plan(take: &[(Slot, String)]) -> Result<CombinePlan> {
    require_root("combine")?;
    let running = Running::read()?;
    let _lock = running.target.lock()?;
    let record = crate::other_record::read(&running)?;
    if let Some(half) = half_written(record.as_ref()) {
        return Err(refuse(half.text(running.other())));
    }
    let checked = crate::changes::check(&running, false)?;
    let sorted = sort(&checked);
    sorted.require_possible()?;
    Ok(sorted.plan(&answers(take)?))
}

// ---- running ----

/// `recab combine`: see the module documentation.
pub fn combine(take: &[(Slot, String)], events: bool) -> Result<Combined> {
    require_root("combine")?;
    let taken = answers(take)?;
    let running = Running::read()?;
    let lock = running.target.lock()?;
    crate::proven::require_proven(&running)?;
    if events {
        crate::stop::plan(&[
            ("check", "Look at both systems"),
            ("save", "Save the changes of the other system"),
            ("copy", "Copy the running system"),
            ("files", "Put changed files back"),
            ("programs", "Put programs back"),
            ("boot", "Make it ready to start"),
        ]);
    }
    let record = crate::other_record::read(&running)?;
    let (saved, mut notes) = match half_written(record.as_ref()) {
        Some(Half::Combine) => (resume(&running, &taken)?, vec![
            "The last 'recab combine' did not finish. This run finishes it with the changes it saved."
                .to_string(),
        ]),
        Some(half) => return Err(refuse(half.text(running.other()))),
        None => {
            // Left by a run that was cut off after its last step.
            forget(&running)?;
            match begin(&running, &taken, events)? {
            Some(saved) => (saved, Vec::new()),
            None => {
                if events {
                    crate::stop::done();
                }
                return Ok(Combined {
                    schema_version: COMBINE_SCHEMA_VERSION,
                    into: running.other(),
                    from: running.booted,
                    changed: false,
                    notes: vec![format!(
                        "Root {} already has every change of root {}, so there is nothing to combine.",
                        running.other(),
                        running.booted
                    )],
                });
            }
        }
        }
    };
    let into = saved.into;
    finish(&running, lock, saved, events, &mut notes).map_err(|err| {
        if matches!(
            error_class(&err),
            Some(ErrorClass::PartialUpdate | ErrorClass::Stopped)
        ) {
            return err;
        }
        classified(
            ErrorClass::PartialUpdate,
            format!(
                "Root {into} does not have everything yet and cannot be started. Its changes are saved, and root {} is as it was. Run 'recab combine' again to finish: {err:#}",
                running.booted
            ),
        )
    })?;
    if events {
        crate::stop::done();
    }
    Ok(Combined {
        schema_version: COMBINE_SCHEMA_VERSION,
        into,
        from: running.booted,
        changed: true,
        notes,
    })
}

fn step(events: bool, id: &str, status: &str) {
    if events {
        crate::stop::step(id, status);
    }
}

/// Compare, decide and save. `None`: the booted root has nothing the other
/// lacks. The other root is untouched, but recorded as `combining`.
fn begin(running: &Running, taken: &BTreeMap<String, Slot>, events: bool) -> Result<Option<Saved>> {
    step(events, "check", "running");
    let checked = crate::changes::check(running, false)?;
    let sorted = sort(&checked);
    sorted.require_possible()?;
    if checked.booted_own.is_empty() {
        step(events, "check", "done");
        return Ok(None);
    }
    require_answers(&sorted.plan(taken), taken)?;
    let (programs, files, given_up) = sorted.decide(taken);
    if !programs.is_empty() {
        crate::update::resolve("recipe", "recab combine")?;
    }
    step(events, "check", "done");

    step(events, "save", "running");
    crate::stop::check()?;
    let saved = Saved {
        schema_version: COMBINE_SCHEMA_VERSION,
        id: format!("{}-{}", crate::time::now(), std::process::id()),
        into: running.other(),
        from: running.booted,
        taken: taken.clone(),
        programs,
        files,
        given_up,
        copied: false,
        cleared: false,
        programs_done: false,
    };
    if let Err(err) = save(&dir(running), &checked.other.root, &saved) {
        // Nothing depends on the folder yet.
        let _ = forget(running);
        return Err(err);
    }
    crate::stop::check()?;
    crate::other_record::begin_overwrite(running, crate::other_record::Overwrite::Combine)?;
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
        .filter(|saved| saved.schema_version == COMBINE_SCHEMA_VERSION);
    read.filter(|saved| saved.into == running.other())
        .ok_or_else(|| {
            refuse(format!(
                "'recab combine' did not finish, and its plan '{}' cannot be read. What it saved of root {} is still in that folder: copy what you need from it, then run 'recab copy --discard-changes'.",
                path.display(),
                running.other()
            ))
        })
}

/// The saved plan. `taken` may repeat its answers, or give up a program that
/// cannot be put back by taking the booted root's.
fn resume(running: &Running, taken: &BTreeMap<String, Slot>) -> Result<Saved> {
    let mut saved = load(running)?;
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
                "The last 'recab combine' is not finished, and '--take {slot} {id}' does not fit what it saved. Run 'recab combine' to finish it first."
            )));
        }
        programs.drop.push(name.to_string());
        saved
            .files
            .retain(|file| file.program.as_deref() != Some(name));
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

/// Every step the plan has left, with the other root recorded as
/// `combining`.
fn finish(
    running: &Running,
    lock: crate::target::Lock,
    mut saved: Saved,
    events: bool,
    notes: &mut Vec<String>,
) -> Result<()> {
    let folder = dir(running);
    let point = Path::new(OTHER_MOUNT);
    if !saved.copied {
        let copied = copy_locked(
            running,
            &Guarded::passed(),
            CopyRun {
                quiet: true,
                events,
                combine: true,
                ..CopyRun::default()
            },
        )?;
        notes.extend(copied.notes);
        saved.copied = true;
        store(&folder, &saved)?;
    } else if running.other_mount()?.is_none() {
        let device = crate::other::device(running.record.uuid(saved.into))?;
        let device = crate::luks::open_other(&device, &format!("root {}", saved.into))?;
        crate::other::unlock(&device)?;
        crate::other::mount(&device, point)?;
    }
    crate::stop::check()?;
    let mut lock = Some(lock);
    if !saved.programs_done {
        step(events, "files", "running");
        // Once only: Recipe may have written the program's own since.
        if !saved.cleared {
            clear(point, &saved.given_up)?;
            saved.cleared = true;
            store(&folder, &saved)?;
        }
        place(&folder, point, &saved.files, false)?;
        step(events, "files", "done");
        step(events, "programs", "running");
        if !saved.programs.is_empty() {
            crate::stop::check()?;
            // Recipe takes the lock itself, as for every change.
            drop(lock.take());
            let replayed = replay(&folder, events);
            lock = Some(running.target.lock()?);
            replayed.map_err(|err| not_put_back(&saved, err))?;
            let record = crate::other_record::read(running)?;
            if !matches!(half_written(record.as_ref()), Some(Half::Combine))
                || load(running)?.id != saved.id
            {
                return Err(refuse(format!(
                    "another command wrote root {} meanwhile; look at 'recab status' before you go on",
                    saved.into
                )));
            }
        }
        saved.programs_done = true;
        store(&folder, &saved)?;
        step(events, "programs", "done");
    }
    place(&folder, point, &saved.files, true)?;

    // Short, and what makes the root usable: no stop from here.
    step(events, "boot", "running");
    let uuid = running.record.uuid(saved.into);
    running.esp.copy_slot(saved.from, saved.into, uuid)?;
    running.esp.require_bootable(saved.into)?;
    crate::other_record::record_written(running, Holds::Copy, None)?;
    forget(running)?;
    let _ = crate::changes::check(running, false);
    step(events, "boot", "done");
    drop(lock);
    Ok(())
}

fn not_put_back(saved: &Saved, err: anyhow::Error) -> anyhow::Error {
    if error_class(&err) == Some(ErrorClass::Stopped) {
        return err;
    }
    classified(
        ErrorClass::PartialUpdate,
        format!(
            "Not every program of root {into} could be put back:\n{err:#}\nRoot {into} cannot be started yet; its changes are saved. Run 'recab combine' again to finish, or leave a program out with 'recab combine --take {from} package:NAME'.",
            into = saved.into,
            from = saved.from
        ),
    )
}

/// Run `recipe replay` with the saved receipt and plan. Its own events are
/// about its own steps; what it says in words is passed on.
fn replay(folder: &Path, events: bool) -> Result<()> {
    let program = crate::update::resolve("recipe", "recab combine")?;
    let mut child = Command::new(program)
        .arg("replay")
        .arg("--receipt")
        .arg(folder.join(RECEIPT))
        .arg("--plan")
        .arg(folder.join(RECIPE_PLAN))
        .arg("--machine-events")
        .env_remove(LOCK_FD_ENV)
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
    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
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
/// that another program there owns too stays, for Recipe to decide. Can be
/// done again, until Recipe has written.
fn clear(point: &Path, given_up: &[GivenUp]) -> Result<()> {
    if given_up.is_empty() {
        return Ok(());
    }
    let root = Root::open(point)?;
    let text = crate::receipt::text(point)?.unwrap_or_default();
    let receipt = Receipt::read(Some(&text))?;
    let mut disowned: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for file in given_up {
        let path = Path::new(&file.path);
        if let Some(folder) = &file.folder {
            let mut report = crate::sync::SyncReport::default();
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
/// first, then folders, files and links. `all` includes those of returning
/// programs. Can be done again.
fn place(folder: &Path, point: &Path, files: &[SavedFile], all: bool) -> Result<()> {
    let root = Root::open(point)?;
    let files = || files.iter().filter(|file| all || !file.after_programs);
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
    let mut report = crate::sync::SyncReport::default();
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

impl CombineItem {
    /// One line for a person.
    pub fn line(&self) -> String {
        let fate = match self.fate {
            Fate::Copied => "comes with the copy",
            Fate::PutBack => "is put back",
            Fate::Same => "is in both",
            Fate::Clash => "both roots changed it",
        };
        format!("{} ({fate})", self.change.line())
    }
}

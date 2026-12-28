//! How alike the two roots are. Reads both and changes neither: the booted
//! root as it ships (the bare root, without this computer's settings), the
//! other root where it is mounted ([`crate::OTHER_MOUNT`]), else mounted
//! read-only without replaying its journal, under the run lock. It also
//! lists the settings that hide what the booted root ships.
//!
//! A file that is as the last copy left it has its content hash from that
//! copy's manifest ([`crate::base`]) and is not read again, as in
//! [`crate::changes`]. Damage on the disk itself changes no time, so it can
//! show only in a file that is read: the answer says how many were not
//! ([`NotRead`]), and `--read-all` reads them all.
use anyhow::Result;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use crate::ab::Running;
use crate::inventory::{Inventory, KnownFileHash, Node};
use crate::other::{Mounted, OTHER_MOUNT};
use crate::settings::HiddenSetting;
use crate::target::require_root;
use crate::Slot;

/// The schema of [`Comparison`].
pub const COMPARISON_SCHEMA_VERSION: u32 = 2;

/// Differences listed one by one; the rest is counted in `more`.
const LISTED: usize = 5000;
/// Folders are reported down to this many names below `/`.
const FOLDER_DEPTH: usize = 3;
/// Each root names its own partition in these; they differ by design.
const OWN: &[&[u8]] = crate::immutable::SLOT_FILES;

#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ComparedSystem {
    /// Absent when two trees were compared and not this computer's slots.
    pub slot: Option<Slot>,
    pub device: Option<String>,
    /// Files and links, not folders.
    pub files: u64,
    /// Length of every file, each hard-linked file once.
    pub bytes: u64,
}

#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct Same {
    pub files: u64,
    pub bytes: u64,
}

/// What the last copy's manifest knows of one root, by path.
type Known = HashMap<Vec<u8>, KnownFileHash>;

/// The files whose content was taken from the record of the last copy.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct NotRead {
    /// In both roots together.
    pub files: u64,
    pub bytes: u64,
    /// What that means and how to read them all, for a person or an agent.
    pub note: String,
}

impl NotRead {
    /// The files of each root that `known` spared reading; `None` when every
    /// file was read.
    pub(crate) fn of(roots: [(&Inventory, Option<&Known>); 2]) -> Option<Self> {
        let (mut files, mut bytes) = (0, 0);
        for (inventory, known) in roots {
            let Some(known) = known else { continue };
            for node in &inventory.entries {
                if !OWN.contains(&node.path.as_slice())
                    && known.get(&node.path).is_some_and(|file| file.matches(node))
                {
                    files += 1;
                    bytes += room(node);
                }
            }
        }
        (files > 0).then(|| NotRead {
            files,
            bytes,
            note: format!(
                "{files} files ({bytes} bytes) were not read again: by their times they are as the last copy left them. Damage on the disk does not show in them; 'recab compare --read-all' reads every file."
            ),
        })
    }
}

#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct FolderSize {
    pub path: String,
    pub running_bytes: u64,
    pub other_bytes: u64,
}

#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum DifferenceKind {
    /// Only the booted root has it. A folder stands for all it holds.
    OnlyRunning,
    /// Only the other root has it. A folder stands for all it holds.
    OnlyOther,
    /// Both have it and what it holds differs.
    Content,
    /// Same content; owner, mode, links, attributes or time differ.
    Metadata,
}

#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Difference {
    pub path: String,
    pub change: DifferenceKind,
    pub running_bytes: u64,
    pub other_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Comparison {
    pub schema_version: u32,
    pub running: ComparedSystem,
    pub other: ComparedSystem,
    pub same: Same,
    /// Absent when every file of both roots was read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_read: Option<NotRead>,
    /// Every folder down to [`FOLDER_DEPTH`] with all it holds, on both sides.
    pub folders: Vec<FolderSize>,
    /// Paths that differ by design and are not counted as differences.
    pub own: Vec<String>,
    pub differences: Vec<Difference>,
    /// Differences left out of the list.
    pub more: u64,
    /// Settings in this computer's /etc that hide what the booted root
    /// ships; the way back for each is `recab settings reset <path>`.
    /// Empty for `--roots`, which has no settings.
    pub hidden_settings: Vec<HiddenSetting>,
}

fn shown(path: &[u8]) -> String {
    format!("/{}", String::from_utf8_lossy(path))
}

fn parent(path: &[u8]) -> Option<&[u8]> {
    if path.is_empty() {
        return None;
    }
    Some(match path.iter().rposition(|byte| *byte == b'/') {
        Some(slash) => &path[..slash],
        None => &[],
    })
}

fn depth(path: &[u8]) -> usize {
    if path.is_empty() {
        0
    } else {
        1 + path.iter().filter(|byte| **byte == b'/').count()
    }
}

/// The room a node takes by its length; a further hard link takes none.
fn room(node: &Node) -> u64 {
    if node.kind == "file" && node.hardlink.is_none() {
        node.size
    } else {
        0
    }
}

/// Every folder of one system with the room of all it holds.
fn folder_sizes(inventory: &Inventory) -> BTreeMap<&[u8], u64> {
    let mut sizes = BTreeMap::new();
    for node in &inventory.entries {
        if node.kind == "dir" {
            sizes.entry(node.path.as_slice()).or_insert(0);
        }
        let bytes = room(node);
        let mut above = parent(&node.path);
        while let Some(folder) = above {
            *sizes.entry(folder).or_insert(0) += bytes;
            above = parent(folder);
        }
    }
    sizes
}

fn what(kind: &str) -> &'static str {
    match kind {
        "dir" => "a folder",
        "file" => "a file",
        _ => "a link",
    }
}

/// How two nodes of one kind and one content differ otherwise.
fn metadata_detail(running: &Node, other: &Node) -> Option<String> {
    let mut detail = Vec::new();
    if running.mode != other.mode {
        detail.push(format!("mode {:o} and {:o}", running.mode, other.mode));
    }
    if (running.uid, running.gid) != (other.uid, other.gid) {
        detail.push(format!(
            "owner {}:{} and {}:{}",
            running.uid, running.gid, other.uid, other.gid
        ));
    }
    if running.xattrs != other.xattrs {
        detail.push("extended attributes".into());
    }
    if running.hardlink != other.hardlink {
        detail.push("hard links".into());
    }
    // A folder's time follows from what was added to it or taken out of it,
    // and that is listed by itself.
    if (running.modified, running.modified_ns) != (other.modified, other.modified_ns)
        && running.kind != "dir"
        && !OWN.contains(&running.path.as_slice())
    {
        detail.push("modification time".into());
    }
    (!detail.is_empty()).then(|| detail.join(", "))
}

/// Set two inventories side by side. `running` and `other` arrive without
/// counts; this fills them.
pub(crate) fn set_beside(
    running_inventory: &Inventory,
    other_inventory: &Inventory,
    mut running: ComparedSystem,
    mut other: ComparedSystem,
) -> Comparison {
    let running_folders = folder_sizes(running_inventory);
    let other_folders = folder_sizes(other_inventory);
    let mut paths: BTreeMap<&[u8], (Option<&Node>, Option<&Node>)> = BTreeMap::new();
    for node in &running_inventory.entries {
        paths.entry(node.path.as_slice()).or_default().0 = Some(node);
        if node.kind != "dir" {
            running.files += 1;
            running.bytes += room(node);
        }
    }
    for node in &other_inventory.entries {
        paths.entry(node.path.as_slice()).or_default().1 = Some(node);
        if node.kind != "dir" {
            other.files += 1;
            other.bytes += room(node);
        }
    }
    // The room a difference is about: a folder that stands for all it holds
    // has the room of all of it; a folder whose metadata differs has none.
    let whole = |node: &Node, folders: &BTreeMap<&[u8], u64>, change: DifferenceKind| {
        if node.kind != "dir" {
            room(node)
        } else if change == DifferenceKind::Metadata {
            0
        } else {
            folders.get(node.path.as_slice()).copied().unwrap_or(0)
        }
    };

    let mut same = Same::default();
    let mut own = Vec::new();
    let mut differences = Vec::new();
    let mut more = 0;
    // recab's services, which the last copy may have written only into the
    // other root, and the folders that hold nothing else.
    let nodes = || running_inventory.entries.iter().chain(&other_inventory.entries);
    let mut for_recabs: BTreeSet<&[u8]> = nodes()
        .filter(|node| crate::package::is_recabs(node))
        .flat_map(|node| crate::changes::above(&node.path))
        .collect();
    let others: BTreeSet<&[u8]> = nodes()
        .filter(|node| !crate::package::is_recabs(node) && !for_recabs.contains(node.path.as_slice()))
        .flat_map(|node| crate::changes::above(&node.path))
        .collect();
    for_recabs.retain(|folder| !others.contains(folder));
    // Folders that stand for all they hold: what is under them is not listed.
    let mut whole_folders: BTreeSet<&[u8]> = BTreeSet::new();
    // A parent sorts before what it holds, so it is decided first.
    for (path, pair) in &paths {
        if parent(path).is_some_and(|above| whole_folders.contains(above)) {
            if pair.0.is_some_and(|node| node.kind == "dir")
                || pair.1.is_some_and(|node| node.kind == "dir")
            {
                whole_folders.insert(*path);
            }
            continue;
        }
        if let (Some(node), None) | (None, Some(node)) = *pair {
            if crate::package::is_recabs(node) {
                own.push(shown(path));
                continue;
            }
            if for_recabs.contains(path) {
                continue;
            }
        }
        let difference = match *pair {
            (Some(_), None) => Some((DifferenceKind::OnlyRunning, None)),
            (None, Some(_)) => Some((DifferenceKind::OnlyOther, None)),
            (Some(here), Some(there)) if here.kind != there.kind => Some((
                DifferenceKind::Content,
                Some(format!(
                    "{} in the booted root, {} in the other",
                    what(&here.kind),
                    what(&there.kind)
                )),
            )),
            (Some(here), Some(there)) => {
                if OWN.contains(path)
                    && here.normalized.is_some()
                    && here.normalized == there.normalized
                {
                    own.push(shown(path));
                    None
                } else if here.content != there.content || here.link != there.link {
                    Some((DifferenceKind::Content, None))
                } else {
                    metadata_detail(here, there)
                        .map(|detail| (DifferenceKind::Metadata, Some(detail)))
                }
            }
            (None, None) => None,
        };
        let Some((change, detail)) = difference else {
            if let (Some(here), Some(_)) = *pair {
                if here.kind != "dir" {
                    same.files += 1;
                    same.bytes += room(here);
                }
            }
            continue;
        };
        if change != DifferenceKind::Metadata
            && (pair.0.is_some_and(|node| node.kind == "dir")
                || pair.1.is_some_and(|node| node.kind == "dir"))
            && pair.0.map(|node| node.kind.as_str()) != pair.1.map(|node| node.kind.as_str())
        {
            whole_folders.insert(*path);
        }
        if differences.len() == LISTED {
            more += 1;
            continue;
        }
        differences.push(Difference {
            path: shown(path),
            change,
            running_bytes: pair
                .0
                .map_or(0, |node| whole(node, &running_folders, change)),
            other_bytes: pair.1.map_or(0, |node| whole(node, &other_folders, change)),
            detail,
        });
    }

    let mut folders: BTreeMap<&[u8], (u64, u64)> = BTreeMap::new();
    for (path, bytes) in &running_folders {
        if depth(path) <= FOLDER_DEPTH {
            folders.entry(*path).or_default().0 = *bytes;
        }
    }
    for (path, bytes) in &other_folders {
        if depth(path) <= FOLDER_DEPTH {
            folders.entry(*path).or_default().1 = *bytes;
        }
    }
    Comparison {
        schema_version: COMPARISON_SCHEMA_VERSION,
        running,
        other,
        same,
        not_read: None,
        folders: folders
            .into_iter()
            .map(|(path, (running_bytes, other_bytes))| FolderSize {
                path: shown(path),
                running_bytes,
                other_bytes,
            })
            .collect(),
        own,
        differences,
        more,
        hidden_settings: Vec::new(),
    }
}

/// Read the booted root and the other root and set them side by side.
/// With `read_all` every file is read, also one that is as the last copy left
/// it. With `events`, each step is reported on stderr as it starts and ends.
pub fn compare(events: bool, read_all: bool) -> Result<Comparison> {
    require_root("compare")?;
    let running = Running::read()?;
    let _lock = running.target.lock()?;
    // Before any private mount namespace, so a bind recab makes stays.
    let source = running.bare_root()?;
    let side = |slot: Slot| -> Result<ComparedSystem> {
        Ok(ComparedSystem {
            slot: Some(slot),
            device: target_root::device_with_tag("PARTUUID", running.record.uuid(slot))?
                .map(|device| device.display().to_string()),
            files: 0,
            bytes: 0,
        })
    };
    let booted = side(running.booted)?;
    let other = side(running.other())?;
    if events {
        crate::stop::plan(&[
            ("running", "Read the booted root"),
            ("other", "Read the other root"),
            ("compare", "Compare them"),
        ]);
    }
    let step = |id: &str, status: &str| {
        if events {
            crate::stop::step(id, status);
        }
    };

    // The other root where it is mounted, else mounted read-only for this run.
    let (point, _mounted) = match running.other_mount()? {
        Some(point) => (point, None),
        None => {
            crate::filesystem::private_mounts()?;
            let device = crate::other::device(running.record.uuid(running.other()))?;
            let device = crate::luks::open_other(&device, &format!("root {}", running.other()))?;
            let point = Path::new(OTHER_MOUNT).with_file_name("compare");
            let mounted = Mounted::new(&device, &point, "ro,noload,nosuid,nodev,noexec")?;
            (point, Some(mounted))
        }
    };
    let boundaries = crate::booted::boundaries(Some(&point))?;
    // Without a base that can be read, every file is.
    let last_copy = (!read_all)
        .then(|| {
            let base = crate::base::read(&running).ok()??;
            let manifest = crate::base::manifest(&running.target.state_dir, &base).ok()??;
            Some((base, manifest))
        })
        .flatten();
    let known = |slot: Slot| {
        last_copy
            .as_ref()
            .and_then(|(base, manifest)| manifest.known(base, slot))
    };
    let (running_known, other_known) = (known(running.booted), known(running.other()));

    step("running", "running");
    let running_inventory =
        Inventory::capture_with_known(&source, &boundaries, running_known.as_ref())?;
    crate::stop::check()?;
    step("running", "done");

    step("other", "running");
    let other_inventory = Inventory::capture_with_known(&point, &boundaries, other_known.as_ref())?;
    crate::stop::check()?;
    step("other", "done");

    step("compare", "running");
    let mut comparison = set_beside(&running_inventory, &other_inventory, booted, other);
    comparison.not_read = NotRead::of([
        (&running_inventory, running_known.as_ref()),
        (&other_inventory, other_known.as_ref()),
    ]);
    comparison.hidden_settings = crate::settings::hidden(&running.target, &source.join("etc"))?;
    crate::stop::check()?;
    step("compare", "done");
    if events {
        crate::stop::done();
    }
    Ok(comparison)
}

/// The same for two system trees that are mounted already, for an installer
/// or a check: `running` is taken as the booted root. Reads every file, takes
/// no lock and mounts nothing.
pub fn compare_roots(running: &Path, other: &Path) -> Result<Comparison> {
    let side = || ComparedSystem {
        slot: None,
        device: None,
        files: 0,
        bytes: 0,
    };
    let boundaries = crate::filesystem::boundaries(&[running, other])?;
    Ok(set_beside(
        &Inventory::capture(running, &boundaries)?,
        &Inventory::capture(other, &boundaries)?,
        side(),
        side(),
    ))
}

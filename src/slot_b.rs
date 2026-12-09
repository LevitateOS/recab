//! Is the partition given as root B root B of this install? `recab init
//! --mode ab` asks before it saves its record or writes anything, and it
//! only reads.
//!
//! Structure (recpart's shared check, which `recsetup plan` also runs): on
//! root A's disk, GPT type Linux filesystem, root A's size. Content, one of:
//! the record on `/var` already names it (a retried init); no signature at
//! all; an ext4 whose top level holds only an empty `lost+found` (the one
//! recpart made); an ext4 whose slot marker names slot B with root A as its
//! other root (an earlier copy of this install). Anything else is refused,
//! naming what is there and the partitions on root A's disk that would fit.
//!
//! `--slot-b-erase <PARTUUID>` (exactly root B's PARTUUID) skips both parts.

use anyhow::Result;
use std::path::Path;

use crate::error::refuse;
use crate::filesystem::Root;
use crate::other::Mounted;

/// Why root B was accepted; it decides whether a failed mount may create a
/// filesystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The record on `/var` already names it: an init that is retried.
    Retried,
    /// No signature at all: a filesystem is created.
    Blank,
    /// The empty ext4 recpart made.
    EmptyExt4,
    /// An earlier copy of this same install.
    EarlierCopy,
    /// `--slot-b-erase` named it: it may be reformatted.
    Erase,
}

impl Verdict {
    /// A failed read-write mount may create a new filesystem.
    pub fn may_create_filesystem(self) -> bool {
        matches!(self, Verdict::Blank | Verdict::EmptyExt4 | Verdict::Erase)
    }
}

/// Check `b` as root B next to root A at `a` (whose PARTUUID is `a_uuid`;
/// `b_uuid` is root B's). `recorded`: the record on `/var` already names
/// these roots. `erase`: the override's PARTUUID. `fs`: the filesystem
/// device to read for the content check (the open mapping of an encrypted
/// root B, else `b` itself).
pub(crate) fn check(
    a: &Path,
    b: &Path,
    fs: &Path,
    a_uuid: &str,
    b_uuid: &str,
    recorded: bool,
    erase: Option<&str>,
) -> Result<Verdict> {
    if let Some(given) = erase {
        let given = given.trim().to_ascii_lowercase();
        if given != b_uuid {
            return Err(refuse(format!(
                "{} {given} does not name root B: '{}' has PARTUUID {b_uuid}. Pass exactly that PARTUUID to erase it",
                recpart::slot::ERASE_FLAG,
                b.display()
            )));
        }
        eprintln!(
            "recab: {} {b_uuid} given: '{}' is used as root B whatever it holds",
            recpart::slot::ERASE_FLAG,
            b.display()
        );
        return Ok(Verdict::Erase);
    }
    if recorded {
        return Ok(Verdict::Retried);
    }
    let structure = recpart::slot::slot_b_structure(a, b);
    let mut reasons = structure.problems.clone();
    let facts = &structure.slot_b;
    // An encrypted root B holds a LUKS container on the partition; its
    // content is the filesystem inside the open mapping.
    let encrypted = facts.filesystem.as_deref() == Some("crypto_LUKS");
    let content_fs = if encrypted {
        match target_root::blkid_tag(fs, "TYPE").ok().flatten().as_deref() {
            Some("ext4") => Some("ext4"),
            Some(_) => {
                reasons.push("its open LUKS container holds no ext4 filesystem".into());
                None
            }
            None => {
                reasons.push("its open LUKS container holds no filesystem".into());
                None
            }
        }
    } else {
        facts.filesystem.as_deref()
    };
    let verdict = if !facts.probed {
        reasons.push("blkid could not read it, so what it holds is unknown".into());
        None
    } else {
        match content_fs {
            None if encrypted => None,
            None => Some(Verdict::Blank),
            Some("ext4") => match ext4_content(fs, a_uuid)? {
                Ok(verdict) => Some(verdict),
                Err(why) => {
                    reasons.push(why);
                    None
                }
            },
            Some(_) => None,
        }
    };
    match verdict {
        Some(verdict) if reasons.is_empty() => Ok(verdict),
        _ => Err(refuse(recpart::slot::refusal_text(&structure, &reasons))),
    }
}

/// What an ext4 root B holds: accepted when empty (only an empty
/// `lost+found`) or an earlier copy of this install; otherwise the reason.
fn ext4_content(b: &Path, a_uuid: &str) -> Result<std::result::Result<Verdict, String>> {
    let point = Path::new(crate::other::OTHER_MOUNT).with_file_name("check-b");
    let mounted = match Mounted::new(b, &point, "ro,nosuid,nodev,noexec,noload") {
        Ok(mounted) => mounted,
        Err(err) => return Ok(Err(format!("its ext4 filesystem does not mount ({err:#})"))),
    };
    let root = Root::open(&mounted.point)?;
    let names = root.names(Path::new(""))?;
    let only_lost_found = names.iter().all(|n| n.to_str() == Some("lost+found"))
        && (names.is_empty() || root.names(Path::new("lost+found"))?.is_empty());
    if only_lost_found {
        return Ok(Ok(Verdict::EmptyExt4));
    }
    let marker = root.optional_text(Path::new(recinit::installed::IMMUTABLE_CONFIG))?;
    if let Some(text) = marker {
        let fields: Vec<&str> = text.split_whitespace().collect();
        if let [slot, _, other] = fields.as_slice() {
            let other = other.trim_start_matches("PARTUUID=").to_ascii_lowercase();
            if *slot == "B" && other == a_uuid {
                return Ok(Ok(Verdict::EarlierCopy));
            }
        }
        return Ok(Err(format!(
            "it holds a root of another A/B install (its slot marker says '{}')",
            text.trim()
        )));
    }
    Ok(Err(format!(
        "its ext4 filesystem holds files ({} at the top level), and no slot marker of this install",
        names.len()
    )))
}

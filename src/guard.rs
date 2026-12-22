//! What keeps a change someone made from being lost: `copy` and `update`
//! overwrite the other root, and `boot-other` starts a system without the
//! booted root's changes. Each looks first and refuses with the ways on.

use anyhow::Result;
use std::collections::BTreeSet;
use std::path::Path;

use crate::ab::Running;
use crate::changes::{list, ChangeAction, Checked, Half, Relation};
use crate::error::{error_class, refuse, ErrorClass};
use crate::other_record::Holds;
use crate::receipt::RELEASE;

/// Changes a refusal names.
const NAMED: usize = 12;
/// Recipe's list of the changes it made in the other root, which it writes
/// again after an update.
const RECIPE_RECORD: &str = "var/lib/recipe/other-root.json";

/// Proof that the guard ran (or was overridden) under the lock before
/// anything was planned, removed or recreated.
pub(crate) struct Guarded {
    /// The other root holds the previous system: after the overwrite there
    /// is none to start.
    pub previous: bool,
}

impl Guarded {
    /// For a run that keeps what the other root has of its own, or says
    /// itself that the previous system goes.
    pub fn passed() -> Self {
        Guarded { previous: false }
    }
}

/// Both roots compared, or a refusal for `command` when the other root
/// cannot be read: then what it has cannot be ruled out.
fn look(running: &Running, command: &str) -> Result<Checked> {
    crate::changes::check(running, false).map_err(|err| {
        if error_class(&err) == Some(ErrorClass::Stopped) {
            return err;
        }
        refuse(format!(
            "What root {} has of its own could not be read, so it was left as it is ({err:#}). If nothing in it matters, '{command} --discard-changes' overwrites it.",
            running.other()
        ))
    })
}

/// The guard of `copy`, with the lock held: refuse when the other root has
/// changes the booted root lacks, or that cannot be ruled out.
/// `discard_changes` overrides.
pub(crate) fn copy(running: &Running, discard_changes: bool) -> Result<Guarded> {
    let record = crate::other_record::read(running)?;
    let guarded = Guarded {
        previous: record
            .as_ref()
            .is_some_and(|r| r.holds == Some(Holds::Previous)),
    };
    let half = crate::changes::half_written(record.as_ref());
    if discard_changes || matches!(half, Some(Half::Copy)) {
        return Ok(guarded);
    }
    let (booted, other) = (running.booted, running.other());
    if let Some(half) = half {
        return Err(refuse(format!(
            "{} 'recab copy --discard-changes' drops what root {other} has of its own.",
            half.text(other)
        )));
    }
    let checked = look(running, "recab copy")?;
    let changes = checked.changes();
    match checked.relation() {
        Relation::Same | Relation::Behind => Ok(guarded),
        Relation::Unknown => Err(refuse(format!(
            "Roots {booted} and {other} differ, and recab has no record of the last copy, so it cannot tell whether root {other} has changes that root {booted} lacks:{}\n'recab compare' lists every difference. If nothing in root {other} matters, 'recab copy --discard-changes' overwrites it.",
            list(&changes, NAMED)
        ))),
        Relation::Ahead | Relation::Both => {
            let own: Vec<_> = changes.into_iter().filter(|c| c.root == other).collect();
            // `combine` cannot put a release back.
            let release = checked.other_own.packages.iter().any(|p| p.name == RELEASE);
            let keep = match (release, checked.relation()) {
                (true, Relation::Both) => format!(
                    "'recab boot-other --older' starts root {other} with them; 'recab combine' there brings both together."
                ),
                (true, _) => format!("'recab boot-other' starts root {other} with them."),
                (false, _) => format!(
                    "'recab combine' keeps them together with the changes of root {booted}, and 'recab boot-other' starts root {other} with them."
                ),
            };
            Err(refuse(format!(
                "Root {other} has changes that root {booted} does not have, and a copy would remove them:{}\n{keep} 'recab copy --discard-changes' drops them.",
                list(&own, NAMED)
            )))
        }
    }
}

/// The guard of `update`, with the lock held: refuse when the other root was
/// changed by hand, or holds a program change nothing would write again. A
/// release that waits there is replaced, and Recipe writes its own changes
/// again after the update. `discard_changes` overrides.
pub(crate) fn update(running: &Running, discard_changes: bool) -> Result<()> {
    let record = crate::other_record::read(running)?;
    let half = crate::changes::half_written(record.as_ref());
    if discard_changes || matches!(half, Some(Half::Copy)) {
        return Ok(());
    }
    let (booted, other) = (running.booted, running.other());
    if let Some(half) = half {
        return Err(refuse(format!(
            "{} 'recab update --discard-changes' drops what root {other} has of its own.",
            half.text(other)
        )));
    }
    let checked = look(running, "recab update")?;
    let mut lost: Vec<_> = checked
        .changes()
        .into_iter()
        .filter(|change| change.root == other && change.by_hand)
        .collect();
    if checked.based {
        let again = written_again(running);
        let own = &checked.other_own.packages;
        let release = own.iter().any(|package| package.name == RELEASE);
        lost.extend(
            own.iter()
                .filter(|package| {
                    let of_release = package.name == RELEASE
                        || package.action() == ChangeAction::Removed
                        || package.to.as_ref().is_some_and(|to| to.of_release());
                    !(release && of_release || again.contains(&package.name))
                })
                .map(|package| package.change(other, 1)),
        );
    } else if let Some(record) = record.filter(|record| !record.changed_by_hand) {
        // Without a base a difference has no owner. The root as recab or
        // Recipe last recorded it holds nothing made by hand.
        let unchanged = match &record.fingerprint {
            Some(recorded) => &crate::other_record::fingerprint(&checked.other.root)? == recorded,
            None => record.holds == Some(Holds::Previous),
        };
        if unchanged {
            lost.clear();
        }
    }
    if lost.is_empty() {
        return Ok(());
    }
    Err(refuse(format!(
        "Root {other} has changes that root {booted} does not have, and an update would remove them:{}\n'recab combine' keeps them together with the changes of root {booted}, and 'recab update --discard-changes' drops them.",
        list(&lost, NAMED)
    )))
}

/// The packages whose change Recipe writes into the other root again.
fn written_again(running: &Running) -> BTreeSet<String> {
    let path = running.target.root.join(RECIPE_RECORD);
    let record: Option<serde_json::Value> = crate::proven::read_json(Path::new(&path));
    record
        .iter()
        .flat_map(|record| record["changes"].as_array().into_iter().flatten())
        .filter_map(|change| change["package"].as_str().map(str::to_string))
        .collect()
}

/// The guard of `boot-other`, with the lock held: refuse when the other root
/// lacks changes of the booted one. When the booted root is not the default,
/// going back is what the other root is for, so that is a note.
pub(crate) fn boot_other(running: &Running) -> Result<Vec<String>> {
    let (booted, other) = (running.booted, running.other());
    if running.esp.default_slot()? != Some(booted) {
        let record = crate::other_record::read(running)?;
        let quick = crate::changes::quick(running, record.as_ref())?;
        let missing: Vec<_> = quick
            .changes
            .into_iter()
            .filter(|c| c.root == booted)
            .collect();
        return Ok(match missing.is_empty() {
            true => Vec::new(),
            false => vec![format!(
                "Root {other} does not have these changes of root {booted}:{}",
                list(&missing, NAMED)
            )],
        });
    }
    let answer = match crate::changes::still_known(running)? {
        Some(answer) => answer,
        None => crate::changes::check(running, false)
            .map_err(|err| {
                if error_class(&err) == Some(ErrorClass::Stopped) {
                    return err;
                }
                refuse(format!(
                    "Root {other} could not be compared with root {booted} ({err:#}). 'recab boot-other --older' starts it all the same."
                ))
            })?
            .answer(),
    };
    let missing: Vec<_> = answer
        .changes
        .into_iter()
        .filter(|change| change.root == booted)
        .collect();
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    Err(refuse(format!(
        "Root {other} is older: it does not have these changes of root {booted}:{}\n'recab copy' makes root {other} the same as root {booted}, 'recab combine' does that and keeps what only root {other} has, and 'recab boot-other --older' starts it as it is.",
        list(&missing, NAMED)
    )))
}

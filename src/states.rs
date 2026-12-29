//! The one state of the booted root and the one state of the other root, for
//! every front end (`recab status --json`: `booted_state`, `other_state`).
//! `docs/states.md` has the two tables: the first row that fits wins, and the
//! two functions here are those rows in that order. Nothing is saved: a state
//! is worked out from the facts of the same `status`.

use serde::Serialize;

use crate::changes::Relation;
use crate::other_record::{OtherWrite, WriteKind};
use crate::proven::DidNotStart;

/// The root in use. It is locked in every state.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BootedState {
    /// It did not finish starting, and the computer is going back.
    Restarting,
    /// Startup is not finished, and it is not the boot default yet.
    Starting,
    /// It started, but something failed that did start on the other root.
    HeldBack,
    /// It runs, and is not the boot default.
    NotKept,
    /// This account cannot read what the boot default is.
    Unknown,
    /// It runs, and is the boot default.
    Kept,
}

/// The other root. Whether it is mounted (`other_mount`) stands beside it.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OtherState {
    /// A copy, an update or a Recipe change is writing into it now.
    BeingWritten,
    /// A copy or update did not finish. With `other_write.running` null it
    /// may also still be going on.
    CopyCutOff,
    /// A Recipe change did not finish. With `other_write.running` null it may
    /// also still be going on.
    ChangeCutOff,
    /// Its boot files are missing.
    CannotStart,
    /// Its checks found a problem (`other_problems`).
    ShouldNotStart,
    /// It was tried, did not start well, and was not changed since
    /// (`other_did_not_start`).
    DidNotStart,
    /// What each root has cannot be told (`relation_note`).
    NotComparable,
    /// Each root has changes the other lacks.
    BothChanged,
    /// Only the other root has changes.
    Ahead,
    /// Only the booted root has changes.
    Behind,
    /// The same programs, and nobody looked for changes made by hand.
    SameNotChecked,
    /// Nothing differs, and that was checked.
    Same,
}

/// How far this boot's startup is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Startup {
    Restarting,
    Starting,
    HeldBack,
    /// It ended another way, or nobody reported it.
    Other,
}

impl Startup {
    /// From the verdict in `/run/recab/started.json`.
    pub fn of(verdict: &str) -> Self {
        match verdict {
            "restarting" => Startup::Restarting,
            "starting" => Startup::Starting,
            "held_back" => Startup::HeldBack,
            _ => Startup::Other,
        }
    }
}

/// What the state of the booted root follows from.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BootedFacts {
    pub startup: Startup,
    /// It is the boot default; `None` when this account cannot tell.
    pub is_default: Option<bool>,
}

/// What the state of the other root follows from.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OtherFacts<'a> {
    pub write: Option<&'a OtherWrite>,
    pub bootable: Option<bool>,
    pub healthy: Option<bool>,
    pub did_not_start: Option<&'a DidNotStart>,
    pub relation: Relation,
    pub by_hand_checked: bool,
}

pub(crate) fn booted(facts: BootedFacts) -> BootedState {
    // For the default nothing of its startup decides what starts next: every
    // ordinary start, and one that was kept while it was still starting.
    if facts.is_default == Some(true) {
        return BootedState::Kept;
    }
    match (facts.startup, facts.is_default) {
        (Startup::Restarting, _) => BootedState::Restarting,
        (Startup::Starting, _) => BootedState::Starting,
        (Startup::HeldBack, _) => BootedState::HeldBack,
        (Startup::Other, Some(_)) => BootedState::NotKept,
        (Startup::Other, None) => BootedState::Unknown,
    }
}

pub(crate) fn other(facts: OtherFacts) -> OtherState {
    if let Some(write) = facts.write {
        return match (write.running, write.what) {
            (Some(true), _) => OtherState::BeingWritten,
            (Some(false) | None, WriteKind::Copy | WriteKind::Update) => OtherState::CopyCutOff,
            (Some(false) | None, WriteKind::Recipe) => OtherState::ChangeCutOff,
        };
    }
    if facts.bootable == Some(false) {
        return OtherState::CannotStart;
    }
    if facts.healthy == Some(false) {
        return OtherState::ShouldNotStart;
    }
    if facts.did_not_start.is_some_and(|tried| !tried.changed_since) {
        return OtherState::DidNotStart;
    }
    match (facts.relation, facts.by_hand_checked) {
        (Relation::Unknown, _) => OtherState::NotComparable,
        (Relation::Both, _) => OtherState::BothChanged,
        (Relation::Ahead, _) => OtherState::Ahead,
        (Relation::Behind, _) => OtherState::Behind,
        (Relation::Same, false) => OtherState::SameNotChecked,
        (Relation::Same, true) => OtherState::Same,
    }
}

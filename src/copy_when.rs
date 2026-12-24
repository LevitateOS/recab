//! When the other root is made a copy again without being asked: right
//! before the next change (`before-change`), so the older system stays as
//! long as possible, or some days after it fell behind (`days`).

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::ab::{changed_meanwhile, copy_recorded, CopyRun, Fresh, Running};
use crate::changes::{Half, Quick, Relation};
use crate::error::{error_class, refuse, ErrorClass};
use crate::other_record::{Holds, Record};
use crate::target::require_root;

/// The setting's file, in recab's folder on the shared `/var`.
const SETTING: &str = "copy-when.json";
const MAX_DAYS: u32 = 365;

#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CopyMode {
    /// Right before the next change of a program goes into the other root.
    #[default]
    BeforeChange,
    /// `days` days after the other root fell behind.
    Days,
}

/// `recab copy-when --json`, and `copy_when` in `recab status`.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Default, Serialize)]
pub struct CopyWhen {
    pub mode: CopyMode,
    pub days: Option<u32>,
    /// When the next copy is due (RFC 3339): with `days`, while the other
    /// root is behind.
    pub due: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Setting {
    mode: CopyMode,
    days: Option<u32>,
}

fn setting(running: &Running) -> Setting {
    crate::proven::read_json(&running.target.state_dir.join(SETTING)).unwrap_or_default()
}

/// The setting and, in mode `days` with the other root behind, when the copy
/// is due: that many days after the other root became the previous system,
/// else after the last copy.
pub(crate) fn when(
    running: &Running,
    record: Option<&Record>,
    relation: Relation,
) -> Result<CopyWhen> {
    let Setting { mode, days } = setting(running);
    let mut when = CopyWhen {
        mode,
        days: days.filter(|_| mode == CopyMode::Days),
        due: None,
    };
    if relation == Relation::Behind {
        let since = match record.filter(|record| record.holds == Some(Holds::Previous)) {
            Some(record) => Some(record.written.clone()),
            None => crate::base::read(running)?.map(|base| base.time),
        };
        let since = since.and_then(|time| crate::time::parse(&time));
        when.due = when.days.zip(since).map(|(days, since)| {
            let due = since.max(0) as u64 + u64::from(days) * 86_400;
            crate::time::rfc3339(std::time::UNIX_EPOCH + std::time::Duration::from_secs(due))
        });
    }
    Ok(when)
}

/// `recab copy-when`: print the setting, or change it first.
pub fn copy_when(new: Option<(CopyMode, Option<u32>)>) -> Result<CopyWhen> {
    if new.is_some() {
        require_root("copy-when")?;
    }
    let running = Running::read()?;
    if let Some((mode, days)) = new {
        if days.is_some_and(|days| !(1..=MAX_DAYS).contains(&days)) {
            return Err(refuse(format!(
                "'recab copy-when days' takes 1 to {MAX_DAYS} days"
            )));
        }
        let _lock = running.target.lock()?;
        let path = running.target.state_dir.join(SETTING);
        crate::proven::write_json(&path, &Setting { mode, days })?;
    }
    let record = crate::other_record::read(&running)?;
    let quick = crate::changes::quick(&running, record.as_ref())?;
    when(&running, record.as_ref(), quick.relation)
}

/// `recab other-prepare --json` and `recab copy --if-due --json`.
#[cfg_attr(feature = "contracts", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct Prepared {
    pub schema_version: u32,
    /// The other root is a fresh copy of the booted one now.
    pub copied: bool,
    pub relation: Relation,
    /// What a person should know, if anything.
    pub note: Option<String>,
}

impl Prepared {
    fn nothing(relation: Relation, note: Option<String>) -> Self {
        Prepared {
            schema_version: 1,
            copied: false,
            relation,
            note,
        }
    }
}

/// The relation with hand changes included. Always from a full check: nobody
/// tells recab of a file changed by hand since the last one.
fn relation(running: &Running) -> Result<Relation> {
    Ok(crate::changes::check(running, false)?.relation())
}

/// Copy because the other root is only behind, and say what that ends.
fn copy_behind(running: &Running, record: Option<&Record>) -> Result<Prepared> {
    let (booted, other) = (running.booted, running.other());
    let run = CopyRun {
        quiet: true,
        ..CopyRun::default()
    };
    let (_, fresh) = copy_recorded(running, &crate::guard::Guarded::passed(), run)?;
    let mut note = if record.is_some_and(|record| record.overwriting.is_some()) {
        format!("The last copy to root {other} did not finish, so it was made again.")
    } else {
        format!(
            "Root {other} was behind root {booted}, so it was made a copy of it first. The older system it held is gone."
        )
    };
    let mut relation = Relation::Same;
    if matches!(fresh, Fresh::Changed) {
        relation = Relation::Ahead;
        note.push_str(&format!(" But {}.", changed_meanwhile(other)));
    }
    Ok(Prepared {
        schema_version: 1,
        copied: true,
        relation,
        note: Some(note),
    })
}

/// `recab other-prepare`: Recipe runs it, with recab's lock, before it reads
/// the other root for a change. When that root is only behind and the
/// setting says so, make it a copy of the booted root. Everything else is
/// told and left as it is; only a root whose content the next copy or
/// combine replaces refuses, because the change would be lost with it.
pub fn other_prepare() -> Result<Prepared> {
    require_root("other-prepare")?;
    let running = Running::read()?;
    let _lock = running.target.lock()?;
    let record = crate::other_record::read(&running)?;
    let (booted, other) = (running.booted, running.other());
    let default = running.esp.default_slot()? == Some(booted);
    let mode = setting(&running).mode;
    let half = crate::changes::half_written(record.as_ref());
    match &half {
        Some(half @ Half::Combine) => return Err(refuse(half.text(other))),
        Some(half @ Half::Copy) if mode == CopyMode::Days || !default => {
            return Err(refuse(half.text(other)))
        }
        // Recipe finishes its own change first.
        Some(Half::Recipe(_)) => return Ok(Prepared::nothing(Relation::Unknown, None)),
        _ => {}
    }
    match crate::changes::settle(&running) {
        Err(err) if error_class(&err) == Some(ErrorClass::Stopped) => return Err(err),
        Err(err) => crate::stop::emit(&format!("recab: warning: {err:#}")),
        Ok(()) => {}
    }
    let quick = crate::changes::quick(&running, record.as_ref())?;
    if !default {
        return Ok(Prepared::nothing(quick.relation, None));
    }
    let apart = |quick: Quick, relation: Relation| -> Prepared {
        let note = match relation {
            Relation::Both => Some(format!(
                "Roots {booted} and {other} each have changes the other lacks. This change goes into root {other} as it is; 'recab combine' brings all of them together."
            )),
            Relation::Unknown => Some(quick.note.unwrap_or_else(|| {
                format!("recab cannot tell whether root {other} has everything root {booted} has. This change goes into root {other} as it is; 'recab changes' says more.")
            })),
            Relation::Behind => Some(format!(
                "Root {other} is behind root {booted}, and recab is set to wait some days before it copies. This change goes into the older root {other}; 'recab copy' first would bring it up to date."
            )),
            Relation::Same | Relation::Ahead => None,
        };
        Prepared::nothing(relation, note)
    };
    // A program or release of its own settles it. A file changed by hand does
    // not: that may be undone by now.
    if mode == CopyMode::Days || quick.programs_of(other) {
        let relation = quick.relation;
        return Ok(apart(quick, relation));
    }
    if half.is_some() {
        // A half-written copy: finish it.
        return copy_behind(&running, record.as_ref());
    }
    let relation = match relation(&running) {
        Ok(relation) => relation,
        Err(err) if error_class(&err) == Some(ErrorClass::Stopped) => return Err(err),
        Err(err) => {
            return Ok(Prepared::nothing(
                Relation::Unknown,
                Some(format!(
                    "Root {other} could not be compared with root {booted}: {err:#}"
                )),
            ))
        }
    };
    match relation {
        Relation::Behind => copy_behind(&running, record.as_ref()),
        relation => Ok(apart(quick, relation)),
    }
}

/// `recab copy --if-due`: the copy of mode `days`, when its time has come.
/// recab's services run it once a day; `recab started` does after a good
/// start.
pub fn copy_if_due() -> Result<Prepared> {
    require_root("copy")?;
    let running = Running::read()?;
    let _lock = running.target.lock()?;
    let record = crate::other_record::read(&running)?;
    let quick = crate::changes::quick(&running, record.as_ref())?;
    // Unless something settles it, both roots are read once the time came:
    // files changed by hand may be all that differs, or be undone by now.
    let settled = quick.by_hand_checked || quick.programs_of(running.other());
    let assumed = match settled {
        true => quick.relation,
        false => Relation::Behind,
    };
    let due = when(&running, record.as_ref(), assumed)?.due;
    let passed =
        due.is_some_and(|due| crate::time::parse(&due) <= crate::time::parse(&crate::time::now()));
    // One that was cut off is finished: until then nothing starts that root.
    let half = setting(&running).mode == CopyMode::Days
        && matches!(
            crate::changes::half_written(record.as_ref()),
            Some(Half::Copy)
        );
    if !(passed || half) || running.esp.default_slot()? != Some(running.booted) {
        return Ok(Prepared::nothing(quick.relation, None));
    }
    if half {
        return copy_behind(&running, record.as_ref());
    }
    match relation(&running)? {
        Relation::Behind => copy_behind(&running, record.as_ref()),
        relation => Ok(Prepared::nothing(relation, None)),
    }
}

/// Give way to everything else on this computer from now on.
pub(crate) fn step_back() {
    const IOPRIO_WHO_PROCESS: libc::c_int = 1;
    const IOPRIO_IDLE: libc::c_int = 3 << 13;
    // SAFETY: both set a number of the calling thread; threads it starts
    // later have it too. Refused, the work is only less polite.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 19);
        libc::syscall(libc::SYS_ioprio_set, IOPRIO_WHO_PROCESS, 0, IOPRIO_IDLE);
    }
}

/// After [`crate::started`], when the `recab-started` service runs it: do the
/// daily job's work here for as long as the machine runs, when the booted root
/// lacks that job. An update by an older recab leaves such a root, which is
/// locked; the next copy or update of the other root brings the files. Returns
/// at once otherwise, and when the service is stopped.
pub fn copy_daily() -> Result<()> {
    const DAY: std::time::Duration = std::time::Duration::from_secs(86_400);
    // The service of systemd is a child of process 1; OpenRC's script says
    // its name. By hand `recab started` ends when it is done.
    // SAFETY: getppid cannot fail.
    let service = unsafe { libc::getppid() } == 1
        || std::env::var_os("RC_SVCNAME").is_some_and(|name| name == "recab-started");
    let running = Running::read()?;
    if !service || crate::package::has_daily_job(&running.bare_root()?, running.target.init()?)? {
        return Ok(());
    }
    crate::stop::arm_signals();
    step_back();
    let mut last = std::time::SystemTime::now();
    while !crate::stop::is_stopped() {
        // Ends early on a signal. Short, because a computer that sleeps does
        // not count that time, and for a signal right before it.
        // SAFETY: sleep has no memory arguments.
        unsafe { libc::sleep(60) };
        let passed = last.elapsed().map_or(true, |passed| passed >= DAY);
        if !passed || crate::stop::is_stopped() || setting(&running).mode != CopyMode::Days {
            continue;
        }
        last = std::time::SystemTime::now();
        match copy_if_due() {
            Ok(done) => done
                .note
                .iter()
                .for_each(|note| crate::stop::emit(&format!("recab: {note}"))),
            Err(err) => crate::stop::emit(&format!("recab: warning: {err:#}")),
        }
    }
    Ok(())
}

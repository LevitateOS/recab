//! The `--stop-on-stdin-close` contract: how a front end stops a change it
//! started through the root helper, which cannot signal it once the helper
//! has run the command as root.
//!
//! With the flag, one thread blocks in reading the standard input (bytes
//! read are reserved and carry no meaning); end of input or a read error
//! sets the stop latch, as do SIGINT and SIGTERM while the flag is armed. A
//! failed write to the front end's streams sets the latch too: the front end
//! is gone, so the change stops instead of running unseen. Writes through
//! this module never panic; they ignore errors and set the latch instead.
//!
//! The command checks the latch at its next safe point and fails with the
//! [`ErrorClass::Stopped`] class (exit 23), after its cleanup (unmounts, the
//! lock released by dropping, its own children signalled). Short parts that
//! must finish once begun hold no check, so a stop asked there takes effect
//! after them. A command that another program stops with a signal arms only
//! that ([`arm_signals`]). Without either the latch stays unset and every
//! check passes.
//!
//! The steps and progress a long run tells its front end are written here too.

use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::error::{ErrorClass, classified, error_class};

/// What a stopped command fails with.
pub(crate) const MESSAGE: &str = "stopped: what started it asked it to stop";

static STOPPED: AtomicBool = AtomicBool::new(false);
static ARMED: AtomicBool = AtomicBool::new(false);
/// The pid of the child running now, if any (`update`'s fetch and apply
/// children): whoever sets the latch signals it at once, so a child that is
/// silent still ends and the check after it takes effect. An atomic, so the
/// signal handler may read it; 0 when no child runs.
static CHILD: AtomicU32 = AtomicU32::new(0);

/// The error a stopped command fails with: the `stopped` class, exit 23.
pub(crate) fn stopped() -> anyhow::Error {
    classified(ErrorClass::Stopped, MESSAGE)
}

/// What a run that ended with `err` fails with. A signal to the whole process
/// group also ends the program recab was waiting for: after a stop was asked,
/// an error without a class of its own is that stop.
pub fn or_stopped(err: anyhow::Error) -> anyhow::Error {
    if is_stopped() && error_class(&err).is_none() {
        return classified(ErrorClass::Stopped, format!("{MESSAGE} ({err:#})"));
    }
    err
}

pub(crate) fn is_armed() -> bool {
    ARMED.load(Ordering::Relaxed)
}

/// Whether a stop was asked.
pub fn is_stopped() -> bool {
    STOPPED.load(Ordering::Relaxed)
}

fn latch() {
    STOPPED.store(true, Ordering::Relaxed);
    // Root runs as root here, so the signal reaches its own child.
    // `kill` is async-signal-safe; the pid slot is only ever this
    // process's own running child (cleared when it ends), never reused.
    let pid = CHILD.load(Ordering::Relaxed);
    if pid != 0 {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }
}

extern "C" fn interrupt(_signal: libc::c_int) {
    latch();
}

/// SIGINT and SIGTERM set the latch instead of ending the process at once:
/// for a command a service runs and stops by a signal (`started`).
pub fn arm_signals() {
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = interrupt as *const () as usize;
        unsafe {
            libc::sigemptyset(&mut action.sa_mask);
        }
        // A failed install keeps whatever is already armed; the flag's
        // watcher still stops the command.
        if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
            return;
        }
    }
}

/// Start the contract: the signals of [`arm_signals`] set the latch, and the
/// closed standard input sets it too. At most one watcher runs per process;
/// install once, before the command runs.
pub fn arm() {
    if ARMED.swap(true, Ordering::Relaxed) {
        return;
    }
    arm_signals();
    let _ = std::thread::Builder::new()
        .name("stop-on-stdin-close".into())
        .spawn(|| {
            let stdin = std::io::stdin();
            let mut bytes = [0u8; 256];
            loop {
                use std::io::Read;
                match stdin.lock().read(&mut bytes) {
                    Ok(0) => break,
                    Ok(_) => continue,
                    Err(_) => break,
                }
            }
            latch();
        });
}

/// Note the child running now, so a stop signals it at once; `None` once it
/// ended.
pub(crate) fn set_child(pid: Option<u32>) {
    CHILD.store(pid.unwrap_or(0), Ordering::Relaxed);
}

/// Fail when a stop was asked: the command ends at its next safe point.
pub(crate) fn check() -> anyhow::Result<()> {
    if is_stopped() {
        return Err(stopped());
    }
    Ok(())
}

/// One stderr line that never panics: a failed write means the front end is
/// gone, which is itself a stop.
pub(crate) fn emit(text: &str) {
    if writeln!(std::io::stderr(), "{text}").is_err() {
        latch();
    }
}

/// One line of a front-end event stream on stderr (`--machine-events`).
fn tell(event: serde_json::Value) {
    if writeln!(std::io::stderr(), "{event}").is_err() {
        latch();
    }
}

/// The steps a run is about to take, each `[id, what it does]`.
pub(crate) fn plan(steps: &[(&str, &str)]) {
    tell(serde_json::json!({"event": "plan", "steps": steps}));
}

/// Step `id` of the [`plan`] is `running` or `done`.
pub(crate) fn step(id: &str, status: &str) {
    tell(serde_json::json!({"event": "step", "step": id, "status": status}));
}

/// A line another program said, for the front end's log.
pub(crate) fn line(text: &str) {
    tell(serde_json::json!({"event": "output", "line": text}));
}

/// The run ended well.
pub(crate) fn done() {
    tell(serde_json::json!({"event": "done"}));
}

/// One line on stdout that never panics (`recab update --json` lines): a
/// failed write means the front end is gone, which is itself a stop.
pub(crate) fn output(line: &str) {
    if writeln!(std::io::stdout(), "{line}").is_err() {
        latch();
    }
}

/// The narration of `recab copy` and `recab merge`, silenced when a front end reads events.
pub(crate) fn say(quiet: bool, text: &str) {
    if !quiet {
        emit(&format!("recab: {text}"));
    }
}

use clap::{CommandFactory, Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use recab::{stable_exit_code, Health, InitLayout, InitRequest, Status};
use recpart::types::InstallMode;

#[derive(Parser)]
#[command(name = "recab")]
#[command(
    about = "Manage the two root filesystems A and B: the booted root is locked, the other is unlocked"
)]
#[command(version)]
#[command(
    after_help = "The booted root is locked: mounted read-only. The other root is unlocked:\n\
mounted read-write at /run/recab/other, where changes are made. Boot the other\n\
root and the roles swap. The boot default is the root that last finished\n\
starting, so a root that does not finish starting is not booted again by default.\n\
/etc is this computer's settings, shared by both roots and kept on /var.\n\n\
Common tasks:\n  recab status        Which root is booted, which is the other, what boots next\n  \
recab changes       What each root has that the other lacks, hand changes included\n  \
recab copy          Make the other root a copy of the booted root\n  \
recab combine       The same, and keep what only the other root has\n  \
recab update        Install the newest release into the other root and start it once\n  \
recab boot-other    Start the other root at the next boot, once\n  \
recab keep          Make the booted root the boot default now"
)]
struct Cli {
    /// Print the result as JSON; a failed command prints one JSON error on stderr.
    #[arg(long, global = true)]
    json: bool,
    /// Emit start/finish/failure JSON lines on stderr; stdout remains the command result.
    #[arg(long, global = true)]
    machine_events: bool,
    /// Stop a changing command at its next safe point when its standard
    /// input closes: how a graphical front end stops a run through the root
    /// helper, which cannot signal it. Bytes read on standard input are
    /// reserved and thrown away. Only `copy`, `combine`, `update`,
    /// `changes` and `compare` take it, and only with `--machine-events` or `--json`, so the front end
    /// can tell a stop from a failure; a stop fails with the `stopped`
    /// class and exit 23.
    #[arg(long, global = true)]
    stop_on_stdin_close: bool,
    #[command(subcommand)]
    cmd: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show which root is booted (locked), which is the other (unlocked) and
    /// where it is mounted, the boot default and any one-time pick.
    Status,

    /// Say what each root has of its own since the last copy: programs, the
    /// release, and files changed by hand. Reads both roots and changes
    /// neither.
    Changes,

    /// Make the other root a copy of the booted root, boot files included.
    /// Refuses while the other root has changes the booted root lacks
    /// ('recab combine' keeps them). Creates its filesystem anew when what it
    /// holds stops the copy. A filesystem that is not this installation's
    /// ext4 is kept: pass --fresh to erase it.
    Copy {
        /// Overwrite the other root although it has changes of its own, or
        /// cannot be read to tell. Those changes are gone.
        #[arg(long)]
        discard_changes: bool,
        /// Copy only when 'recab copy-when days N' is set and the time has
        /// come; else do nothing. recab's daily job runs this.
        #[arg(long, conflicts_with_all = ["discard_changes", "fresh"])]
        if_due: bool,
        /// Create the other root's filesystem anew in any case.
        #[arg(long)]
        fresh: bool,
    },

    /// Make the other root a copy of the booted root and put back what only
    /// the other root had, so it holds both roots' changes. What both roots
    /// changed differently must be answered with --take. A run that was cut
    /// off is finished by running it again.
    Combine {
        /// Only say what would happen.
        #[arg(long)]
        dry_run: bool,
        /// For something both roots changed (ID as --dry-run names it, such
        /// as package:kitty or file:/etc/hosts), keep the one of root A or B.
        /// Can be given again for each.
        #[arg(long, num_args = 2, value_names = ["A|B", "ID"], action = clap::ArgAction::Append)]
        take: Vec<String>,
    },

    /// Print when the other root is made a copy again without being asked,
    /// or set it: 'before-change' (right before the next change of a
    /// program), or 'days N' (N days after it fell behind).
    CopyWhen {
        #[command(subcommand)]
        when: Option<CopyWhenAction>,
    },

    /// Install the newest release into the other root and start it at the
    /// next boot, once: recupdate check and fetch, copy, Recipe's
    /// apply-release, the other root's boot files, boot-other. The booted
    /// root is not touched.
    Update {
        /// Apply the newest release also when the booted root has all of it.
        #[arg(long)]
        reinstall: bool,
        /// Overwrite the other root although it has changes nothing would
        /// write again.
        #[arg(long)]
        discard_changes: bool,
        /// Create the other root's filesystem anew in any case (also over a
        /// filesystem that is not this installation's ext4).
        #[arg(long)]
        fresh: bool,
        /// Accept a release initramfs without the unlock step on an encrypted
        /// install (a person who will replace the initramfs before the first
        /// boot of the other root).
        #[arg(long)]
        allow_initramfs_without_unlock: bool,
    },

    /// Change the passphrase (or, with --recovery-key, the recovery key) of
    /// an encrypted install: root A, root B and /var together, authorized by
    /// the disk key. The current passphrase or recovery key is asked first;
    /// the new one twice. A run that stops half way is finished by running it
    /// again with the same new passphrase.
    Passphrase {
        /// Change the recovery key (shown once) instead of the passphrase.
        #[arg(long)]
        recovery_key: bool,
        /// Read the passphrases from stdin (the current one on the first
        /// line, the new one on the second and third, twice the same; the
        /// recovery-key change reads only the first line) instead of asking
        /// on the terminal.
        #[arg(long)]
        stdin: bool,
        /// Accept a passphrase shorter than 8 characters (an empty one is
        /// still refused).
        #[arg(long)]
        short_passphrase: bool,
    },

    /// Change this computer's settings in /etc at the next boot.
    Settings {
        #[command(subcommand)]
        action: SettingsAction,
    },

    /// Run by Recipe before it reads the other root for a change: make that
    /// root a copy of the booted one when it is only behind and
    /// 'recab copy-when' says so.
    OtherPrepare,

    /// Run by Recipe before its first write into the other root: note when
    /// the other root was changed by hand since it was last recorded, and
    /// record that a write begins. Refuses while the booted root is not the
    /// boot default and the other root can be started ('recab keep').
    OtherCheck {
        /// The writing Recipe's process id, recorded as `writing.pid` in
        /// other.json [default: recab's parent process].
        #[arg(long)]
        pid: Option<u32>,
        /// The writing command, recorded as `writing.by` [default: that
        /// process's command line].
        #[arg(long, value_name = "COMMAND")]
        by: Option<String>,
    },

    /// Run by Recipe after its last write into the other root: record what
    /// the other root is now.
    OtherWritten,

    /// Start the other root at the next boot, once. Its filesystem, slot
    /// marker, init and unfinished writes are checked first, and that it does
    /// not lack changes of the booted root.
    BootOther {
        /// Clear the one-time pick instead.
        #[arg(long)]
        cancel: bool,
        /// Pick it without the checks (a missing entry or boot file still
        /// refuses: there is nothing to start).
        #[arg(long, conflicts_with = "cancel")]
        unchecked: bool,
        /// Start it although it lacks changes of the booted root.
        #[arg(long, conflicts_with = "cancel")]
        older: bool,
    },

    /// Make the booted root the boot default now, whatever its startup said.
    /// The other root becomes the previous system.
    Keep,

    /// Run once per boot by recab-started: wait for startup to finish and,
    /// if it finished with nothing new failing, make the booted root the
    /// boot default.
    Started {
        /// Seconds to wait for startup to finish.
        #[arg(long, default_value_t = recab::STARTUP_TIMEOUT_SECS)]
        timeout: u64,
    },

    /// Read the booted root and the other root and say how alike they
    /// are; changes neither.
    Compare {
        /// Compare two system trees mounted at these paths instead of this
        /// computer's two roots: the one taken as running, then the other.
        #[arg(long, num_args = 2, value_names = ["RUNNING", "OTHER"], conflicts_with = "machine_events")]
        roots: Option<Vec<PathBuf>>,
    },

    /// Wait for startup to finish and report how it ended (read-only; needs
    /// no A/B layout).
    Health {
        /// Seconds to wait for startup to finish.
        #[arg(long, default_value_t = recab::STARTUP_TIMEOUT_SECS)]
        timeout: u64,
    },

    /// Set up a freshly installed system: for A/B, root B becomes a copy of
    /// root A, its boot entries are written and A is the default.
    Init {
        /// The installed system's root, with its ESP at boot/ and its /var partition at var/.
        #[arg(long)]
        root: PathBuf,
        /// The disk layout: two roots A and B, or one mutable root.
        #[arg(long, value_enum, default_value_t = InstallMode::Ab)]
        mode: InstallMode,
        /// A/B: root A's partition, holding the installed system.
        #[arg(long)]
        slot_a: Option<PathBuf>,
        /// A/B: root B's partition, unmounted; it becomes a copy of root A.
        #[arg(long)]
        slot_b: Option<PathBuf>,
        /// Mutable: the root partition.
        #[arg(long)]
        root_device: Option<PathBuf>,
        /// Kernel image of the installed system.
        #[arg(long)]
        kernel: PathBuf,
        /// Its initramfs (A/B needs the installed one).
        #[arg(long)]
        initrd: Option<PathBuf>,
        /// A/B on an encrypted install: the disk key recpart made
        /// (`/run/recpart/disk.key`), written into root A before it is copied.
        #[arg(long, value_name = "FILE")]
        disk_key: Option<PathBuf>,
        /// Accept an initramfs without the unlock step on an encrypted root
        /// (a person who will replace the initramfs before the first boot).
        #[arg(long)]
        allow_initramfs_without_unlock: bool,
        /// Extra kernel options for the entries (for example consoles).
        #[arg(long, default_value = "")]
        options: String,
        /// A/B: use root B's partition whatever it holds; the value must be
        /// its exact PARTUUID.
        #[arg(long, value_name = "PARTUUID")]
        slot_b_erase: Option<String>,
        /// Move another system's fallback loader (EFI/BOOT/BOOT<ARCH>.EFI)
        /// aside and put this OS's loader there.
        #[arg(long)]
        take_fallback: bool,
        /// Accept a vfat /boot whose partition type is not an ESP's.
        #[arg(long)]
        esp_type_any: bool,
    },

    /// Check an A/B installation before finishing: both roots, their boot
    /// entries and A the default.
    VerifyInstallation {
        /// The installed system's root, mounted as for init.
        #[arg(long)]
        root: PathBuf,
    },

    /// Write recab's package contents into a tree: the recab-started service
    /// (systemd unit or OpenRC service), enabled, the daily job of
    /// 'recab copy --if-due', and the read-only root's runtime policy.
    InstallUnit {
        /// Root of the tree (a package tree, or a system).
        #[arg(long, default_value = "/")]
        root: PathBuf,
        /// The init system to write the service for.
        #[arg(long, value_name = "INIT", value_parser = str::parse::<recab::InitSystem>)]
        init: recab::InitSystem,
        /// Where recab is installed in the tree, as the service runs it.
        #[arg(long, value_name = "PATH", default_value = recab::RECAB_BIN)]
        bin: String,
    },
}

#[derive(Subcommand)]
enum CopyWhenAction {
    /// Right before the next change of a program goes into the other root.
    BeforeChange,
    /// Some days after the other root fell behind.
    Days {
        #[arg(value_name = "N")]
        days: u32,
    },
}

#[derive(Subcommand)]
enum SettingsAction {
    /// Save the settings in /etc as they are now, to restore later. The 5
    /// newest save points are kept.
    Save,
    /// At the next boot, set these settings aside, so the files the root
    /// ships show again. PATH is relative to /etc or absolute below /etc.
    Reset {
        #[arg(required = true, value_name = "PATH")]
        paths: Vec<String>,
    },
    /// At the next boot, bring back settings `recab update` saved
    /// (before-<serial>) or `recab settings save` saved (saved-<UTC time>);
    /// the current ones are set aside.
    Restore {
        /// The saved settings, as `recab status` names them.
        #[arg(value_name = "NAME")]
        name: String,
        /// Write the request without asking (needed without a terminal).
        #[arg(long)]
        yes: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json = cli.json;
    let events = cli.machine_events;
    if cli.stop_on_stdin_close {
        match &cli.cmd {
            Command::Copy { .. }
            | Command::Combine { .. }
            | Command::Update { .. }
            | Command::Changes
            | Command::Compare { .. } => {}
            _ => usage(
                "--stop-on-stdin-close is for `copy`, `combine`, `update`, `changes` and `compare`",
            ),
        }
        if !json && !events {
            usage("--stop-on-stdin-close needs --machine-events or --json");
        }
        recab::stop::arm();
    }
    // Run by another program, which stops them with a signal.
    if matches!(cli.cmd, Command::OtherPrepare | Command::Copy { if_due: true, .. }) {
        recab::stop::arm_signals();
    }
    let operation = match &cli.cmd {
        Command::Status => "status",
        Command::Changes => "changes",
        Command::Copy { .. } => "copy",
        Command::Combine { .. } => "combine",
        Command::CopyWhen { .. } => "copy-when",
        Command::Update { .. } => "update",
        Command::Passphrase { .. } => "passphrase",
        Command::Settings {
            action: SettingsAction::Save,
        } => "settings save",
        Command::Settings {
            action: SettingsAction::Reset { .. },
        } => "settings reset",
        Command::Settings {
            action: SettingsAction::Restore { .. },
        } => "settings restore",
        Command::OtherPrepare => "other-prepare",
        Command::OtherCheck { .. } => "other-check",
        Command::OtherWritten => "other-written",
        Command::BootOther { .. } => "boot-other",
        Command::Keep => "keep",
        Command::Started { .. } => "started",
        Command::Compare { .. } => "compare",
        Command::Health { .. } => "health",
        Command::Init { .. } => "init",
        Command::VerifyInstallation { .. } => "verify-installation",
        Command::InstallUnit { .. } => "install-unit",
    };
    let event = |kind: &str, message: String, code: Option<u8>| {
        if events {
            let line = recab::Event {
                schema_version: 1,
                event: kind.into(),
                operation: operation.into(),
                message,
                code,
            };
            eprintln!(
                "{}",
                serde_json::to_string(&line).expect("plain data serializes")
            );
        }
    };
    event("started", format!("Starting {operation}"), None);
    match run(cli) {
        Ok(()) => {
            event("finished", format!("Completed {operation}"), Some(0));
            ExitCode::SUCCESS
        }
        Err(err) => {
            let err = recab::stop::or_stopped(err);
            event("failed", format!("{err:#}"), Some(stable_exit_code(&err)));
            if operation == "update" {
                recab::Reporter { json }.failed(&err);
            }
            if json {
                eprintln!("{}", recab::ErrorPayload::of(&err).to_json());
            } else {
                eprintln!("recab: {}", recab::error_text(&err));
            }
            ExitCode::from(stable_exit_code(&err))
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<()> {
    let json = cli.json;
    match cli.cmd {
        Command::Status => {
            let status = recab::status()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                print_status(&status);
            }
        }
        Command::Changes => {
            let answer = recab::changes(cli.machine_events)?;
            if json {
                println!("{}", serde_json::to_string(&answer)?);
            } else {
                let found = &answer.found;
                println!("{}", relation_text(found.relation, found.booted, found.other));
                print_changes(&found.changes, found.booted, found.other);
                if let Some(note) = &found.note {
                    println!("{note}");
                }
            }
        }
        Command::Copy { if_due: true, .. } => print_prepared(&recab::copy_if_due()?, json)?,
        Command::OtherPrepare => print_prepared(&recab::other_prepare()?, json)?,
        Command::Combine { dry_run, take } => {
            let take = take
                .chunks(2)
                .map(|pair| {
                    let slot = pair[0].parse().unwrap_or_else(|err: String| usage(&err));
                    (slot, pair[1].clone())
                })
                .collect::<Vec<_>>();
            if dry_run {
                let plan = recab::combine_plan(&take)?;
                if json {
                    println!("{}", serde_json::to_string(&plan)?);
                } else {
                    print_plan(&plan);
                }
            } else {
                let combined = recab::combine(&take, cli.machine_events)?;
                if json {
                    println!("{}", serde_json::to_string(&combined)?);
                } else {
                    for note in &combined.notes {
                        println!("{note}");
                    }
                    if combined.changed {
                        println!(
                            "Root {into} now holds the changes of both roots. 'recab boot-other' starts it at the next boot, once.",
                            into = combined.into
                        );
                    }
                }
            }
        }
        Command::CopyWhen { when } => {
            let when = recab::copy_when(when.map(|when| match when {
                CopyWhenAction::BeforeChange => (recab::CopyMode::BeforeChange, None),
                CopyWhenAction::Days { days } => (recab::CopyMode::Days, Some(days)),
            }))?;
            if json {
                println!("{}", serde_json::to_string(&when)?);
            } else {
                println!("{}", copy_when_text(&when));
            }
        }
        Command::Copy {
            discard_changes,
            fresh,
            if_due: false,
        } => {
            let copied = recab::copy(
                recab::CopyOptions {
                    discard_changes,
                    fresh,
                },
                json || cli.machine_events,
                cli.machine_events,
            )?;
            if json {
                println!("{}", serde_json::to_string(&copied)?);
            } else {
                let r = &copied.report;
                println!(
                    "Root {} is now a copy of root {}{}: {} bytes written in {} ranges, {} entries removed, {} metadata updates.",
                    copied.to,
                    copied.from,
                    if copied.recreated { " (its filesystem was created anew)" } else { "" },
                    r.payload_bytes_written,
                    r.range_writes,
                    r.entries_removed,
                    r.metadata_updates
                );
                if let Some(reason) = &copied.recreated_because {
                    println!("Its filesystem was created anew because {reason}.");
                }
            }
        }
        Command::Update {
            reinstall,
            discard_changes,
            fresh,
            allow_initramfs_without_unlock,
        } => {
            let report = recab::Reporter { json };
            let updated = recab::update(
                report,
                recab::UpdateOptions {
                    reinstall,
                    discard_changes,
                    fresh,
                    allow_initramfs_without_unlock,
                },
            )?;
            report.done(&updated);
        }
        Command::Settings { action } => {
            let (answer, notes) = match action {
                SettingsAction::Save => {
                    let saved = recab::settings_save()?;
                    (serde_json::to_string(&saved)?, saved.notes)
                }
                SettingsAction::Reset { paths } => {
                    let written = recab::settings_reset(&paths)?;
                    (serde_json::to_string(&written)?, written.notes)
                }
                SettingsAction::Restore { name, yes } => {
                    let written = recab::settings_restore(&name, yes)?;
                    (serde_json::to_string(&written)?, written.notes)
                }
            };
            if json {
                println!("{answer}");
            } else {
                for note in &notes {
                    println!("{note}");
                }
            }
        }
        cmd @ (Command::OtherCheck { .. } | Command::OtherWritten) => {
            let recorded = if let Command::OtherCheck { pid, by } = cmd {
                recab::other_check(pid, by)?
            } else {
                recab::other_written()?
            };
            if json {
                println!("{}", serde_json::to_string(&recorded)?);
            } else if let Some(note) = &recorded.note {
                println!("{note}");
            }
        }
        Command::BootOther {
            cancel,
            unchecked,
            older,
        } => {
            let picked = recab::boot_other(cancel, unchecked, older)?;
            if json {
                println!("{}", serde_json::to_string(&picked)?);
            } else {
                for note in &picked.notes {
                    println!("{note}");
                }
                match picked.next_boot_once {
                    None => println!("No root is picked for the next boot; the boot default starts."),
                    Some(other) => println!(
                        "Root {other} starts at the next boot, once. Reboot when ready. If it does not finish starting, the computer starts the boot default again on its own."
                    ),
                }
            }
        }
        Command::Keep => {
            let kept = recab::keep()?;
            if json {
                println!("{}", serde_json::to_string(&kept)?);
            } else if kept.made_default {
                println!(
                    "Root {} is now the boot default. Root {} is the previous system; 'recab copy' or 'recab update' will overwrite it, unless it has changes of its own.",
                    kept.booted, kept.previous
                );
            } else {
                println!("Root {} already is the boot default.", kept.booted);
            }
        }
        Command::Started { timeout } => {
            let started = recab::started(Duration::from_secs(timeout))?;
            if json {
                println!("{}", serde_json::to_string(&started)?);
            } else if started.recovery {
                println!(
                    "recab: root {} {}",
                    started.booted,
                    started.health.describe(Duration::from_secs(timeout))
                );
                println!("This boot uses the shipped settings (recovery); the boot default was not changed.");
            } else {
                println!(
                    "recab: root {} {}{}",
                    started.booted,
                    started.health.describe(Duration::from_secs(timeout)),
                    if started.made_default {
                        "; it is now the boot default"
                    } else if started.held_back {
                        "; it is not made the boot default because a service failed that did not fail on the default root ('recab keep' keeps it)"
                    } else if started.restarting {
                        "; restarting into the boot default"
                    } else {
                        ""
                    }
                );
            }
            if !started.restarting && !started.recovery {
                if let Err(err) = recab::copy_daily() {
                    eprintln!("recab: warning: a copy that comes due is not made while this computer runs: {err:#}");
                }
            }
        }
        Command::Compare { roots } => {
            let comparison = match roots.as_deref() {
                Some([running, other]) => recab::compare_roots(running, other)?,
                _ => recab::compare(cli.machine_events)?,
            };
            if json {
                println!("{}", serde_json::to_string(&comparison)?);
            } else {
                print_comparison(&comparison);
            }
        }
        Command::Health { timeout } => {
            let health = recab::health(Duration::from_secs(timeout))?;
            if json {
                println!("{}", serde_json::to_string(&health)?);
            } else {
                print_health(&health, Duration::from_secs(timeout));
            }
        }
        Command::Init {
            root,
            mode,
            slot_a,
            slot_b,
            root_device,
            kernel,
            initrd,
            options,
            slot_b_erase,
            take_fallback,
            esp_type_any,
            disk_key,
            allow_initramfs_without_unlock,
        } => {
            let layout = match (mode, slot_a, slot_b, root_device, slot_b_erase) {
                (InstallMode::Ab, Some(slot_a), Some(slot_b), None, slot_b_erase) => InitLayout::Ab {
                    slot_a,
                    slot_b,
                    slot_b_erase,
                },
                (InstallMode::Mutable, None, None, Some(root_device), None) => {
                    InitLayout::Mutable { root_device }
                }
                _ => usage(
                    "--mode ab takes --slot-a and --slot-b (and optionally --slot-b-erase); --mode mutable takes --root-device",
                ),
            };
            recab::init(&InitRequest {
                root,
                layout,
                kernel,
                initrd,
                options,
                take_fallback,
                esp_type_any,
                disk_key,
                allow_initramfs_without_unlock,
            })?
        }
        Command::Passphrase {
            recovery_key,
            stdin,
            short_passphrase,
        } => recab::passphrase(recovery_key, stdin, short_passphrase)?,
        Command::VerifyInstallation { root } => {
            let verified = recab::verify_installation(&root)?;
            if json {
                println!("{}", serde_json::to_string(&verified)?);
            } else {
                println!(
                    "verify-installation: PASSED. Boot files and entries for root A and root B are \
                     on the EFI partition and A is the default. The installation is complete; \
                     unmount and reboot."
                );
            }
        }
        Command::InstallUnit { root, init, bin } => recab::install_unit(&root, init, &bin)?,
    }
    Ok(())
}

/// A command-line usage error, reported the way clap reports its own (exit 2).
fn usage(message: &str) -> ! {
    Cli::command()
        .error(clap::error::ErrorKind::ArgumentConflict, message)
        .exit()
}

/// `Status` as text: every field (no `..`, so a new field cannot be left out).
fn print_status(status: &Status) {
    let Status {
        schema_version: _,
        booted,
        other,
        other_mount,
        other_bootable,
        boot_default,
        next_boot_once,
        settings,
        settings_reason,
        settings_set_aside,
        settings_saved,
        settings_save_points,
        settings_requests,
        relation,
        changes,
        by_hand_checked,
        relation_note,
        // Said in `relation_note`.
        unfinished: _,
        copy_when,
        other_holds,
        other_serial,
        other_recorded,
        other_changed,
        other_writing,
        booted_is_default,
        startup,
        new_failures,
        other_healthy,
        other_problems,
        other_notes,
        encryption,
    } = status;
    println!("Booted root (locked, read-only): {booted}");
    match startup.as_str() {
        "starting" => println!(
            "Startup: root {booted} has not finished starting; it is not the boot default yet"
        ),
        "held_back" => println!(
            "Startup: root {booted} finished starting, but {} failed, which did not fail on the default root. It is not the boot default: the next start goes back to it. 'recab keep' keeps root {booted}.",
            new_failures.join(", ")
        ),
        "restarting" => println!("Startup: did not finish; restarting into the boot default"),
        "unknown" => println!("Startup: not reported at this boot"),
        word => println!("Startup: {}", word.replace('_', " ")),
    }
    if !booted_is_default {
        println!(
            "Root {booted} is not the boot default: while root {other} can be started, copy, update and Recipe's system changes refuse ('recab keep' makes root {booted} the default)"
        );
    }
    match other_mount {
        Some(point) => println!("Other root (unlocked, read-write): {other}, mounted at {point}"),
        None => println!("Other root (unlocked): {other}, not mounted"),
    }
    if !other_bootable {
        println!(
            "Root {other} cannot be started: it has no complete boot entry"
        );
    }
    match boot_default {
        Some(slot) => println!("Boot default: {slot}"),
        None => println!("Boot default: neither root"),
    }
    match next_boot_once {
        Some(slot) => println!("Next boot, once: {slot}"),
        None => println!("Next boot, once: nothing picked"),
    }
    println!("{}", relation_text(*relation, *booted, *other));
    print_changes(changes, *booted, *other);
    if let Some(note) = relation_note {
        println!("{note}");
    }
    if !by_hand_checked {
        println!("Files changed by hand since the last check are not listed here ('recab changes' looks for them)");
    }
    println!("{}", copy_when_text(copy_when));
    match (other_holds, other_recorded) {
        (Some(holds), Some(when)) => {
            let what = match holds {
                recab::Holds::Copy => "a copy of the booted root".to_string(),
                recab::Holds::Update => match other_serial {
                    Some(serial) => format!("an update (release serial {serial})"),
                    None => "an update".to_string(),
                },
                recab::Holds::Previous => "the previous system".to_string(),
            };
            println!("Root {other} holds {what} (recorded {when})");
        }
        // An overwrite (copy, update) takes the boot entry away first.
        (None, Some(when)) if !other_bootable => println!(
            "Root {other} holds nothing recorded: a write into it began at {when} and was not recorded as finished"
        ),
        // Recipe wrote into a root recab has not recorded (a new
        // installation's other root) and finished.
        (None, Some(when)) if other_writing.is_none() => println!(
            "Root {other}: what it holds is not recorded; a write into it was recorded as finished at {when}"
        ),
        _ => println!("Root {other}: nothing recorded about what it holds"),
    }
    if let Some(writing) = other_writing {
        // status takes no lock, so it cannot tell a running write from an
        // interrupted one; the next writer, under the lock, can.
        println!(
            "A Recipe write (process {}) into root {other} began at {} and is not recorded as finished: it is still running, or it was interrupted; what it wrote stays, and running the same command again finishes it.",
            writing.pid, writing.since
        );
        if let Some(by) = &writing.by {
            println!("  The write: {by}");
        }
    }
    match other_healthy {
        Some(true) => println!("Root {other}: checked at this boot, no problem found"),
        Some(false) => {
            println!("Root {other} should not be started:");
            for problem in other_problems {
                println!("  {problem}");
            }
        }
        None => println!("Root {other}: not checked since this boot or the last write into it"),
    }
    for note in other_notes {
        println!("  note: {note}");
    }
    if *other_changed {
        println!(
            "Root {other} was changed by hand since it was last recorded; 'recab copy' and 'recab update' do not overwrite that without '--discard-changes' ('recab changes' says what it is)"
        );
    }
    match encryption.as_str() {
        "luks2" => println!("Disk encryption: LUKS2 (this root, the other root and /var are encrypted)"),
        _ => println!("Disk encryption: none"),
    }
    let upper = format!(
        "/{}/{}",
        recinit::installed::SETTINGS_DIR,
        recinit::installed::SETTINGS_UPPER
    );
    match settings.as_deref() {
        Some(recinit::installed::SETTINGS_SHARED) => {
            println!("Settings in /etc: shared by both roots (stored in {upper})")
        }
        Some(recinit::installed::SETTINGS_TEMPORARY) => {
            println!("Settings in /etc: temporary: this boot started with the settings the root ships; changes are lost at restart");
            if let Some(note) = settings_reason {
                println!("  {note}");
            }
            println!("  The stored settings are in {upper}; repair them there or with 'recab settings reset <path>', then restart normally.");
        }
        Some(recinit::installed::SETTINGS_LOCKED) => {
            println!(
                "Settings in /etc: locked: {}",
                settings_reason
                    .as_deref()
                    .unwrap_or("the boot gave no reason")
            );
            println!("  /etc is the root's own and read-only at this boot: accounts and passwords are the root's own as installed (users created and passwords changed since are missing at this boot). The stored settings in {upper} are kept. Restart; if it stays locked, start the root's 'shipped settings' entry and repair {upper}.");
        }
        Some(other) => println!("Settings in /etc: '{other}' (a word this recab does not know)"),
        None => println!("Settings in /etc: not reported by this boot's initramfs"),
    }
    if let Some(aside) = settings_set_aside {
        let when = if aside.this_boot {
            "at this boot"
        } else {
            "at an earlier boot"
        };
        if let Some(fstab) = &aside.fstab {
            println!(
                "Your change to /etc/fstab was set aside {when}: {fstab}. On an A/B system, mounts are part of the root. Put the line into /run/recab/other/etc/fstab and start that root ('recab boot-other')."
            );
        }
        let rest = aside
            .paths
            .iter()
            .filter(|p| *p != "fstab")
            .map(|p| {
                if p == "upper" {
                    "the whole settings (restored)".to_string()
                } else {
                    format!("/etc/{p}")
                }
            })
            .collect::<Vec<_>>();
        if !rest.is_empty() {
            println!(
                "Set aside {when}: {} (in {})",
                rest.join(", "),
                aside.folder
            );
        }
    }
    for saved in settings_saved {
        println!(
            "Saved settings: {} (before the update to release serial {}; 'recab settings restore {}')",
            saved.path, saved.serial, saved.name
        );
    }
    for point in settings_save_points {
        println!(
            "Saved settings: {} (saved at {}; 'recab settings restore {}')",
            point.path, point.saved_at, point.name
        );
    }
    for request in settings_requests {
        println!("At the next boot: {request}");
    }
}

fn relation_text(relation: recab::Relation, booted: recab::Slot, other: recab::Slot) -> String {
    match relation {
        recab::Relation::Same => format!("Roots {booted} and {other} have the same system"),
        recab::Relation::Ahead => format!("Root {other} has changes that root {booted} does not have yet"),
        recab::Relation::Behind => format!("Root {other} is behind root {booted}"),
        recab::Relation::Both => format!(
            "Roots {booted} and {other} each have changes the other lacks ('recab combine' brings them together)"
        ),
        recab::Relation::Unknown => format!("What root {other} has and root {booted} lacks cannot be told"),
    }
}

fn print_changes(changes: &[recab::Change], booted: recab::Slot, other: recab::Slot) {
    for slot in [booted, other] {
        let own: Vec<_> = changes.iter().filter(|change| change.root == slot).collect();
        if !own.is_empty() {
            println!("Only in root {slot}:");
        }
        for change in own {
            println!("  {}", change.line());
        }
    }
}

fn print_prepared(prepared: &recab::Prepared, json: bool) -> anyhow::Result<()> {
    if json {
        println!("{}", serde_json::to_string(prepared)?);
    } else if let Some(note) = &prepared.note {
        println!("{note}");
    }
    Ok(())
}

fn print_plan(plan: &recab::CombinePlan) {
    println!(
        "Root {} becomes a copy of root {}, with its own changes put back:",
        plan.into, plan.from
    );
    for item in &plan.items {
        println!("  {}", item.line());
    }
    for clash in &plan.clashes {
        println!("{}:", clash.id);
        for (slot, side) in [(recab::Slot::A, &clash.a), (recab::Slot::B, &clash.b)] {
            let what = side.version.as_ref().or(side.description.as_ref());
            println!("  root {slot}: {}", what.map_or("", String::as_str));
            for line in &side.lines {
                println!("    {line}");
            }
        }
        match clash.picked {
            Some(slot) => println!("  root {slot}'s is kept"),
            None => println!("  not decided: --take A {id}, or --take B {id}", id = clash.id),
        }
    }
}

fn copy_when_text(when: &recab::CopyWhen) -> String {
    match (when.mode, when.days) {
        (recab::CopyMode::Days, Some(days)) => {
            let due = when
                .due
                .as_ref()
                .map(|due| format!("; the next copy is due {due}"))
                .unwrap_or_default();
            format!("Next copy: {days} days after the other root falls behind{due}")
        }
        _ => "Next copy: right before the next change of a program".to_string(),
    }
}

fn print_comparison(comparison: &recab::Comparison) {
    let differing = comparison.differences.len() as u64 + comparison.more;
    println!(
        "Booted root: {} files, {} bytes",
        comparison.running.files, comparison.running.bytes
    );
    println!(
        "Other root:  {} files, {} bytes",
        comparison.other.files, comparison.other.bytes
    );
    println!(
        "The same in both: {} files, {} bytes",
        comparison.same.files, comparison.same.bytes
    );
    if !comparison.hidden_settings.is_empty() {
        println!("Settings that hide what this root ships:");
        for hidden in &comparison.hidden_settings {
            let how = match hidden.kind {
                recab::HiddenKind::File => "your version replaces the shipped file",
                recab::HiddenKind::Whiteout => "removed in your settings",
                recab::HiddenKind::Opaque => "your folder hides every shipped file in it",
            };
            println!(
                "  {}: {how}; 'recab settings reset {}' brings back the shipped one",
                hidden.path, hidden.path
            );
        }
    }
    if differing == 0 {
        println!("Nothing differs.");
        return;
    }
    println!("Differences: {differing}");
    for difference in &comparison.differences {
        let change = match difference.change {
            recab::DifferenceKind::OnlyRunning => "only in the booted root",
            recab::DifferenceKind::OnlyOther => "only in the other root",
            recab::DifferenceKind::Content => "content differs",
            recab::DifferenceKind::Metadata => "same content",
        };
        match &difference.detail {
            Some(detail) => println!("  {}: {change}; {detail}", difference.path),
            None => println!("  {}: {change}", difference.path),
        }
    }
    if comparison.more > 0 {
        println!("  and {} more", comparison.more);
    }
}

fn print_health(health: &Health, timeout: Duration) {
    println!("{} startup {}", health.init, health.describe(timeout));
}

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
recab copy          Make the other root an exact copy of the booted one\n  \
recab merge         The same, but the other root keeps its own changes\n  \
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
    /// reserved and thrown away. Only `copy`, `merge`, `update`,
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

    /// Make the other root an exact copy of the booted one, boot files
    /// included. When that erases something only the other root has, it is
    /// listed and you are asked first. 'recab merge' keeps it instead.
    Copy {
        /// Only say what would be erased.
        #[arg(long)]
        dry_run: bool,
        /// Copy without asking, for scripts and agents.
        #[arg(long, short)]
        yes: bool,
        /// Create the other root's filesystem anew first, for one that is
        /// damaged or cannot be read. Does not look at it and does not ask.
        #[arg(long)]
        fresh: bool,
    },

    /// Copy the booted root to the other one, which keeps its own changes:
    /// programs installed or removed there, and files changed by hand.
    /// Something both roots changed differently must be answered with --take;
    /// without that nothing is written. A merge that was cut off is finished
    /// by running it again.
    Merge {
        /// Only say what would happen.
        #[arg(long)]
        dry_run: bool,
        /// For something both roots changed (ID as --dry-run names it, such
        /// as package:kitty or file:/etc/hosts), keep root A's or root B's.
        /// Can be given again for each.
        #[arg(long, num_args = 2, value_names = ["A|B", "ID"], action = clap::ArgAction::Append)]
        take: Vec<String>,
    },

    /// Install the newest release into the other root and start it at the
    /// next boot, once. It begins with 'recab merge', so the other
    /// root keeps its own changes. The booted root is not touched.
    Update {
        /// Apply the newest release also when the booted root has all of it.
        #[arg(long)]
        reinstall: bool,
        /// For something both roots changed (ID as 'recab merge --dry-run'
        /// names it, such as package:kitty or file:/etc/hosts), keep root A's
        /// or root B's. Can be given again for each.
        #[arg(long, num_args = 2, value_names = ["A|B", "ID"], action = clap::ArgAction::Append)]
        take: Vec<String>,
        /// Keep nothing of the other root, whatever is in it.
        #[arg(long, conflicts_with = "take")]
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
    /// the new one twice. A passphrase change that stops half way is finished
    /// by running it again with the same new passphrase; a recovery-key change
    /// is run again too and makes a new key.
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

    /// Run by Recipe before its first write into the other root: record that
    /// a write begins, and whether the other root was changed by hand since it
    /// was last recorded.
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

    /// Run a shell or command inside the already-mounted other root
    /// (/run/recab/other) in a private mount namespace. All mounts vanish on
    /// exit. Writable by default (holds recab.lock and disables shell
    /// history); --read-only takes no lock and remounts read-only.
    Enter {
        /// Remount the private bind read-only and take no lock.
        #[arg(long)]
        read_only: bool,
        /// Bind the host's /etc/resolv.conf read-only into the private view.
        #[arg(long)]
        net: bool,
        /// Command and arguments to run; defaults to /bin/bash (or /bin/sh).
        #[arg(last = true)]
        command: Vec<String>,
    },

    /// Read the booted root and the other root and say how alike they
    /// are; changes neither. A file that is as the last copy left it is not
    /// read again.
    Compare {
        /// Read every file of both roots from start to end, also those that
        /// are as the last copy left them. Takes minutes; can show
        /// damage on the disk, which changes no file's times. `--roots`
        /// always reads every file.
        #[arg(long, conflicts_with = "roots")]
        read_all: bool,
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
        /// (`/run/recpart/disk-<disk>.key`, the key_file `recpart apply`
        /// reports), written into root A before it is copied.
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
    /// (systemd unit or OpenRC service), enabled, and the
    /// read-only root's runtime policy.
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
enum SettingsAction {
    /// List settings in /var/lib/recab/etc/upper that hide files shipped by
    /// the booted or other root (fast: does not compare both roots in full).
    Hidden {
        /// Which root's shipped /etc to compare against.
        #[arg(long, value_enum, default_value_t = recab::HiddenRoot::Booted)]
        root: recab::HiddenRoot,
    },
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
            | Command::Merge { .. }
            | Command::Update { .. }
            | Command::Changes
            | Command::Compare { .. } => {}
            _ => usage(
                "--stop-on-stdin-close is for `copy`, `merge`, `update`, `changes` and `compare`",
            ),
        }
        if !json && !events {
            usage("--stop-on-stdin-close needs --machine-events or --json");
        }
        recab::stop::arm();
    }
    if let Command::Enter {
        read_only,
        net,
        command,
    } = cli.cmd
    {
        if json || events || cli.stop_on_stdin_close {
            usage("`recab enter` does not take --json, --machine-events or --stop-on-stdin-close");
        }
        return match recab::enter(recab::EnterOptions {
            read_only,
            net,
            command,
        }) {
            Ok(code) => ExitCode::from(code.clamp(0, 255) as u8),
            Err(err) => {
                eprintln!("recab: {}", recab::error_text(&err));
                ExitCode::from(stable_exit_code(&err))
            }
        };
    }
    let operation = match &cli.cmd {
        Command::Status => "status",
        Command::Changes => "changes",
        Command::Copy { .. } => "copy",
        Command::Merge { .. } => "merge",
        Command::Update { .. } => "update",
        Command::Passphrase { .. } => "passphrase",
        Command::Settings {
            action: SettingsAction::Hidden { .. },
        } => "settings hidden",
        Command::Settings {
            action: SettingsAction::Save,
        } => "settings save",
        Command::Settings {
            action: SettingsAction::Reset { .. },
        } => "settings reset",
        Command::Settings {
            action: SettingsAction::Restore { .. },
        } => "settings restore",
        Command::OtherCheck { .. } => "other-check",
        Command::OtherWritten => "other-written",
        Command::BootOther { .. } => "boot-other",
        Command::Keep => "keep",
        Command::Started { .. } => "started",
        Command::Enter { .. } => "enter",
        Command::Compare { .. } => "compare",
        Command::Health { .. } => "health",
        Command::Init { .. } => "init",
        Command::VerifyInstallation { .. } => "verify-installation",
        Command::InstallUnit { .. } => "install-unit",
    };
    let event = |kind: &str, message: String, code: Option<u8>, plan, loss| {
        if events {
            let line = recab::Event {
                schema_version: 1,
                event: kind.into(),
                operation: operation.into(),
                message,
                code,
                plan,
                loss,
            };
            eprintln!(
                "{}",
                serde_json::to_string(&line).expect("plain data serializes")
            );
        }
    };
    event("started", format!("Starting {operation}"), None, None, None);
    match run(cli) {
        Ok(()) => {
            event("finished", format!("Completed {operation}"), Some(0), None, None);
            ExitCode::SUCCESS
        }
        Err(err) => {
            let err = recab::stop::or_stopped(err);
            event(
                "failed",
                format!("{err:#}"),
                Some(stable_exit_code(&err)),
                recab::stopped_plan(&err),
                recab::stopped_loss(&err),
            );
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
        Command::Copy {
            dry_run: true, ..
        } => {
            let loss = recab::copy_loss()?;
            if json {
                println!("{}", serde_json::to_string(&loss)?);
            } else {
                println!("{}", loss.text());
            }
        }
        Command::Copy {
            dry_run: false,
            yes,
            fresh,
        } => {
            let copied = recab::copy(recab::ExactCopy {
                yes,
                fresh,
                quiet: json || cli.machine_events,
                events: cli.machine_events,
            })?;
            if json {
                println!("{}", serde_json::to_string(&copied)?);
            } else {
                print_copied(&copied);
            }
        }
        Command::Merge {
            dry_run: true,
            take,
        } => {
            let plan = recab::merge_plan(&copy_options(&take, false))?;
            if json {
                println!("{}", serde_json::to_string(&plan)?);
            } else {
                print_plan(&plan);
            }
        }
        Command::Merge {
            dry_run: false,
            take,
        } => {
            let copied = recab::merge(
                &copy_options(&take, false),
                json || cli.machine_events,
                cli.machine_events,
            )?;
            if json {
                println!("{}", serde_json::to_string(&copied)?);
            } else {
                print_copied(&copied);
            }
        }
        Command::Update {
            reinstall,
            take,
            fresh,
            allow_initramfs_without_unlock,
        } => {
            let report = recab::Reporter { json };
            let updated = recab::update(
                report,
                recab::UpdateOptions {
                    reinstall,
                    copy: copy_options(&take, fresh),
                    allow_initramfs_without_unlock,
                },
            )?;
            report.done(&updated);
        }
        Command::Settings { action } => {
            let (answer, notes) = match action {
                SettingsAction::Hidden { root } => {
                    let found = recab::settings_hidden(root)?;
                    let notes = if found.entries.is_empty() {
                        vec![format!(
                            "No settings hide files root {} ships.",
                            found.root
                        )]
                    } else {
                        let mut lines = vec![format!(
                            "Settings that hide what root {} ships:",
                            found.root
                        )];
                        for hidden in &found.entries {
                            let how = match hidden.kind {
                                recab::HiddenKind::File => "your version replaces the shipped file",
                                recab::HiddenKind::Whiteout => "removed in your settings",
                                recab::HiddenKind::Opaque => "your folder hides every shipped file in it",
                            };
                            lines.push(format!(
                                "  {}: {how}; 'recab settings reset {}' brings back the shipped one",
                                hidden.path, hidden.path
                            ));
                        }
                        lines
                    };
                    (serde_json::to_string(&found)?, notes)
                }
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
                    "Root {} is now the boot default. Root {} is the previous system.",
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
        }
        Command::Compare { read_all, roots } => {
            let comparison = match roots.as_deref() {
                Some([running, other]) => recab::compare_roots(running, other)?,
                _ => recab::compare(cli.machine_events, read_all)?,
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
        Command::Enter { .. } => unreachable!("handled before event framing"),
        Command::InstallUnit { root, init, bin } => recab::install_unit(&root, init, &bin)?,
    }
    Ok(())
}

/// The options of `merge`, which `update` begins with.
fn copy_options(take: &[String], fresh: bool) -> recab::CopyOptions {
    let take = take
        .chunks(2)
        .map(|pair| {
            let slot = pair[0].parse().unwrap_or_else(|err: String| usage(&err));
            (slot, pair[1].clone())
        })
        .collect();
    recab::CopyOptions { take, fresh }
}

fn print_copied(copied: &recab::Copied) {
    let kept = !copied.put_back.is_empty();
    println!(
        "Root {} is now {} of root {}{}.",
        copied.into,
        if kept { "a copy" } else { "an exact copy" },
        copied.from,
        if kept { ", with its own changes" } else { "" }
    );
    for (what, ids) in [("Kept", &copied.put_back), (if kept { "Given up" } else { "Erased" }, &copied.given_up)] {
        if !ids.is_empty() {
            println!("{what}: {}", ids.join(", "));
        }
    }
    for note in &copied.notes {
        println!("{note}");
    }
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
        booted_state,
        // Said by `other_words`.
        other_state: _,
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
        other_holds,
        other_serial,
        other_recorded,
        other_changed,
        other_writing,
        other_write,
        other_did_not_start,
        booted_is_default,
        startup,
        new_failures,
        other_healthy,
        other_problems,
        other_notes,
        encryption,
        hidden_settings_count,
    } = status;
    println!("Root {booted}, in use: {}", booted_words(*booted_state, *booted, *boot_default));
    println!("Root {other}, the other one: {}", other_words(status));
    println!("Booted root (locked, read-only): {booted}");
    let newest_saved = settings_saved.first().map(|s| s.name.as_str());
    match startup.as_str() {
        "starting" => println!(
            "Startup: root {booted} has not finished starting; it is not the boot default yet"
        ),
        "held_back" => {
            let hint = newest_saved
                .map(|name| format!(" If a setting change caused it, 'recab settings restore {name}' restores the settings from before that release."))
                .unwrap_or_default();
            println!(
                "Startup: root {booted} finished starting, but {} failed, which did not fail on the default root. It is not the boot default: the next start goes back to it. 'recab keep' keeps root {booted}.{hint}",
                new_failures.join(", ")
            );
        }
        "restarting" => println!("Startup: did not finish; restarting into the boot default"),
        "unknown" => println!("Startup: not reported at this boot"),
        word => println!("Startup: {}", word.replace('_', " ")),
    }
    if *booted_is_default == Some(false) {
        println!(
            "Root {booted} is not the boot default ('recab keep' makes it that)"
        );
    }
    match other_mount {
        Some(point) => println!("Other root (unlocked, read-write): {other}, mounted at {point}"),
        None => println!("Other root (unlocked): {other}, not mounted"),
    }
    match other_bootable {
        Some(true) => {}
        Some(false) => println!("Root {other} cannot be started: it has no complete boot entry"),
        None => println!(
            "Whether root {other} can be started is not known: only root can read the boot files"
        ),
    }
    match (boot_default, other_bootable) {
        (Some(slot), Some(_)) => println!("Boot default: {slot}"),
        (None, Some(_)) => println!("Boot default: neither root"),
        (Some(slot), None) => println!("Set as boot default: {slot}"),
        (None, None) => println!("Boot default: not known without root"),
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
        (None, Some(when)) if *other_bootable == Some(false) => println!(
            "Root {other} holds nothing recorded: a write into it began at {when} and was not recorded as finished"
        ),
        // Recipe wrote into a root recab has not recorded (a new
        // installation's other root) and finished.
        (None, Some(when)) if *other_bootable == Some(true) && other_writing.is_none() => println!(
            "Root {other}: what it holds is not recorded; a write into it was recorded as finished at {when}"
        ),
        _ => println!("Root {other}: nothing recorded about what it holds"),
    }
    if let Some(writing) = other_writing {
        let how = match other_write.as_ref().and_then(|write| write.running) {
            Some(true) => "is still running",
            Some(false) => "was interrupted; what it wrote stays, and running the same command again finishes it",
            None => "is not recorded as finished: it is still running, or it was interrupted; what it wrote stays, and running the same command again finishes it",
        };
        println!(
            "A Recipe write (process {}) into root {other} began at {} and {how}.",
            writing.pid, writing.since
        );
        if let Some(by) = &writing.by {
            println!("  The write: {by}");
        }
    }
    if let Some(tried) = other_did_not_start {
        println!("{}", did_not_start_text(tried, *other));
        if !tried.changed_since {
            if let Some(name) = newest_saved {
                println!(
                    "  If a setting change caused it or clashes after going back, 'recab settings restore {name}' restores the settings from before that release."
                );
            }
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
        // Nothing was checked; 'recab boot-other' checks before it starts it.
        None => {}
    }
    for note in other_notes {
        println!("  note: {note}");
    }
    if *other_changed {
        println!(
            "Root {other} was changed by hand since it was last recorded ('recab changes' says what it is)"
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
            println!("Settings in /etc: shared by both roots (stored in {upper})");
            if let Some(note) = settings_reason {
                println!("  {note}");
            }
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
    if matches!(startup.as_str(), "made_default" | "held_back") {
        if let Some(count) = *hidden_settings_count {
            if count > 0 {
                let word = if count == 1 { "setting hides" } else { "settings hide" };
                println!(
                    "{count} of your {word} files root {booted} ships ('recab settings hidden' lists them)."
                );
            }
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

/// The words under the letter of the booted root (`docs/states.md`).
fn booted_words(
    state: recab::BootedState,
    booted: recab::Slot,
    default: Option<recab::Slot>,
) -> String {
    let next = |start: &str| match default {
        Some(slot) if slot != booted => format!("{start} root {slot}"),
        _ => format!("{start} what this computer starts by default"),
    };
    match state {
        recab::BootedState::Restarting => next("Going back to"),
        recab::BootedState::Starting => "Still starting".to_string(),
        recab::BootedState::HeldBack => "Not everything started".to_string(),
        recab::BootedState::NotKept => match default {
            Some(_) => next("The next start uses"),
            None => "Neither root is started by default".to_string(),
        },
        recab::BootedState::Unknown | recab::BootedState::Kept => {
            "You are using this one".to_string()
        }
    }
}

/// The words under the letter of the other root (`docs/states.md`).
fn other_words(status: &Status) -> String {
    let changes = |slot: recab::Slot| {
        let own = status.changes.iter().filter(|change| change.root == slot);
        match own.count() {
            1 => "1 change".to_string(),
            count => format!("{count} changes"),
        }
    };
    let cut_off = || match status.other_write.as_ref().and_then(|write| write.running) {
        Some(_) => "Not finished".to_string(),
        None => "Not finished, or still being written".to_string(),
    };
    match status.other_state {
        recab::OtherState::BeingWritten => "Being written".to_string(),
        recab::OtherState::CopyCutOff | recab::OtherState::ChangeCutOff => cut_off(),
        recab::OtherState::CannotStart => "Cannot be started".to_string(),
        recab::OtherState::ShouldNotStart => "Should not be started".to_string(),
        recab::OtherState::DidNotStart => "Did not start well".to_string(),
        recab::OtherState::NotComparable => "Not compared".to_string(),
        recab::OtherState::BothChanged => format!("{} of its own", changes(status.other)),
        recab::OtherState::Ahead => changes(status.other),
        recab::OtherState::Behind => format!("Missing {}", changes(status.booted)),
        recab::OtherState::SameNotChecked => "Not looked for changes by hand".to_string(),
        recab::OtherState::Same => "No changes".to_string(),
    }
}

fn did_not_start_text(tried: &recab::DidNotStart, other: recab::Slot) -> String {
    let failed = match tried.failures.as_slice() {
        [] => String::new(),
        failures => format!(" ({})", failures.join(", ")),
    };
    let back = match tried.back_to {
        Some(slot) => format!("root {slot}"),
        None => "what it starts by default".to_string(),
    };
    let how = match tried.how.as_str() {
        "restarted" => format!("its start did not finish{failed}, and the computer restarted into {back}"),
        _ => format!("something failed{failed}, and the computer went back to {back} at the next start"),
    };
    let since = if tried.changed_since {
        " Something was written into it after that."
    } else {
        ""
    };
    format!("Root {other} did not start well at {}: {how}.{since}", tried.found_at)
}

fn relation_text(relation: recab::Relation, booted: recab::Slot, other: recab::Slot) -> String {
    match relation {
        recab::Relation::Same => format!("Roots {booted} and {other} have the same system"),
        recab::Relation::Ahead => format!("Root {other} has changes that root {booted} does not have yet"),
        recab::Relation::Behind => format!("Root {other} is behind root {booted}"),
        recab::Relation::Both => format!(
            "Roots {booted} and {other} each have changes the other lacks ('recab merge' brings them together in root {other})"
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

fn print_plan(plan: &recab::CopyPlan) {
    println!("Root {} becomes a copy of root {}.", plan.into, plan.from);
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
    if let Some(not_read) = &comparison.not_read {
        println!("{}", not_read.note);
    }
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

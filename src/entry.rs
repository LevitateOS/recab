//! What recab writes on the ESP, as text: the names of entries and kernel
//! directories, one boot entry (`loader/entries/*.conf`) and `loader.conf`.
//! One grammar for each, used by every reader and writer: a line's key is its
//! first word; blank lines and `#` comments are kept and never read.

use crate::Slot;

/// systemd-boot's loader configuration and entries, relative to the ESP (shared with `recupdate`).
pub use recboot::entry::{
    cmdline_root_text, key_value, loader_default, loader_with_default, ENTRIES_DIR, INITRD_FILE,
    KERNEL_FILE, LOADER_CONF,
};

/// Every root starts read-only. A mutable install remounts it writable
/// through fstab; an A/B root stays read-only.
const ROOT_OPTIONS: &[&str] = &["ro", "rootwait", "panic=10"];

/// Quiet, after [`ROOT_OPTIONS`]: a full boot log to a 115200-baud serial
/// console takes seconds of synchronous output. A `loglevel=` in the extra
/// options wins. The safe-graphics entry is the one without them, so one
/// entry shows the whole boot.
const QUIET_OPTIONS: &[&str] = recboot::entry::QUIET_OPTIONS;

/// Kernel options recab sets itself; caller-supplied extra options never
/// carry them.
const OWN_OPTIONS: &[&str] = &[
    "root=",
    "rootflags=",
    "rootfstype=",
    "init=",
    "rdinit=",
    "recab.",
    "rd.emergency=",
];

/// The kernel option that makes the installed initramfs reboot instead of
/// waiting at its emergency shell. An A/B root's entries carry it only while
/// the other root is the bootable boot default: a trial (one-time pick, or
/// a manual menu pick) that fails in the initramfs then reboots, and the
/// default starts. The default root's entries never carry it, so a real disk
/// problem there keeps the shell for repair.
pub const TRIAL_OPTION: &str = recinit::live::FAIL_REBOOT_OPTION;

/// An entry's (and its kernel directory's) name: `<prefix>-a` for an A/B
/// root, `<prefix>` for the one root of a mutable install.
pub fn layout_name(prefix: &str, slot: Option<Slot>) -> String {
    match slot {
        Some(slot) => format!("{prefix}-{}", slot.to_string().to_ascii_lowercase()),
        None => prefix.to_string(),
    }
}

/// The entry file of `layout_name`, in [`ENTRIES_DIR`].
pub(crate) fn entry_file(prefix: &str, slot: Option<Slot>) -> String {
    format!("{}.conf", layout_name(prefix, slot))
}

/// A root's entry file name in [`ENTRIES_DIR`] (`<prefix>-a.conf`).
pub fn entry_name(prefix: &str, slot: Slot) -> String {
    entry_file(prefix, Some(slot))
}

/// A root's second entry in [`ENTRIES_DIR`], which starts it with the
/// settings it ships (`<prefix>-a-shipped.conf`).
pub fn shipped_entry_name(prefix: &str, slot: Slot) -> String {
    format!("{}-shipped.conf", layout_name(prefix, Some(slot)))
}

/// A root's safe-graphics entry in [`ENTRIES_DIR`], which starts it with
/// `nomodeset` for displays that stay black otherwise
/// (`<prefix>-a-safe.conf`). It changes nothing else: the same kernel,
/// initramfs and settings as the normal entry.
pub fn safe_entry_name(prefix: &str, slot: Slot) -> String {
    format!("{}-safe.conf", layout_name(prefix, Some(slot)))
}

/// The title of a root's entry: `<OS> (root A)`, and for its second entry
/// `<OS> (root A, shipped settings)`.
pub(crate) fn slot_title(os: &str, slot: Slot, shipped: bool) -> String {
    if shipped {
        format!("{os} (root {slot}, shipped settings)")
    } else {
        format!("{os} (root {slot})")
    }
}

/// The title of a root's safe-graphics entry: `<OS> (root A, safe graphics)`.
pub(crate) fn safe_title(os: &str, slot: Slot) -> String {
    format!("{os} (root {slot}, safe graphics)")
}

/// The sort key of an A/B root's entries: every normal entry sorts before
/// every safe-graphics entry, and every safe-graphics entry before every
/// shipped-settings entry.
fn sort_key(prefix: &str, shipped: bool) -> String {
    if shipped {
        format!("{prefix}-shipped")
    } else {
        prefix.to_string()
    }
}

/// The sort key of an A/B root's safe-graphics entries.
fn safe_sort_key(prefix: &str) -> String {
    format!("{prefix}-safe")
}

/// The root an entry id names, as systemd-boot matches ids: with or without
/// `.conf`, in any case.
pub(crate) fn slot_of_entry(prefix: &str, id: &str) -> Option<Slot> {
    let id = id.trim().to_ascii_lowercase();
    let stem = id.strip_suffix(".conf").unwrap_or(&id);
    Slot::ALL
        .into_iter()
        .find(|slot| stem == layout_name(prefix, Some(*slot)))
}

/// A partition's PARTUUID as a `root=` names it, lower-cased.
fn root_partuuid(value: &str) -> Option<String> {
    let value = value.trim().trim_matches(['"', '\'']);
    ["PARTUUID=", "/dev/disk/by-partuuid/"]
        .iter()
        .find_map(|prefix| {
            (value.len() > prefix.len() && value[..prefix.len()].eq_ignore_ascii_case(prefix))
                .then(|| value[prefix.len()..].to_ascii_lowercase())
        })
}

/// The kernel command line's root partition, when it names one by PARTUUID.
pub(crate) fn cmdline_root(cmdline: &str) -> Option<String> {
    cmdline_root_text(cmdline).and_then(root_partuuid)
}

/// Caller-supplied kernel options without the ones recab sets itself.
pub(crate) fn extra_options(options: &str) -> String {
    options
        .split_whitespace()
        .filter(|o| {
            !matches!(*o, "ro" | "rw" | "rootwait")
                && !o.starts_with("panic=")
                && !OWN_OPTIONS.iter().any(|prefix| o.starts_with(prefix))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// One boot entry, as lines, so what recab does not edit stays as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    lines: Vec<String>,
}

impl Entry {
    pub fn parse(text: &str) -> Self {
        Self {
            lines: text.lines().map(str::to_string).collect(),
        }
    }

    /// A new entry: `title`, the kernel (and initramfs) in `dir` on the ESP,
    /// the root by `partuuid`, the root options and `extra`. An A/B root's
    /// entry also asks the initramfs for the locked boot.
    /// An A/B root's entry (`ab`) also gets the layout's sort key
    /// (`prefix`), and [`TRIAL_OPTION`] when `trial`.
    pub fn new(
        title: &str,
        dir: &str,
        initrd: bool,
        partuuid: &str,
        ab: Option<&str>,
        extra: &str,
        trial: bool,
    ) -> Self {
        let mut lines = vec![format!("title {title}")];
        if let Some(prefix) = ab {
            lines.push(format!("sort-key {}", sort_key(prefix, false)));
        }
        lines.push(format!("linux /{dir}/{KERNEL_FILE}"));
        if initrd {
            lines.push(format!("initrd /{dir}/{INITRD_FILE}"));
        }
        let extra = extra_options(extra);
        let mut options = vec![format!("root=PARTUUID={partuuid}")];
        // `extra` may be another entry's options: what it says about the
        // console output stays once, and a `loglevel=` of its own wins.
        options.extend(
            ROOT_OPTIONS
                .iter()
                .chain(QUIET_OPTIONS)
                .filter(|o| {
                    let word = o.split_inclusive('=').next().unwrap_or(o);
                    !extra
                        .split_whitespace()
                        .any(|e| e == **o || (word.ends_with('=') && e.starts_with(word)))
                })
                .map(|o| o.to_string()),
        );
        if ab.is_some() {
            options.push(recinit::installed::IMMUTABLE_OPTION.to_string());
        }
        options.extend(extra.split_whitespace().map(str::to_string));
        lines.push(format!("options {}", options.join(" ")));
        Self { lines }.with_trial(trial)
    }

    /// The entry carries [`TRIAL_OPTION`].
    pub fn is_trial(&self) -> bool {
        self.options().split_whitespace().any(|o| o == TRIAL_OPTION)
    }

    /// This entry with [`TRIAL_OPTION`] (`trial`) or without it: only the
    /// `options` lines change (joined into one), every other line stays as
    /// written. Any other `rd.emergency=` word is dropped.
    pub fn with_trial(&self, trial: bool) -> Self {
        let mut options = self
            .options()
            .split_whitespace()
            .filter(|o| !o.starts_with("rd.emergency="))
            .map(str::to_string)
            .collect::<Vec<_>>();
        if trial {
            options.push(TRIAL_OPTION.to_string());
        }
        let mut lines = Vec::new();
        let mut placed = false;
        for line in &self.lines {
            if key_value(line).is_some_and(|(key, _)| key == "options") {
                if !placed {
                    lines.push(format!("options {}", options.join(" ")));
                    placed = true;
                }
            } else {
                lines.push(line.clone());
            }
        }
        if !placed {
            lines.push(format!("options {}", options.join(" ")));
        }
        Self { lines }
    }

    /// The entry's `title` line.
    pub fn title(&self) -> Option<String> {
        recboot::entry::Entry::from_lines(self.lines.clone()).title()
    }

    /// This A/B root's entry as its normal entry (`shipped` false) or its
    /// shipped-settings entry: the title and sort key of that kind, and the
    /// kernel options with [`SETTINGS_TEMPORARY_OPTION`] only in the
    /// shipped one. The same kernel, initramfs and other options.
    ///
    /// [`SETTINGS_TEMPORARY_OPTION`]: recinit::installed::SETTINGS_TEMPORARY_OPTION
    pub fn as_kind(&self, title: &str, prefix: &str, shipped: bool) -> Self {
        use recinit::installed::SETTINGS_TEMPORARY_OPTION;
        let mut options = self
            .options()
            .split_whitespace()
            .filter(|o| *o != SETTINGS_TEMPORARY_OPTION)
            .map(str::to_string)
            .collect::<Vec<_>>();
        if shipped {
            options.push(SETTINGS_TEMPORARY_OPTION.to_string());
        }
        let mut lines = vec![
            format!("title {title}"),
            format!("sort-key {}", sort_key(prefix, shipped)),
        ];
        lines.extend(
            self.lines
                .iter()
                .filter(|line| {
                    !key_value(line)
                        .is_some_and(|(key, _)| matches!(key, "title" | "sort-key" | "options"))
                })
                .cloned(),
        );
        lines.push(format!("options {}", options.join(" ")));
        Self { lines }
    }

    /// This A/B root's entry as its safe-graphics entry: delegates to `recboot::entry`.
    pub fn as_safe(&self, title: &str, prefix: &str) -> Self {
        let safe = recboot::entry::Entry::from_lines(self.lines.clone())
            .as_safe(title, &safe_sort_key(prefix));
        Self {
            lines: safe.lines().to_vec(),
        }
    }

    pub fn render(&self) -> String {
        recboot::entry::Entry::from_lines(self.lines.clone()).render()
    }

    /// The kernel options, all `options` lines joined (as systemd-boot does).
    pub fn options(&self) -> String {
        recboot::entry::Entry::from_lines(self.lines.clone()).options()
    }

    /// The files the entry loads from the ESP, relative to it.
    pub fn boot_files(&self) -> Vec<String> {
        recboot::entry::Entry::from_lines(self.lines.clone()).boot_files()
    }

    /// The kernel and the initramfs the entry loads, relative to the ESP.
    pub fn kernel_and_initrd(&self) -> (Option<String>, Option<String>) {
        recboot::entry::Entry::from_lines(self.lines.clone()).kernel_and_initrd()
    }

    /// The PARTUUID of the root the entry boots, if it names one so.
    pub fn root_partuuid(&self) -> Option<String> {
        cmdline_root(&self.options())
    }
}

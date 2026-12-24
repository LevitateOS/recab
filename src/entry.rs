//! What recab writes on the ESP, as text: the names of entries and kernel
//! directories, one boot entry (`loader/entries/*.conf`) and `loader.conf`.
//! One grammar for each, used by every reader and writer: a line's key is its
//! first word; blank lines and `#` comments are kept and never read.

use crate::Slot;

/// systemd-boot's loader configuration and entries, relative to the ESP.
pub const LOADER_CONF: &str = "loader/loader.conf";
pub const ENTRIES_DIR: &str = "loader/entries";
/// The kernel and initramfs file names in an entry's directory on the ESP.
pub const KERNEL_FILE: &str = "vmlinuz";
pub const INITRD_FILE: &str = "initramfs.img";

/// Every root starts read-only. A mutable install remounts it writable
/// through fstab; an A/B root stays read-only.
/// `libahci.ignore_sss=1` skips staggered spin-up wait on SATA, and
/// `driver_async_probe` runs slow bus probes concurrently with userspace.
const ROOT_OPTIONS: &[&str] = &[
    "ro",
    "rootwait",
    "panic=10",
    "libahci.ignore_sss=1",
    "driver_async_probe=ahci,i8042,atkbd,psmouse,snd_hda_intel",
];

/// Quiet, after [`ROOT_OPTIONS`]: a full boot log to a 115200-baud serial
/// console takes seconds of synchronous output. A `loglevel=` in the extra
/// options wins. The safe-graphics entry is the one without them, so one
/// entry shows the whole boot.
const QUIET_OPTIONS: &[&str] = &["quiet", "loglevel=3"];

/// The keys whose value is a file the entry loads from the ESP.
const BOOT_FILE_KEYS: &[&str] = &["linux", "efi", "initrd", "devicetree"];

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

/// A line's key and value, or `None` for a blank line or a comment.
fn key_value(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    Some(
        line.split_once(char::is_whitespace)
            .map_or((line, ""), |(key, value)| (key, value.trim())),
    )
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

/// The raw `root=` of a command line (the kernel uses the last one).
pub(crate) fn cmdline_root_text(cmdline: &str) -> Option<&str> {
    cmdline
        .split_whitespace()
        .filter_map(|word| word.strip_prefix("root="))
        .next_back()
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
        self.values("title").next().map(str::to_string)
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

    /// This A/B root's entry as its safe-graphics entry: the safe title and
    /// sort key, and the kernel options with `nomodeset` (a `nomodeset`
    /// already there stays a single one) and without [`QUIET_OPTIONS`]. The
    /// same kernel, initramfs and other options, so it boots like the normal
    /// entry on any display.
    pub fn as_safe(&self, title: &str, prefix: &str) -> Self {
        use recinit::installed::SETTINGS_TEMPORARY_OPTION;
        let mut options = self
            .options()
            .split_whitespace()
            .filter(|o| {
                *o != SETTINGS_TEMPORARY_OPTION && *o != "nomodeset" && !QUIET_OPTIONS.contains(o)
            })
            .map(str::to_string)
            .collect::<Vec<_>>();
        options.push("nomodeset".to_string());
        let mut lines = vec![
            format!("title {title}"),
            format!("sort-key {}", safe_sort_key(prefix)),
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

    pub fn render(&self) -> String {
        self.lines.join("\n") + "\n"
    }

    fn values<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.lines
            .iter()
            .filter_map(move |line| key_value(line).filter(|(k, _)| *k == key).map(|(_, v)| v))
    }

    /// The kernel options, all `options` lines joined (as systemd-boot does).
    pub fn options(&self) -> String {
        self.values("options").collect::<Vec<_>>().join(" ")
    }

    /// The files the entry loads from the ESP, relative to it.
    pub fn boot_files(&self) -> Vec<String> {
        BOOT_FILE_KEYS
            .iter()
            .flat_map(|key| self.values(key))
            .filter_map(|v| v.split_whitespace().next())
            .map(|v| v.trim_start_matches('/').to_string())
            .collect()
    }

    /// The kernel and the initramfs the entry loads, relative to the ESP.
    pub fn kernel_and_initrd(&self) -> (Option<String>, Option<String>) {
        let first = |key| {
            self.values(key)
                .next()
                .and_then(|v| v.split_whitespace().next())
                .map(|v| v.trim_start_matches('/').to_string())
        };
        (first("linux"), first("initrd"))
    }

    /// The PARTUUID of the root the entry boots, if it names one so.
    pub fn root_partuuid(&self) -> Option<String> {
        cmdline_root(&self.options())
    }
}

/// loader.conf's default entry: systemd-boot uses the last `default` line.
pub(crate) fn loader_default(text: &str) -> Option<String> {
    text.lines()
        .filter_map(key_value)
        .filter(|(key, value)| *key == "default" && !value.is_empty())
        .map(|(_, value)| value.split_whitespace().next().unwrap_or(value).to_string())
        .next_back()
}

/// loader.conf with `entry` as its only `default`. A file recab creates
/// (`text` is `None`) also gets a menu timeout and the editor disabled; an
/// existing one keeps the operator's other settings.
pub(crate) fn loader_with_default(text: Option<&str>, entry: &str) -> String {
    let mut lines = vec![format!("default {entry}")];
    match text {
        Some(text) => lines.extend(
            text.lines()
                .filter(|line| !key_value(line).is_some_and(|(key, _)| key == "default"))
                .map(str::to_string),
        ),
        None => lines.extend(["timeout 0".to_string(), "editor 0".to_string()]),
    }
    lines.join("\n") + "\n"
}

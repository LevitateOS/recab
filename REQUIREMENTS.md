# recab Requirements

**Version:** 1.2.0

**Last Updated:** 2026-12-07

recab manages the two root filesystems of an A/B installation of LevitateOS
and AcornOS: root A and root B, two ext4 partitions. `/var` is a third,
shared, writable partition. This document is the whole contract. Nothing
outside it is part of recab.

## 1. The contract

**REQ-1. The booted root is locked.** At any moment the root that booted is
mounted read-only and its block device is set read-only. Its `/etc` is the
computer's settings (REQ-8): the initramfs mounts them over the root's own
`/etc`, which stays as the root ships it. Everything else in the root is the
system and stays locked.

**REQ-2. The other root is unlocked.** Its block device is writable and it is
mounted read-write at `/run/recab/other`. Changes to the system are made
there, by anyone with root. Recipe writes its system changes into it.

**REQ-3. Which root is locked follows only from which root booted.** Boot B
and B is locked, A unlocked; boot A and it reverses. No stored state decides
this.

**REQ-4. At installation the other root starts as a copy of the installed
system.** `recab init` copies root A to root B, writes both boot entries and
makes A the boot default.

**REQ-5. "Make the other root a copy of the booted root" is one standalone
action** (`recab copy`). It overwrites the other root with a fresh copy of the
booted one, including its boot files on the ESP. It works when the other root
is stale, damaged or cannot be mounted or read at all: then its filesystem is
created anew and filled. Anything written into the other root before is gone
afterwards.
- The booted root is read as it ships, at `/run/recab/booted` (a
  non-recursive, read-only bind of `/`), never at `/`, so this computer's
  settings are never copied into a root. Before every read recab checks in
  `/proc/self/mountinfo` that it is the root's own filesystem, read-only,
  with nothing mounted below it; when nothing is mounted there it binds it
  itself, and anything else mounted there is refused by name.
- First the guard: when `/var/lib/recab/other.json` says the other root
  holds a copy or an update and it was changed by hand since (its flag, or
  its fingerprint differs), the copy refuses (exit 21) before anything is
  planned, removed or recreated. `--discard-changes` overwrites it. A
  fingerprint difference while `writing` names another process is a Recipe
  write that was interrupted, not a hand change (every writer holds recab's
  lock, so no other write can be running): the copy goes on.
  When it holds the previous system, the copy says first that there is no previous
  system to start afterwards.
- Then everything is read and checked before anything is written. A problem
  with the booted root, or a copy that does not fit even a new filesystem on
  the other root's partition, leaves the other root as it was. A new
  filesystem is made only when the other root cannot be mounted or read, or
  what it holds stops the copy, or `--fresh` is given. What it holds stops
  the copy when something in it is in the way (found when planning, or when
  writing, after which the copy is made again once on the new filesystem) or
  when the copy does not fit into it as it is but fits a new filesystem.
- The other root's two boot entries are removed before the first write and
  written back as the last step, so a copy that did not finish cannot be
  started. Running `recab copy` again finishes it. After writing them recab
  checks that both exist and load files that are on the ESP.
- After the copy, the runtime policy (section 3) is applied to the other
  root; what cannot be applied is a warning, not a failure.
- Only the root filesystem is copied: every mount point of the running
  system (except the settings on `/etc`) and of the other root keeps its
  folder, and nothing below it is copied or removed.
- At the end `other.json` records that the other root holds a copy.

**REQ-6. The boot default is the root that last finished starting.**
- Starting the other root is a one-time pick: the person picks it in the boot
  menu, or `recab boot-other` sets it for the next boot.
- When a root finishes starting, it becomes the boot default
  (`recab started`, run once per boot by the `recab-started` service), and
  `other.json` records that the other root holds the previous system.
  `recab started` also writes the booted root's shipped-settings entry when
  it has none (and its normal entry when only that one is left), removes a
  shipped-settings entry whose normal entry is gone, and keeps the five
  newest folders in the settings' `set-aside/`.
- A boot from a shipped-settings entry (`recab.settings=temporary` on the
  kernel command line) is a recovery boot. There `recab started` only
  reports how startup ended (`recovery: true`, and the line "This boot uses
  the shipped settings (recovery); the boot default was not changed."). It
  does not change the boot default, record the previous system, write or
  remove boot entries, prune `set-aside/` or restart the machine.
- When it does not finish starting, the default is untouched, so the next boot
  starts the previous root. When startup ends in the init's emergency state or
  does not finish within 30 minutes, and the booted root is not the default,
  `recab started` restarts the machine, so the default starts. When the booted
  root is the default, it changes nothing. That is the only behaviour for a
  failed boot. A root that fails inside the initramfs waits at its emergency
  shell until someone restarts it.

**REQ-7. An update is a copy plus a release, started once** (`recab update`).
It runs as root, on A/B only. It installs the newest release into the other
root and picks the other root for the next boot only. Mutable installs use
`recupdate apply`. Nothing in it touches the booted root, its boot entry or
the boot default; REQ-6 decides what happens after the reboot.
- Before any program is started, it checks that the firmware's boot variables
  are writable and finds `recupdate` and `recipe` on `PATH`.
- Then `recupdate check --json` names the newest release. When its serial is
  not newer than the booted root's, nothing is touched and the run ends with
  exit 0, saying so (`up_to_date: true`); `--reinstall` goes on. When
  `other.json` says the other root holds that release from an update, it was
  not changed since (flag clear, fingerprint equal) and both its entries are
  there, only step 5 runs. Otherwise REQ-5's guard applies here, before step
  1 (`--discard-changes` overrides).
- After step 1 and before step 2, it saves a faithful copy of the stored
  settings (REQ-8) as `before-<serial>`; the two newest are kept. The
  account files are copied under the account locks: glibc's
  `/etc/.pwd.lock` (shadow-utils, LevitateOS; waited for at most 15
  seconds) and busybox's `/etc/group+`, `/etc/gshadow+`, `/etc/passwd+`
  and `/etc/shadow+` (AcornOS), which recab creates with `O_EXCL` in that
  order and removes afterwards. When one of those names stays taken for 3
  seconds, the update refuses and names the file; when no passwd, adduser,
  addgroup or deluser runs, removing it is the way forward.
- Before the other root or the ESP is written, it checks that recupdate
  fetched and verified the release (signature and manifest), and that
  `boot.tar.zst` matches the manifest's SHA-256 and holds exactly `vmlinuz`
  and `initramfs.img`. These checks write only the release cache
  (`/var/cache/recupdate/<serial>/`) and `/run/recab/boot-files/`. A failure
  here leaves the other root, its entry and the boot default as they were.
- Steps:
  1. fetch (`recupdate fetch`);
  2. REQ-5's copy, then the other root's entry is removed again;
  3. `recipe --system apply-release <folder>`, with the recab lock passed to
     it; then recab lists the settings that hide what the new root ships
     (`hidden_settings`) and applies the runtime policy to the other root;
  4. the other root's kernel, initramfs and entry, with the booted entry's
     kernel options;
  5. the one-time pick.
- From step 2 until step 4 the other root has no boot entry, so it cannot be
  started. A failure there ends with class `partial_update` (exit 22): the
  booted root, its boot entry and the boot default did not change; system
  accounts the release needs may already be added to this computer's
  settings. Running `recab update` or `recab copy` again overwrites it.
- After step 4 `other.json` records that the other root holds the update
  and its serial.
- The whole run holds the recab lock.
- recab reads three environment variables: `PATH`, to find `recupdate` and
  `recipe`, `RECUPDATE_CACHE_DIR`, the folder recupdate fetches into, and
  `RECAB_LOCK_FD`, a lock passed down (section 3). It
  runs both programs by the paths it found, names those paths in the step 1
  and step 3 lines, and passes them its environment unchanged. No variable
  names a program for recab.

**REQ-8. `/etc` is the computer's settings, shared by both roots.** The
installed initramfs mounts an overlay on `/etc` whose upper is
`/var/lib/recab/etc/upper`, so a setting saved on one root is there on the
other and survives every copy and update. The root's own `/etc` is what it
ships; recab reads it at `/run/recab/booted/etc`.
- recab never writes the upper while it is mounted. The next boot applies
  what `recab settings reset PATH...` (set these aside, so the root's own
  files show) and `recab settings restore before-<serial>` (bring back the
  settings `recab update` saved; the current ones are set aside) write into
  `requests`. `restore` asks first; without a terminal it needs `--yes`.
- Each A/B root has a second boot entry that starts it with the settings it
  ships plus the stored account files (`recab.settings=temporary`): the way
  back when a setting breaks both roots. It is never the default and never
  the one-time pick.
- `recab status` says how this boot's settings are (`shared`, `temporary`,
  `locked` with the reason), what the boot set aside (a set-aside fstab with
  the way forward), the saved settings and the pending requests.
- `recab compare` and `recab update` list the settings that hide what a
  root ships: files with other content, removals, opaque folders.
- Recipe brackets its writes into the other root with `recab other-check`
  (before; marks a hand change, never refuses, records `writing`) and
  `recab other-written` (after; records the fingerprint, keeps the mark,
  clears `writing`), both under the recab lock. When `other-check` finds a
  difference while `writing` names a process that is gone, it prints "A
  Recipe write into root B was interrupted (started <time>); what it wrote
  stays, and 'recab copy' overwrites it." and does not mark a hand change.
- When the next boot sets a path aside and its name in the set-aside folder
  is taken, the boot uses `<name>.1`, `<name>.2`, ... and lists that name;
  it never stops the boot. `recab settings reset` drops a path below
  another requested one (that request covers it).

## 2. Commands

| Command | What it does |
|---|---|
| `recab status [--json]` | The booted root, the other root, where it is mounted and whether it can be started, the boot default, any one-time pick. |
| `recab copy [--discard-changes] [--fresh]` | REQ-5. |
| `recab update [--reinstall] [--discard-changes]` | REQ-7. |
| `recab settings reset PATH...` | REQ-8: at the next boot, these settings (relative to `/etc`, or absolute below it) go back to what the root ships. |
| `recab settings restore before-<serial> [--yes]` | REQ-8: at the next boot, the settings saved before that update come back. |
| `recab other-check [--pid N]` | Recipe, before its first write into the other root: mark it changed by hand when it differs from the record; record `writing` with pid N (default: recab's parent process, the Recipe that runs it). |
| `recab other-written` | Recipe, after its last write into the other root: record its fingerprint. |
| `recab boot-other [--cancel]` | Pick the other root for the next boot only, or clear the pick. |
| `recab started` | REQ-6: wait for startup; when it finished and the booted root is not the default, make it the default; when it did not finish, restart into the default. On a recovery boot (shipped settings) it only reports. |
| `recab compare [--roots RUNNING OTHER]` | How alike the two roots are, and the settings that hide what the booted root ships; reads only. With `--roots`, two system trees mounted at those paths instead of this computer's two roots. |
| `recab health` | How startup ended; reads only. |
| `recab init` | Set up an installed system (REQ-4), or the one entry of a mutable install. It refuses an initramfs that is not recinit's installed init for this boot protocol. |
| `recab verify-installation` | Check an installation before the installer finishes. |
| `recab install-unit` | Write the `recab-started` service and the locked root's runtime policy into a package tree. |

Global flags:

| Flag | What it does |
|---|---|
| `--json` | Print the result as JSON (below). |
| `--machine-events` | Also print `started`, `finished` and `failed` JSON lines on stderr (`docs/event.schema.json`); stdout stays the command's result. Not with `compare --roots`. |

With `--json` every command prints its result as one JSON object, except
`update`, which prints the JSON lines of `docs/release-engineering.md` §10 on
stdout, ending in `done` or `failed`. A failure is also one JSON error on
stderr. Exit codes are stable per error class (13 permission, 20 firmware or
profile unavailable, 21 refused, 22 partly done).

## 3. Layout

- Each root has its own `etc/fstab` (its root read-only, the shared `/var`)
  and its root marker `usr/lib/recab/immutable` (three fields):
  `<A|B> PARTUUID=<var> PARTUUID=<other root>`. `copy` writes them right for
  the root it copies into.
- The ESP holds systemd-boot, `loader/loader.conf`, one kernel directory per
  root (`<id>-a`, `<id>-b`) and two entries per root: `<id>-a.conf`
  (title `<OS> (root A)`, `sort-key <id>`) and `<id>-a-shipped.conf` (title
  `<OS> (root A, shipped settings)`, `sort-key <id>-shipped`, the same
  kernel, initramfs and options plus `recab.settings=temporary`). A root's
  two entries are removed together (the normal one first) and written
  together (the normal one last). The entries of A and B are the same apart
  from the root they boot.
- The boot default lives in the boot loader: loader.conf's `default` and
  systemd-boot's `LoaderEntryDefault` variable, kept naming the same entry.
  loader.conf is written first; when the firmware refuses the variable, the
  variable is removed so loader.conf decides. The one-time pick is
  `LoaderEntryOneShot`.
- recab's files on the shared `/var`:
  - `/var/lib/recab/installation.json`: the partitions of root A and root B.
  - `/var/lib/recab/other.json`: what the other root holds
    (`schema_version`, `slot`, `holds`: `copy`, `update`, `previous`, or
    null while it is being overwritten; `serial`, `written`, `fingerprint`,
    `changed_by_hand`, and `writing`: `{"pid": N, "since": "<RFC 3339>"}`
    while a Recipe write runs, absent otherwise; set by `other-check`,
    cleared by `other-written`, `copy`, `update` and `started`). Written by recab only, under its lock, by rename, and
    read back after writing; fields it does not know are kept. The
    fingerprint is one `stat` pass over the other root's own filesystem:
    each node's path, kind, size, inode number, change time, mode and owner.
  - `/var/lib/recab/etc/`: the settings (REQ-8): `upper/` and `work/` (the
    overlay's), `set-aside/<boot id>/` (what a boot moved out of the upper,
    listed in `.recab-moved`), `before-<serial>/` (saved by `update`) and
    `requests` (lines `reset <path>` and `restore before-<serial>`, applied
    by the next boot).
- On `/run`: `/run/recab/booted` (the bare booted root), `/run/recab/settings`
  (written by the initramfs: `shared`, `temporary` or `locked`, and a second
  line with the reason or a note), `/run/recab/boot-files/` (`update`: the
  unpacked kernel and initramfs, removed when the run ends). `update` reads
  the release folder recupdate fetched into (`/var/cache/recupdate/<serial>/`,
  or under `$RECUPDATE_CACHE_DIR`).
- The recab lock, `/run/lock/recab.lock`, is held by every writer of the
  other root, recab or Recipe. A holder writes `<pid> <started-at> <command>`
  into it, which a waiting process prints. It passes the lock to one child
  as descriptor 9 with `RECAB_LOCK_FD=9`; the child takes it when that
  descriptor is the lock file, closes it on exec again and never unlocks it.
- The runtime policy of a locked root, written by `install-unit` and `init`
  and applied to the other root by every `copy` and `update`: the `mtab` and
  `resolv.conf` links, the NetworkManager drop-in, and drop-ins that skip
  `systemd-remount-fs`, `systemd-update-done`, `systemd-firstboot`,
  `ldconfig` and `systemd-hwdb-update`. Files recab wrote earlier and no
  longer writes (the drop-ins for `systemd-sysusers` and `sshd-keygen@`, the
  `# recab immutable clock` block in OpenRC's `conf.d/hwclock`) are removed
  when their text is recab's, and left and named otherwise.

## 4. Boot

The installed initramfs (recinit) does REQ-1 and REQ-2 on an entry with
`recab.immutable`: it refuses `rootflags=rw`, sets the booted root's device
read-only and mounts it read-only, mounts the shared `/var` and the binds,
binds the bare root at `/run/recab/booted`, applies the settings `requests`,
sets aside or removes what always comes from the root, mounts the settings
overlay on `/etc` (only after the bind) and writes `/run/recab/settings`,
then makes the other root's device writable and mounts it read-write at
`/run/recab/other`. A problem with the settings never stops the boot: `/etc`
then stays the root's own, read-only (`locked`). Its filesystem check may take at most 60 seconds. Anything
wrong with the other root never stops the boot.

## 5. Mutable installs

A mutable install has one root and no A/B. recab is in the base of both OSes
(`/usr/bin/recab`), so a mutable install has the program too, together with
the Recab app's program; it has no `recab-started` service, no root marker
(`usr/lib/recab/immutable`), no `/var/lib/recab/installation.json` and no
Recab app launcher. recab decides whether a system is A/B by that marker,
never by whether `/usr/bin/recab` exists. `/etc` there is the one writable
root's, so REQ-8 does not apply.

On a mutable install every A/B command (`status`, `copy`, `update`,
`boot-other`, `started`, `compare` without `--roots`, `settings`,
`other-check`, `other-written`) refuses (exit 21): it says this is not an
A/B system and names the way forward: change `/etc` directly, update with
`recupdate apply`. `recab init --mode mutable` is what the installer runs to
write that root's one entry. The `update` scenario checks both modes after an
update from a published release.

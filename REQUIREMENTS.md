# recab Requirements

**Version:** 2.1.0

**Last Updated:** 2026-12-29

recab manages the two root filesystems of an A/B installation of LevitateOS,
EmberOS and AcornOS: root A and root B, two ext4 partitions. `/var` is a third,
shared, writable partition. This document is the whole contract. Nothing
outside it is part of recab.

**The rule**

1. The booted root is locked. The other root is just open: no gate, no
   warning and no pause when it is changed, by hand or by Recipe.
2. "Copy the booted root to the other" is one action, at any time.
3. A copy is exact, and asks before it erases what only the other root has. A
   merge, as Git does it, keeps what the other root has of its own.
   Only when both roots changed the same thing differently it asks which one
   to keep. Two versions of a program are no such thing: the newer one stays.
4. There is one warning: when the other root is started and lacks changes of
   the booted one.
5. recab tracks what was installed through Recipe and what was changed by
   hand.

## 1. The contract

**REQ-1. The booted root is locked.** At any moment the root that booted is
mounted read-only and its block device is set read-only. Its `/etc` is the
computer's settings (REQ-8): the initramfs mounts them over the root's own
`/etc`, which stays as the root ships it. Everything else in the root is the
system and stays locked.

**REQ-2. The other root is unlocked.** Its block device is writable and it is
mounted read-write at `/run/recab/other`. Changes to the system are made
there, by anyone with root, at any time. Recipe writes its system changes
into it.

**REQ-3. Which root is locked follows only from which root booted.** Boot B
and B is locked, A unlocked; boot A and it reverses. No stored state decides
this.

**REQ-4. At installation the other root starts as a copy of the installed
system.** `recab init` copies root A to root B, writes the boot entries and
makes A the boot default. Root A's entries are plain; root B's carry the
trial option (REQ-6). The finished copy is the first base (REQ-10).
- Before it saves its record or writes anything, it checks that the
  partition given as root B is root B of this install. Structure (recpart's
  shared check, which `recsetup plan` also runs): on root A's disk, GPT type
  Linux filesystem, root A's size. Content, one of: the record on `/var`
  already names it (a retried init); no signature at all; an ext4 whose top
  level holds only an empty `lost+found`; an ext4 whose slot marker names
  slot B with root A as its other root. Anything else is refused (exit 21),
  naming what is there and the partitions that would fit. A filesystem is
  created on root B only when it was blank or the empty ext4.
  `--slot-b-erase <PARTUUID>` (exactly root B's PARTUUID) uses it whatever it
  holds; a wrong PARTUUID is refused.
- `/boot` must be the ESP: mounted, vfat, GPT type
  `c12a7328-f81f-11d2-ba4b-00a0c93ec93b` (or MBR type `0xef`).
  `--esp-type-any` accepts a vfat `/boot` of another type.
- Before it writes anything there, the ESP must have room for all init puts on
  it: each root's kernel and initramfs (one root on a mutable install), the
  loader and its fallback copy, and the entries. A file that is there already
  needs its room only while it is replaced.
- On an encrypted install root A, root B and `/var` are one LUKS2 container
  each, and the ESP is never encrypted. Root A, root B and `/var` must all be
  encrypted or all plain; a mix is refused, naming what each is. When they
  are encrypted, init requires `--disk-key` (the file recpart made), checks
  that the key opens all three containers (`cryptsetup open
  --test-passphrase --key-slot 2`), and writes it to
  `usr/lib/recab/disk.key` (0400) in root A before the copy, so root B gets
  it too. It also requires the installed initramfs to carry the unlock step
  (`# recinit-luks2-v1` in its `/init` and `usr/sbin/cryptsetup` in the
  archive), unless `--allow-initramfs-without-unlock` is given. An encrypted
  root B is opened with the disk key before it is read; a header it cannot
  open is refused with the `luksAddKey` way forward, a damaged one with the
  `luksFormat` way forward. The slot marker still names the partitions, and
  fstab names an encrypted root and `/var` by their mappings
  (`/dev/mapper/luks-<partuuid>`).
- The boot loader is recboot's (section 3): systemd-boot from the installed
  root into `EFI/<ID>/`, and into the fallback `EFI/BOOT/BOOT<ARCH>.EFI` when
  that is absent or this OS's. Another system's fallback is left as it is,
  unless `--take-fallback` moves it aside (`BOOT<ARCH>.EFI.<ID>-saved`). When
  this machine's firmware variables cannot be written, or no firmware entry
  can name the ESP (it is on an MBR disk, for example), and the fallback is
  another system's, init refuses before writing anything: nothing would start
  this OS. Otherwise, with writable variables and an ESP on GPT, init writes
  the firmware boot entries (`Boot####`, this OS's loader and its previous
  copy) and puts them first in `BootOrder`, unless this machine runs its own
  A/B installation.

**REQ-5. "Copy the booted root to the other" is one action**
(`recab copy`), and it is exact: the other root becomes the booted one, its boot
files on the ESP included. `recab merge` is the same copy with what the other
root had of its own put back: programs installed, updated or removed there, and
files changed by hand.

`recab copy`:
- When it erases something only the other root has (REQ-10), a release that
  waits there included, it lists it and asks once. The same when recab cannot
  tell what the other root has of its own. When nothing is lost it asks nothing.
- `--yes` copies without asking, for an agent or a script. Without `--yes`, and
  without a terminal or with `--json` or `--machine-events`, nothing is written:
  it refuses (exit 21), names `--yes` and `recab merge`, and the error and the
  `failed` line carry the list under `loss`.
- `--dry-run` prints that list (`docs/copy-loss.schema.json`).
- `--fresh` does not look at the other root and does not ask: its filesystem is
  made anew, whatever is in it. That is the way out of one that is damaged. It
  also removes what an unfinished merge had saved.
- A root that cannot be mounted or read at all is left as it is, naming
  `--fresh`.

`recab merge`:
- Something both roots changed differently is a clash. recab never picks:
  without an answer for each, nothing is written, and the merge refuses (exit
  21) and lists them. `--take A|B ID` answers one, with the ID `package:NAME`
  or `file:/PATH`. With `--json` the error carries the whole plan under
  `plan`, and so does the `failed` line of `--machine-events`. `--dry-run`
  prints the plan (`docs/copy-plan.schema.json`): what is copied, put back and
  clashes, and for small text files everyone may read the lines that differ.
  File contents are never merged.
- A program both roots only moved forward since the last copy (or that neither
  had then) is no clash: the newer version is taken, whichever root has it. The
  plan names it once, as the root with the newer version has it, with the older
  one in `newer_than`. It stays a clash when one root removed it, when either
  version is not newer than the one at the last copy, when the two have the same
  version number, when their order is not certain, and when a file of it was
  changed by hand in the booted root (REQ-11). The order is certain when the
  first parts that differ are numbers at the same place (`2.0.9` before
  `2.0.15`), or when one version goes on with `.` and a number (`1.2` before
  `1.2.1`); not for `1.2` and `1.2-rc1`, letters, or a date beside a plain
  version. The release (`base`) is not such a program. `--take` can still name
  the program: then that root's version is taken.
- When recab cannot tell what the other root has of its own, that is one clash
  with the ID `root`: there is no base (REQ-10) and the roots differ, the
  other root's receipt is gone or cannot be read, or a Recipe write into it did
  not finish. `--take <booted root> root` overwrites it, as `recab copy` does. A
  root that cannot be mounted or read at all is left as it is, naming
  `recab copy --fresh`.
- A release that waits in the other root is no change of its own. The merge
  drops it, says so in one line and names `recab update`, which puts it in
  again.

A copy or merge that was cut off is finished by running it again. REQ-11 says
how it is made.

**REQ-6. The boot default is the root that last
finished starting.**
- Starting the other root is a one-time pick: the person picks it in the boot
  menu, or `recab boot-other` sets it for the next boot.
- The trial option: an A/B entry carries `rd.emergency=reboot` only while the
  other root is the bootable boot default. The default root's entries never
  carry it; with no bootable A/B default (the default names another system's
  entry, or its files are missing) both roots' entries stay plain, so the
  entry systemd-boot falls back to keeps its emergency shell. A root that
  fails inside the initramfs on a trial (root not found, fsck failure,
  kernel and initramfs releases differ, no slot marker, no init) prints its
  error, syncs and restarts; the one-time pick is used up, so the default
  starts. Without the option the initramfs stops at its emergency shell and
  says how to start the default and how to repair the root.
- When a root finishes starting (`recab started`, run once per boot by the
  `recab-started` service, which does nothing without the root marker) on
  the boot default, its failed services are recorded as the last good start
  (`/var/lib/recab/last-good.json`): the norm later trials are judged by.
  On OpenRC `localmount` counts as failed when a local filesystem that
  `/etc/fstab` mounts is not mounted (not one marked `noauto`, `nofail` or
  `_netdev`).
- When a root finishes starting and is not the default, its failed services
  are compared with the last good start of the default root (usable when
  its slot is the default slot and its init is this one; else the start is
  judged by finishing alone). Nothing new failed: it becomes the default in
  three durable steps (its entries lose the trial option, the default
  changes, the other root's entries get it), the baseline is written, and
  `other.json` records that the other root holds the previous system.
  Something new failed (an unreadable failed list counts as one): it is held
  back. It stays running, nothing changes and nothing restarts; the next
  start goes back to the default. The line "recab: root B finished starting,
  but X failed, which started on root A. Root B stays running until the next
  start, which goes back to root A. To keep root B, run 'recab keep'." goes to
  the journal. A service that needs hardware this computer does not have can
  hold an update back; run `recab keep` if the rest works.
- When a root did not start well (it is held back, or `started` restarts the
  machine, below), `started` writes `/var/lib/recab/fell-back.json` (0644,
  durable): which root, which one it goes back to, whether at the next start
  or by restarting now, and what newly failed (for a restart: what had failed
  when startup ended, on OpenRC with the services still starting when the time
  ran out). It is on disk before the
  restart is asked for. A failure to write it is a warning and never stops
  the fall back. It stays, as the last such event, until the next one
  replaces it, or until `recab keep` keeps the root it names in the same
  start.
- `recab keep` makes the booted root the default now, with the same three
  steps, whatever startup said, and ends a held-back start. It writes the
  baseline when startup has finished; while startup runs it marks the boot
  kept and `started` writes the baseline when startup ends, without judging.
  For a root held back at this start it also removes `fell-back.json`.
- When startup ends in the init's emergency state or does not finish within
  30 minutes, and the booted root is not the default, `recab started`
  restarts the machine when a root or another system's entry is set to start
  by default. With no default to go to it stays, saying "no other root or
  system is set to start by default, so the machine stays here for repair.
  'recab copy' from a working root, or start the live medium." When the
  booted root is the default, it changes nothing.
- Every boot, whatever the verdict, `recab started` puts the entries in
  order: it writes the booted root's shipped-settings entry when it has none
  (and its normal entry when only that one is left), removes a
  shipped-settings entry whose normal entry is gone, sets the trial option by
  the rule above, keeps the five newest folders in the settings'
  `set-aside/`, and runs the other root's checks (REQ-9) once.
- `/run/recab/started.json` holds this boot's verdict: `starting` while
  `started` waits, then `default`, `made_default`, `held_back`, `restarting`
  or `inconclusive`. When `started` ends in `made_default` or `held_back`, it
  also counts settings in `/var/lib/recab/etc/upper` that hide files the
  booted root ships (`hidden_settings_count`, count only so no `/etc` paths
  leak to non-root callers) and logs the paths to the journal. `recab status`
  reads it (`startup`, `new_failures`, `hidden_settings_count`).
- A boot from a shipped-settings entry (`recab.settings=temporary` on the
  kernel command line) is a recovery boot. There `recab started` only
  reports how startup ended (`recovery: true`, and the line "This boot uses
  the shipped settings (recovery); the boot default was not changed."). It
  does not change the boot default or the baseline, record the previous
  system, write or remove boot entries, prune `set-aside/` or restart the
  machine.
- Not covered: a kernel that hangs without panicking, before the initramfs
  runs, needs a power cycle; only a hardware watchdog would cover that.

**REQ-7. An update is a merge plus a release, started once** (`recab update`).
It runs as root, on A/B only. It installs the newest release into the other
root and picks the other root for the next boot only. Mutable installs use
`recupdate apply`. Nothing in it touches the booted root, its boot entry or
the boot default; REQ-6 decides what happens after the reboot.
- Before any program is started, it finds `recupdate` and `recipe` on
  `PATH`.
- Then `recupdate check --json` names the release to install in `available`:
  a newer one, or the booted root's own while that is only partly installed
  there (`available.unfinished` names the packages still of the release
  before; a `note` says so). Without one nothing is touched and the run ends
  with exit 0, saying so (`up_to_date: true`); `--reinstall` goes on. When
  `other.json` says the other root holds that release from an update, it was
  not changed since (flag clear, fingerprint equal) and both its entries are
  there, only step 5 runs (not with `--reinstall` or `--fresh`). Otherwise both roots are compared before step 1,
  and a clash without an answer ends the run there (REQ-5; `--take` as in
  `merge`, `--fresh` as in `copy`). They are compared again after the download.
- After step 1 and before step 2, it saves a faithful copy of the stored
  settings (REQ-8) as `before-<serial>`; the two newest are kept (and one a
  pending `restore` names), and a re-run for the same serial keeps the first
  snapshot. The
  copy is flushed to disk before it gets its name. The
  account files are copied under the account locks: glibc's
  `/etc/.pwd.lock` (shadow-utils, LevitateOS and EmberOS; waited for at most 15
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
  After the fetch it checks the ESP has room for the new boot files (twice
  their size plus room for the entries): without room it refuses with the
  way forward before step 2, changing nothing.
- On an encrypted install it refuses a release whose initramfs cannot
  unlock an encrypted root (no unlock step or `cryptsetup`) before anything
  is written, unless `--allow-initramfs-without-unlock` is given: the other
  root would not boot.
- Steps:
  1. fetch (`recupdate fetch --json --serial <N>`, passing `--stop-on-stdin-close` when armed; reads `folder` from `done`; retries once with `--full` if Recipe reports `RECUPDATE_TAIL_MISMATCH`);
  2. the copy of `recab merge` (REQ-5, REQ-11), without its last files, its
     boot entries and its record: the programs the other root had of its own
     are back before the release, which updates those it has recipes for. The
     base (REQ-10) is written here, so the release counts as a change of the
     other root;
  3. `recipe --system apply-release <folder>`, with the recab lock passed to
     it; then the files changed by hand in the other root are put back
     (Recipe refuses to replace such a file), and recab lists the settings that
     hide what the new root ships (`hidden_settings`) and applies the runtime
     policy to the other root;
  4. the other root's kernel, initramfs and entry, with the booted entry's
     kernel options;
  5. the other root's checks (REQ-9), then the one-time pick. A problem found
     ends with `partial_update`. When the firmware variables cannot be
     written here, the root is not picked: the `done` line says
     `next_boot: "choose-in-menu"` with the boot-menu way in `menu`
     (otherwise `next_boot: "picked"`).
- From the first write of step 2 until step 4 the other root has no boot entry,
  so it cannot be started. A failure there ends with class `partial_update`
  (exit 22): the booted root, its boot entry and the boot default did not change; system
  accounts the release needs may already be added to this computer's
  settings. Running `recab update` or `recab merge` again begins again with the
  copy; what the other root had of its own stays saved until it is done.
- After step 3 the release's own recab writes the runtime policy and its
  services into the other root (its `install-unit`), so a release with a newer
  recab brings that one's files. When it cannot, this recab writes its own and
  says so.
- After step 4 `other.json` records that the other root holds the update
  and its serial.
- The whole run holds the recab lock.
- recab reads three environment variables: `PATH`, to find `recupdate` and
  `recipe`, `RECUPDATE_CACHE_DIR`, the folder recupdate fetches into, and
  `RECAB_LOCK_FD`, a lock passed down (section 3). `recab enter` additionally
  forwards `TERM` and `LANG` into the entered environment when set.
  It runs both programs by the paths it found, names those paths in the step 1
  and step 3 lines, and passes them its environment unchanged. No variable
  names a program for recab.

**REQ-8. `/etc` is the computer's settings, shared by both roots.** The
installed initramfs mounts an overlay on `/etc` whose upper is
`/var/lib/recab/etc/upper`, so a setting saved on one root is there on the
other and survives every copy and update. The root's own `/etc` is what it
ships; recab reads it at `/run/recab/booted/etc`.
- recab never writes the upper while it is mounted. The next boot applies
  what `recab settings reset PATH...` (set these aside, so the root's own
  files show) and `recab settings restore NAME` (bring back saved settings,
  `before-<serial>` or `saved-<UTC time>`; the saved copy stays, so it can be
  used again, and the current ones are set aside) write into
  `requests`. `restore` asks first; without a terminal it needs `--yes`.
- `recab settings save` copies the stored upper as `saved-<UTC time>` (digits
  YYYYMMDDHHMMSS), so that a change can be given up without an update. The
  copy is made as `update`'s is (REQ-7: faithful, the account files under the
  account locks), flushed to disk before it gets its name, under the recab
  lock. A second save in the same second returns the first. The 5 newest save
  points are kept; one a pending `restore` names is never removed. Removing
  save points never touches `before-<serial>`, and `update` never removes a
  save point. On a boot whose settings are `temporary` or `locked`, and
  without a stored upper, nothing is saved: it ends with exit 0, `name` null
  and a note saying why. `--json` prints `docs/settings-saved.schema.json`
  (`schema_version`, `name`, `path`, `notes`).
- Each A/B root has a second boot entry that starts it with the settings it
  ships plus the stored account files (`recab.settings=temporary`): the way
  back when a setting breaks both roots. It is never the default and never
  the one-time pick.
- `recab status` says how this boot's settings are (`shared`, `temporary`,
  `locked` with the reason), what the boot set aside (a set-aside fstab with
  the way forward), the saved settings (`settings_saved`, and the save points
  in `settings_save_points`: `name`, `path`, `saved_at`, newest first) and the
  pending requests.
- `recab compare` and `recab update` list the settings that hide what a
  root ships: files with other content, removals, opaque folders.
- Recipe brackets its writes into the other root with `recab other-check`
  (before; marks a hand change, records `writing` with the command in `by`,
  removes the cached checks) and
  `recab other-written` (after; records the fingerprint, keeps the mark,
  clears `writing`), both under the recab lock. They only
  record. When `other-check` finds a
  difference while `writing` names a process that is gone, it prints "A
  Recipe write into root B was interrupted (started <time>); what it wrote
  stays; this change finishes it first." and does not mark a hand change.
- When the next boot sets a path aside and its name in the set-aside folder
  is taken, the boot uses `<name>.1`, `<name>.2`, ... and lists that name;
  it never stops the boot. `recab settings reset` drops a path below
  another requested one (that request covers it).

**REQ-9. `recab boot-other` looks before it picks the other root.**
- The other root's checks, cheapest first: mounted, else `e2fsck -n` on it
  (at most 30 seconds; a timeout has its own text); its slot marker names the
  other slot, this machine's `/var` and the booted root; its `/sbin/init`
  resolves inside it to an executable file; `other.json`, if there, can be read and has no `writing` and
  no `overwriting`. Only `boot-other`, update step 5 and `started` run them, under the lock, and cache the result for this boot in
  `/run/recab/other-health.json`; `copy`, `update` and `other-check` remove
  that file when they begin writing. `status` only reads it
  (`other_healthy`, `other_problems`, `other_notes`).
- `boot-other` refuses when a check finds a problem, listing each with the
  way forward; `--unchecked` picks anyway. A missing entry or boot file
  still refuses: there is nothing to start. When the firmware variables
  cannot be written it fails with class `backend_unavailable` (exit 20) and
  says how to pick the root in the boot menu.
- The one warning: `boot-other` refuses (exit 21) when the other root lacks
  changes the booted one has (REQ-10, after the full comparison). A program it
  has in a newer version is none it lacks (REQ-10). It lists them
  and names `recab merge` and `--older`, which starts that root all the same.
  `--older` skips only this, and `--unchecked` does not cover it. The automatic
  way back and the boot menu never ask.

**REQ-10. recab knows
which root changed what since they were last the same.** The last finished copy is the base. A difference from the base
belongs to the root that has it.
- The base is `/var/lib/recab/base.json` and a manifest beside it (section
  3): the receipt, the account names, and of both roots every file with its
  kind, mode, owner, size, times, content hash, link, extended attributes,
  inode number and change time, taken after the runtime policy. It names
  roots by letter, so it stays valid when the roots swap. A file whose inode
  number and change time are as recorded is not read again; every other file
  is, so a change that keeps size and modification time is found.
- `recab compare` uses the hashes of the manifest in the same way, each root
  its own. It reads a file again also when it changed less than 2 seconds
  before the base was written (a change right after may have the same times)
  or when the manifest has another hash for it in the other root. Without a
  base, or with a manifest that cannot be read, it reads every file. The
  answer says how many files were not read (`not_read`, with a `note` for a
  person or an agent), in the text too; it is absent when every file was.
  Damage on the disk changes no time, so it does not show in those files.
  `recab compare --read-all` reads every file of both roots: a damaged file
  then differs from the same file in the other root. What Linux still holds of
  a file in memory is not read from the disk.
- `copy`, `update` (at its copy) and `init` write it. The manifest is on disk before `base.json` names it, and a copy that
  did not finish keeps the old base. A file somebody changes in the other root
  while it is copied, after the copy was verified, is in the base as it was
  copied: the copy says so, `status` does not call it checked, and the next
  check lists it as changed by hand.
- The relation is `same`, `ahead` (only the other root has changes),
  `behind` (only the booted root has), `both` or `unknown`. A change both
  roots made alike is none, and neither is the older version of a program both
  only moved forward (REQ-5): the root beside it has the newer one.
- A change is a program (by the receipts), the release (the entry `base`,
  with the programs it updated counted in it) or a file changed by hand. A
  file is not changed by hand when a program that changed explains it: it is
  as that program's receipt says, or it went with that program; a line in an
  account file is explained by the account a program brought. Never listed:
  the lines recab writes itself in the root's `/etc/fstab` (a line someone
  adds is listed), the root's marker, the runtime policy, the receipt and
  Recipe's own files, `ld.so.cache`, modification times alone, and mount
  points. Programs' files in `/usr/lib/recipe/profile` are listed as any other.
- Without a base (an installation made before recab wrote one) the relation is `same`
  when nothing differs, else `unknown`. The next copy writes a base.
- recab before 0.4.0 wrote no base. After an update it made, the relation is
  `behind` all the same, once the new root became the boot default:
  - The proof: the last record (`other.json`) is an older recab's and says that
    the booted root is an update to the release it holds; and no file or folder
    of the other root has a change time after the moment that update saved the
    settings (`etc/before-<serial>/`), which was right before it copied. Until
    the restart that root was locked, so it still is what was copied. A change
    from before the update is in both roots.
  - `started` and `keep` look at this when they record the previous system, in
    the same `stat` pass that takes the fingerprint, and note it there
    (`as_copied`). From then on `status` says `behind`.
  - The base is made from the other root the first time both roots are read:
    by `started` after its verdict is written, at the lowest priority, or
    earlier by `copy` or `changes`. Only when the fingerprint
    is still the recorded one after the read. Cut off, the next one does it.
  - Without that proof the relation stays `unknown`, and nothing is called
    `behind`: the other root was written before `started` recorded it, no
    settings were saved, the clock was behind at this start, or the record is
    another one, as on a computer that already runs the update by default.
    `recab copy` then asks its one question, and starts the record.
- An older recab that runs again (its root was started) leaves the base as it
  is. After a copy or update it makes, the base says nothing any more and is
  removed.
- `recab changes` reads both roots and gives the whole answer. Four or more
  hand changes in one folder are one `files` entry with their number and
  paths. The answer is kept in `/run/recab/changes.json` until the next check
  or restart, with a mark of the other root: how many journal transactions its
  ext4 has committed since it was mounted. The mark is taken before the root is
  read, so what is written during the check counts as written after it.
- `copy`, `update` and `boot-other` never use the kept answer. They read both
  roots again.
- `recab status` reads no root in full. `by_hand_checked: true` promises that
  `changes` names every file changed by hand: both roots were read in this
  boot (or the other root was just made a copy) and nothing was written to the
  other root since. Status syncs that root first, so a file saved a moment ago
  counts too. The kept answer is then given again.
- `by_hand_checked` is `false` after any write to the other root, whoever made
  it: a hand edit, Recipe, a new attribute, or a write that changed nothing in
  the end. It is `false` too when that cannot be told: no check this boot, the
  other root is not mounted, was mounted again since, has no journal, or its
  disk takes longer than 2 seconds to write what is in memory. Then `changes`
  gives the programs and the release from the receipts, plus the files the
  last check of this boot named; files changed by hand since are missing, so
  `same` then speaks of programs only. `recab changes` looks.
- Reading the other root is no write: recab's mount of it is `noatime`, and
  every check makes the mount at `/run/recab/other` so. Not seen: a write to
  the partition itself, past its filesystem.
- `relation_note` in `recab status` says why a relation cannot be told, with the way forward.
  `unfinished` says what did not finish in the other root: `copy` (or an
  update), `recipe`, or null.
- `recab changes --json` also carries `status`, all that `recab status --json`
  prints, taken after the check: one call as root tells a front end
  everything. When the other root is not whole or cannot be mounted there is
  nothing to compare: the answer has `by_hand_checked: false`, the reason in
  `note` and in `relation_note` of `status`, and exit 0. An error while
  reading a root is still an error.

**REQ-11. How the copy is made.** The booted root is never written.
- The booted root is read as it ships, at `/run/recab/booted` (a
  non-recursive, read-only bind of `/`), never at `/`, so this computer's
  settings are never copied into a root. Before every read recab checks in
  `/proc/self/mountinfo` that it is the root's own filesystem, read-only,
  with nothing mounted below it; when nothing is mounted there it binds it
  itself, and anything else mounted there is refused by name.
- What one root changed is taken. What both changed alike stays. Recipe never
  writes over a program's file that was changed by hand, so that is a clash
  too: the other root updated, removed or installed a program, and the booted
  root has a file of it changed, removed or added by hand. It is one question,
  `package:NAME`, and both sides name such files. The other root's answer gives
  the booted root's files up in the copy, before Recipe runs; the booted root's
  answer drops the program's change. Not a question: a file in `/etc` changed
  by hand. Recipe keeps it, and puts the program's new version beside it as
  `.recipe-new`. Nor a file of the image that no package owns, when it has the
  image's time, the mode and owner the program gives it, and is as the last
  copy left it: the program's version takes its place.
- Recipe leaves out of a signed update some files that the root does not have.
  So where a file gives way to one of a signed update, the other root's version
  is put there before Recipe runs, not only cleared away.
- When there is something to put back, the plan, the other root's receipt and
  the contents of its changed files are saved first in `/var/lib/recab/combine/`
  (0700, files 0600), each checked against its hash, when `/var` has the room.
  `other.json` says `overwriting: merge` only right before the other root's
  entries are removed (below): from there the plan counts. A run that ends
  before that leaves the other root and its record as they were; the next copy
  looks at both roots again and replaces or removes the folder, as does
  `started`. From there on the root stays `overwriting`, also when the booted
  root becomes the boot default, until a copy or update finishes it.
- A file that differs in the other root from what was decided from ends the
  copy before anything in that root is written; run it again.
- Then everything is read and checked before the other root is written. A
  problem with the booted root, or a copy that does not fit even a new
  filesystem on the other root's partition, leaves the other root as it was. A
  new filesystem is made only when the other root cannot be mounted or read
  (while a cut-off copy is finished), or what it holds stops the copy, or
  `--fresh` is given. It cannot be read when its filesystem or disk reports the
  damage; a stop asked while reading, a file that changed meanwhile or a
  failure of recab itself is not that: the copy ends and the other root is
  left as it was. What it holds stops the copy when something in it is in the
  way (found when planning, or when writing, after which the copy is made again
  once on the new filesystem) or when the copy does not fit into it as it is
  but fits a new filesystem. A filesystem that is not this installation's ext4
  (a reformatted root B keeps its PARTUUID, so blkid may show another type
  there) is never reformatted without `--fresh`: the copy refuses, naming what
  it holds and the way forward, before anything is removed or written.
- Before the other root's entries go, the ESP must have room for the boot
  files (twice their size plus room for the entries): otherwise the copy
  refuses with the fact and the way forward, before anything is removed or
  written.
- The other root's three boot entries are removed before the first write and
  written back as the last step, so a copy that did not finish cannot be
  started. After writing them recab checks that they exist and load files that
  are on the ESP. Any failure after the entries were removed ends with class
  `partial_update` (exit 22) and names the command to run again. A failure
  before that keeps its class.
- After the copy, the runtime policy (section 3) is applied to the other
  root and recab's own service is written there; what cannot be applied is
  a warning, not a failure. Then the copy is written as the new base (REQ-10),
  so what is put back counts as the other root's.
- Only the root filesystem is copied: every mount point of the running
  system (except the settings on `/etc`) and of the other root keeps its
  folder, and nothing below it is copied or removed.
- Putting back: the settings (`etc/`) that belong to no returning program,
  `recipe replay` for the programs, with the recab lock passed to it, then every
  saved file and removal.
- Then the boot entries, `other.json` (the other root holds a copy), and last
  the saved folder is removed.
- A merge that was stopped, cut off or failed once the other root's entries were
  being removed is finished by the next merge or update from the saved plan, without asking
  again. A program that cannot be put back is named (exit 22), and
  `--take <booted root> package:NAME` leaves it out.
- On an encrypted install the other root is opened with this root's disk
  key (`usr/lib/recab/disk.key`, `--key-slot 2`) before it is read, and
  never prompts: when the key does not open it, the copy refuses with the
  `luksAddKey` way forward. Its filesystem is made inside the open mapping,
  never over the LUKS header (a container passed as a filesystem is
  refused); the header and its keyslots stay. Its fstab names it by its
  mapping.

**REQ-12. `recab status` names one state of each root.** `booted_state` and
`other_state` are one word each, from the tables in `docs/states.md`: the
first row that fits. Every front end shows these and combines no facts of its
own.
- `booted_state`: `restarting`, `starting`, `held_back`, `not_kept`, `unknown`
  or `kept`. The boot default is always `kept`, also while it starts: the
  others are about a root that is not the default, or, for an account that
  cannot read the default, about what `startup` says.
- `other_state`: `being_written`, `copy_cut_off`, `change_cut_off`,
  `cannot_start`, `should_not_start`, `did_not_start`, `not_comparable`,
  `both_changed`, `ahead`, `behind`, `same_not_checked` or `same`.
- They are worked out at every call from the facts in the same answer, and
  saved nowhere. When the other root's record changes while `status` reads,
  it reads again, at most twice, so that the facts are of one moment.
- They refuse nothing, ask nothing and start nothing.
- `other_write` is the copy, update or Recipe change that began writing into
  the other root and is not recorded as finished: `what`, `since`, `by`, for an
  update the `release`, and `running`. `status` takes no lock. The writer's
  process is in `other.json` with its number, its start in the kernel's count
  and the boot id; it is `running: true` only while that very process runs.
  `running` is null, and nothing says it was cut off, when that cannot be
  told: the account may not see the process, it is another process namespace,
  or a recab before 0.5.0 wrote the record. The state is then `copy_cut_off`
  or `change_cut_off`.
- `other_did_not_start` is the last start of the other root that did not go
  well (`fell-back.json`): `found_at`, `failures`, `how`, `back_to` and
  `changed_since`. It is gone when that root has started well since, or was
  kept. The state is `did_not_start` while `changed_since` is false.
- `changed_since` follows from the order of the writes, never from a clock.
  Every copy, update and Recipe change notes it when it begins. A change by
  hand is noted when recab looks: `started` notes the other root's
  fingerprint after a start that went back, and later starts and every full
  comparison (REQ-10) compare with it. `fell-back.json` itself is not changed
  for this: others read it as news.

## 2. Commands

| Command | What it does |
|---|---|
| `recab status [--json]` | The state of each root (REQ-12), which its text begins with. The booted root, the other root, where it is mounted and whether it can be started, the boot default, any one-time pick, this boot's startup verdict and the other root's cached checks. `encryption` is `luks2` on an encrypted install, else `none`. It answers for every account. The boot files are readable by root alone: for another account `other_bootable` is null, `boot_default` is the root the firmware's `LoaderEntryDefault` names (set as default; whether it can start is not checked) or null when that does not say, and `booted_is_default` is null when `boot_default` is unknown. |
| `recab changes` | REQ-10: what each root has of its own since the last copy, files changed by hand included; reads only. |
| `recab copy [--dry-run] [--yes] [--fresh]` | REQ-5: make the other root an exact copy of the booted one; it asks before it erases what only the other root has. `--yes`: without asking. `--fresh`: on a new filesystem, without looking or asking. |
| `recab merge [--dry-run] [--take A\|B ID]...` | REQ-5: copy the booted root to the other one, which keeps its own changes. |
| `recab update [--take A\|B ID]... [--reinstall] [--fresh] [--allow-initramfs-without-unlock]` | REQ-7. |
| `recab passphrase [--recovery-key] [--stdin] [--short-passphrase]` | Change the passphrase (or, with `--recovery-key`, the recovery key) of root A, root B and `/var` together, authorized by the disk key. It asks for the current passphrase or recovery key (checked against the booted root) and the new one twice; slots are killed and re-added (authorized by the disk key in slot 2), with the new one in a spare slot (30 for the passphrase, 31 for the recovery key) while the old slot is replaced, so the old or the new one opens each partition at every step. A passphrase change that stops half way is finished by running it again with the same new passphrase; a rerun skips partitions that already take it. A recovery-key change that stops is run again too and makes a new key, which replaces the one shown before. On a plain install it refuses. |
| `recab settings hidden [--root booted\|other]` | REQ-8: list settings in `/var/lib/recab/etc/upper` that hide files shipped by the booted or other root (reads only the upper and that root's shipped `/etc`; does not compare both roots in full). |
| `recab settings reset PATH...` | REQ-8: at the next boot, these settings (relative to `/etc`, or absolute below it) go back to what the root ships. |
| `recab settings save` | REQ-8: save the settings as they are now, as `saved-<UTC time>`. |
| `recab settings restore NAME [--yes]` | REQ-8: at the next boot, saved settings come back: `before-<serial>` (before that update) or `saved-<UTC time>`. |
| `recab other-check [--pid N] [--by COMMAND]` | Recipe, before its first write into the other root: mark it changed by hand when it differs from the record; record `writing` with pid N (default: recab's parent process, the Recipe that runs it) and `by` (default: that process's command line). |
| `recab other-written` | Recipe, after its last write into the other root: record its fingerprint. |
| `recab boot-other [--cancel] [--unchecked] [--older]` | Pick the other root for the next boot only after its checks (REQ-9), or clear the pick. |
| `recab keep` | REQ-6: make the booted root the boot default now; ends a trial or a held-back start. |
| `recab started` | REQ-6: wait for startup; finished with nothing new failing on a root that is not the default: make it the default; something new failed: hold it back; did not finish: restart into the default when there is one. On a recovery boot (shipped settings) it only reports. |
| `recab enter [--read-only] [--net] [-- COMMAND [ARGS...]]` | Run a shell (`/bin/bash` if executable, else `/bin/sh`) or command inside the already-mounted other root (`/run/recab/other`) in a private mount namespace (`CLONE_NEWNS`, `MS_REC \| MS_PRIVATE`) so all mounts vanish on exit. Binds `/dev`, `/proc`, `/sys` (RO), mounts fresh tmpfs `/run` and `/tmp`, leaves the root's shipped `/etc` untouched, and does not mount `/var` or `/home`. Forwards `TERM` and `LANG` when set. `--net` binds host `/etc/resolv.conf` RO (into `/run/NetworkManager/resolv.conf` when `etc/resolv.conf` symlinks there). Writable by default: holds the recab lock, sets `HISTFILE=/dev/null` and `LESSHISTFILE=-`, and invalidates cached checks and `fell-back-since` only when the ext4 journal mark moved. `--read-only` takes no lock and remounts the private bind read-only. Does not take `--json`, `--machine-events` or `--stop-on-stdin-close`. |
| `recab compare [--read-all] [--roots RUNNING OTHER]` | How alike the two roots are, and the settings that hide what the booted root ships; reads only. A file that is as the last copy left it is not read again (REQ-10); with `--read-all` every file is. With `--roots`, two system trees mounted at those paths instead of this computer's two roots, every file read. |
| `recab health` | How startup ended; reads only. |
| `recab init [--slot-b-erase PARTUUID] [--take-fallback] [--esp-type-any] [--disk-key FILE] [--allow-initramfs-without-unlock]` | Set up an installed system (REQ-4), or the one entry of a mutable install. It refuses an initramfs that is not recinit's installed init for this boot protocol. |
| `recab verify-installation` | Check an installation before the installer finishes: both roots and their boot entries with A the default, each root's slot marker, and on an encrypted install that both roots hold the same disk key, the key opens `/var` and the other root, and both fstabs name their mappings. |
| `recab install-unit` | Write the `recab-started` service, enabled, and the locked root's runtime policy into a package tree. |

Global flags:

| Flag | What it does |
|---|---|
| `--json` | Print the result as JSON (below). |
| `--machine-events` | Also print `started`, `finished` and `failed` JSON lines on stderr (`docs/event.schema.json`); stdout stays the command's result. `copy`, `changes` and `compare` add `plan`, `step`, `output` and `done` lines, which the schema does not describe: it covers the `started`, `finished` and `failed` lines. Not with `compare --roots`. |
| `--stop-on-stdin-close` | `copy`, `update`, `changes` and `compare` stop at their next safe point when their standard input closes (how a front end stops a run through the root helper); only with `--machine-events` or `--json`. A stop fails with the `stopped` class. |

With `--json` every command prints its result as one JSON object
(`docs/*.schema.json`), except `init`, `passphrase` and `install-unit`, which
have no JSON result (their output on success is as without the flag), and
`update`, which prints JSON lines on stdout
(`docs/update.schema.json`: `step`, `note`, `hidden_settings`, `progress`
with `source`, ending in `done` or `failed` with `class` and `code`). A failure is also one JSON error on
stderr (`docs/error.schema.json`; with clashes it has the merge's `plan`, and when `copy` would erase something its `loss`). Exit codes are stable per error class (13 permission, 20 firmware or
profile unavailable, 21 refused, 22 partly done, 23 stopped: the window that
started the change asked it to stop).

## 3. Layout

- Each root has its own `etc/fstab` (its root read-only, the shared `/var`)
  and its root marker `usr/lib/recab/immutable` (three fields):
  `<A|B> PARTUUID=<var> PARTUUID=<other root>`. `copy` writes them right for
  the root it copies into. An encrypted root's fstab names its mapping
  (`/dev/mapper/luks-<partuuid>`), never the LUKS container.
- An encrypted install keeps `usr/lib/recab/disk.key` (0400) in both roots:
  the key that opens `/var` and the other root without a passphrase. `init`
  writes it, `copy` carries it, and Recipe never touches `usr/lib/recab/`.
- The ESP is mounted private (`umask=0077`; `copy` rewrites a 1.0 root's
  `fmask=0022,dmask=0022` line). It holds systemd-boot, owned by recboot:
  `EFI/<ID>/systemd-boot<arch>.efi`, its previous copy `.previous`, and the
  fallback `EFI/BOOT/BOOT<ARCH>.EFI` when that is this OS's. recboot puts a
  newer loader from the booted root there only after a proven boot
  (`recboot refresh --after-boot`, the `recboot-refresh` service). The ESP
  further holds `loader/loader.conf`, one kernel directory per
  root (`<id>-a`, `<id>-b`) and three entries per root: `<id>-a.conf`
  (title `<OS> (root A)`, `sort-key <id>`), `<id>-a-safe.conf` (title
  `<OS> (root A, safe graphics)`, `sort-key <id>-safe`, the same kernel,
  initramfs and options plus `nomodeset` and without `quiet loglevel=3`) and `<id>-a-shipped.conf` (title
  `<OS> (root A, shipped settings)`, `sort-key <id>-shipped`, the same
  kernel, initramfs and options plus `recab.settings=temporary`). A root's
  three entries are removed together (the normal one first) and written
  together (the normal one last). The entries of A and B are the same apart
  from the root they boot, apart from the trial option `rd.emergency=reboot`
  (REQ-6).
- The boot default lives in the boot loader: loader.conf's `default` and
  systemd-boot's `LoaderEntryDefault` variable, kept naming the same entry.
  Writing loader.conf adds `editor 0` (the boot menu's option editor off)
  where it has no `editor` line; an `editor` line is left as it is.
  loader.conf is written first; when the firmware refuses the variable, the
  variable is removed so loader.conf decides. When the variables cannot be
  written here at all and `LoaderEntryDefault` names another entry, it still
  wins over loader.conf: changing the default then writes nothing (both keep
  naming the same entry) and ends with class `partial_update` (exit 22) and
  the way forward (make efivarfs writable,
  then `recab keep`); `started` records the start as `inconclusive`, and the
  other root's entries get the trial option only once the booted root really
  is the default. The one-time pick is
  `LoaderEntryOneShot`.
- recab's files on the shared `/var`:
  - `/var/lib/recab/installation.json`: the partitions of root A and root B.
  - `/var/lib/recab/other.json`: what the other root holds
    (`schema_version`, `slot`, `holds`: `copy`, `update`, `previous`, or
    null while it is being overwritten; `serial`, `written`, `fingerprint`,
    `changed_by_hand`, `overwriting`: `copy`, or `merge`
    (REQ-11) from before the first write until the
    root is whole, absent otherwise; and `writing`: `{"pid": N, "since": "<RFC 3339>",
    "by": "<command>"}` while a Recipe write runs, absent otherwise; set by `other-check`,
    cleared by `other-written`, `copy`, `update` and `started`; `writer` and
    `overwriter`: the process behind `writing` and `overwriting`, the second
    with when it began and an update's release (REQ-12); `recorded`:
    `written` again, which an older recab does not change; and `as_copied`
    (REQ-10), absent when false). Written by recab only, under its lock, by rename, and
    read back after writing; fields it does not know are kept. The
    fingerprint is one `stat` pass over the other root's own filesystem:
    each node's path, kind, size, inode number, change time, mode and owner.
  - `/var/lib/recab/base.json` (0644): the last common state (REQ-10):
    `schema_version`, `id`, `time`, `packages` (name to `version` and
    `digest`), `release` (its serial),
    and, only after an update by an older recab (REQ-10), `program` (which
    recab the updated root had).
    `base-<id>.json.zst` (0600) is its manifest; only the one `base.json` names
    is kept.
  - `/var/lib/recab/combine/` (0700): what an unfinished copy saved
    (REQ-11; Recipe keeps the recipes it needs while there is something in it): `plan.json`, `receipt.json`, `recipe-plan.json` and `files/`.
  - `/var/lib/recab/last-good.json`: the last good start of the default
    root (`schema_version`, `slot`, `boot_id`, `init`, `failed`, `at`),
    written by `started` and `keep` under the lock.
  - `/var/lib/recab/fell-back.json` (0644): the last time a root did not
    start well (`schema_version`, `root`, `back_to`: a root, or null when the
    default is no root, `how`: `next_start` or `restarted`, `boot_id`,
    `found_at`, `failures`: the new failures, or for `restarted` what had
    failed or was still starting, empty when none). Written by
    `started`, removed by `keep` (REQ-6), under the lock.
  - `/var/lib/recab/fell-back-since.json` (0644): what became of that root
    after it (REQ-12): `schema_version`, `boot_id` (the one in
    `fell-back.json`; with another one it says nothing), `changed`,
    `started_well` and `fingerprint`. Written under the lock.
  - `/var/lib/recab/etc/`: the settings (REQ-8): `upper/` and `work/` (the
    overlay's), `set-aside/<boot id>/` (what a boot moved out of the upper,
    listed in `.recab-moved`), `before-<serial>/` (saved by `update`),
    `saved-<UTC time>/` (saved by `settings save`) and `requests` (lines
    `reset <path>` and `restore <name>`, applied by the next boot).
- On `/run`: `/run/recab/booted` (the bare booted root), `/run/recab/settings`
  (written by the initramfs: `shared`, `temporary` or `locked`, and a second
  line with the reason or a note), `/run/recab/boot-files/` (`update`: the
  unpacked kernel and initramfs, removed when the run ends),
`/run/recab/started.json` (this boot's startup verdict, REQ-6),
`/run/recab/other-health.json` (the other root's checks of this boot, REQ-9)
  and `/run/recab/changes.json` (the last full comparison, REQ-10). `update` reads
  the release folder recupdate fetched into (`/var/cache/recupdate/<serial>/`,
  or under `$RECUPDATE_CACHE_DIR`).
- The recab lock, `/run/lock/recab.lock`, is held by every writer of the
  other root, recab or Recipe. Only root can read and write it, so no
  other account can hold it. A holder writes `<pid> <started-at> <command>`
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
- Built-in on-disk layout migrations live in `src/migrate.rs` as an
  idempotent, detect-from-disk table (no separate applied-migrations state
  file): rewriting 1.0 ESP options to `umask=0077` (`esp-private-umask`),
  removing retired runtime policy files when unchanged
  (`retired-runtime-policy`), and seeding `base.json` after an update by a
  recab before 0.4.0 (`seed-initial-base`).
- recab's own service (`recab-started`) is written by `install-unit` and, into the other root, by every `copy` and
  `update`. So a root gets a newer recab's files with the first copy or update
  after that recab arrived. No release carries them, because a mutable install
  must not have them. A root that has them beside one that does not is no
  difference: `changes` never lists what recab itself wrote there, `compare`
  lists it under `own`. A service file somebody changed is listed.

## 4. Boot

The installed initramfs (recinit) does REQ-1 and REQ-2 on an entry with
`recab.immutable`: it refuses `rootflags=rw`, sets the booted root's device
read-only and mounts it read-only, mounts the shared `/var` and the binds,
binds the bare root at `/run/recab/booted`, applies the settings `requests`,
sets aside or removes what always comes from the root, mounts the settings
overlay on `/etc` (only after the bind) and writes `/run/recab/settings`,
then makes the other root's device writable and mounts it read-write at
`/run/recab/other`. A problem with the settings never stops the boot: `/etc`
then stays the root's own, read-only (`locked`). The other root's filesystem
check may take at most 60 seconds. Anything wrong with the other root never stops
the boot.

## 5. Mutable installs

A mutable install has one root and no A/B. recab is in the base of all three OSes
(`/usr/bin/recab`), so a mutable install has the program too, together with
the Recab app's program; it runs nothing of it: no `recab-started` service
(which would also do nothing without the root marker), no root marker
(`usr/lib/recab/immutable`), no `/var/lib/recab/installation.json` and no
Recab app launcher. recab decides whether a system is A/B by that marker,
never by whether `/usr/bin/recab` exists. `/etc` there is the one writable
root's, so REQ-8 does not apply.

On a mutable install every A/B command (`status`, `changes`, `copy`,
`update`, `boot-other`, `keep`, `started`, `compare` without `--roots`, `settings`,
`other-check`, `other-written`) refuses (exit 21): it says this is not an
A/B system and names the way forward: change `/etc` directly, update with
`recupdate apply`. `recab init --mode mutable` is what the installer runs to
write that root's one entry. The `update` scenario checks both modes after an
update from a published release.

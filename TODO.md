# TODO: keep the two roots from drifting apart

Nothing here is built. [REQUIREMENTS.md](REQUIREMENTS.md) is still the contract.

## What the owner wants

The booted root (A) is locked, the other (B) unlocked. Make changes in B and
restart into B. The owner's words (2026-12-22):

> "Does it work? good then either 1) copy B into A or 2) wait until B is
> settled in a little before moving it to A or 3) move B to A at the last
> moment."

> "There needs to be SOME warning if the user wants to boot into the other boot
> partition before it has been synced with the current working boot
> partition... there needs to be some git merge mechanism or something.. or a
> git rebase"

## What happens today

- The booted root is read-only, so it gains no changes while it runs.
- The roots part ways like this. B holds changes Y and is booted. Then
  something writes X into A before A was made a copy of B. Now A is the old
  base + X and B is the old base + Y. Starting A loses Y until B starts again.
- `boot-other` checks only whether the other root can start (`boot_other` in
  `src/ab.rs`, `check_other` in `src/proven.rs`). A hand change is only a note.
- `other-check` refuses only by the write rule (`other_check` in
  `src/other_record.rs`).
- `holds: previous` is known. `copy_locked` says the previous system will be
  gone. Nothing uses it to warn about starting it or writing into it.
- Recipe prints one line when the other root lacks a package name the running
  root has (`change` and `missing_in_other` in recipe's `system_route.rs`).
  It does not compare versions.
- `guard` in `src/other_record.rs` checks for hand changes only when the record
  says `copy` or `update`. With `previous`, `copy` and `update` overwrite hand
  changes without refusing.
- Recipe already puts wiped changes back. It keeps what it wrote into the other
  root in `/var/lib/recipe/other-root.json` until a booted root holds it.
  After a copy, its next system command writes those changes again (`settle`).
  So X above survives a copy if Recipe made it, and is lost if made by hand.
- That replay asks nothing. If B changed the same package as X, X's install or
  remove is applied over B's choice. It also means a copy does not drop a
  recorded change: Recipe writes it again.

If every change started from a fresh copy, there would be nothing to combine.
So the suggested default is option 3: copy right before the next change.
Combining is for writes that went around that: by hand, or with the copy
skipped.

## 1. Record the last common point (the base)

- **What.** When a copy finishes, write on the shared `/var`: an id, the time,
  the receipt's packages (name, version, recipe digest) and a manifest of
  path -> content hash and metadata. Git calls this the merge base.
- **Why.** Without it we can see that the roots differ, not who changed what.
- **How.** A new file beside `other.json`; that one only describes the current
  other root and is ignored after the roots swap. `copy_locked` already takes
  an inventory of the booted root, so store that. Root-only: it hashes files
  such as the disk key. Allow for the files that differ per root and for the
  runtime policy applied after the copy. `init` records the first base.
- **Update.** An update is a copy plus a release. Record the base at the copy,
  before the release, so the release counts as the other root's own change.
- **Open.** What to report on a system that has no base yet. Whether a copy
  that stopped half way keeps the old base (it should not count).
- **Changes.** REQ-4, REQ-5, REQ-7 and the files list in section 3.

## 2. Say how the roots relate in `recab status --json`

- **What.** One of: same, other ahead, other behind, both changed, unknown.
  Plus what each side has that the other lacks: packages by name and version
  first, loose files (changed outside Recipe) second.
- **Why.** The warning, the copy choice and the app all need it.
- **How.** Compare both receipts (`usr/lib/recipe/system.json`, one file in
  each root) with the base. Do not read the whole other root. Changes Recipe
  still has to write again are not in either receipt, so list them too.
  Loose files come from stored facts only (`changed_by_hand`, this boot's
  cached notes) and are otherwise "not checked". The full file comparison
  stays in `recab compare`. Raise the status schema version.
- **Open.** How to find hand changes the booted root brought with it from when
  it was unlocked: one metadata pass against the base in `recab started`?
  What status says when the other root is not mounted.
- **Changes.** Section 2 (`status`). No numbered REQ covers its fields.

## 3. Warn before starting a root that is missing something

- **What.** `boot-other` refuses when the other root lacks something the booted
  root has. It lists it and the ways on: copy, or combine first. A flag starts
  the older one on purpose, because going back is what A/B is for.
- **Why.** Today the loss shows only after the reboot.
- **How.** Exit 21, from the relation in item 2. Never block the automatic
  fallback or the boot menu.
- **Open.** The flag's name, and whether `--unchecked` also covers it (better
  not). The check cannot run in the boot menu. A static "(older)" in the
  entry's title could hint at it; titles are only as fresh as their last write.
- **Changes.** REQ-9 (`boot-other`). A title hint also changes section 3.

## 4. Choose when to copy after a good start

- **What.** A stored choice: now, after N days, or right before the next change.
- **Why.** These are the owner's three options.
- **How.** "Right before the next change" means `recab update` (which already
  copies first) or Recipe's bracket makes the copy. Recipe must ask for it
  before it reads the other root's receipt. `other-check` is too late: Recipe
  has planned the write by then.
- Copy by itself only when the other root is behind. When it is ahead, leave it.
  When both changed, or hand changes cannot be ruled out, refuse and point to
  combine. This needs item 1: today `previous` passes the guard.
- Never while the booted root is not the boot default (REQ-9).
- Say that the copy ends the way back to the old system.
- **Open.** Who runs "after N days"; recab has no timer, only `recab started`
  once per boot. Where the choice is stored. Which command sets it.
- **Changes.** REQ-5, REQ-9, the `other-check` text under REQ-8, section 2.

## 5. `recab combine` (name open)

- **What.** A rebase, not a file merge. Take the other root's own changes since
  the base, copy the booted root over it, put those changes back on top.
- **Why.** To lose nothing when both roots changed. The booted root is locked
  and never touched, so a bad result costs nothing.
- **How.** Packages go back through Recipe, which already replays changes from
  `other-root.json`. The receipts say what changed; the record says how to
  produce it.
- Changed on one side only: take it.
- Same change on both: nothing to do.
- Both changed the same package or file differently: ask. Never choose
  silently. Never write conflict markers into system files.
- `--dry-run --json` gives the plan. `--take booted|other NAME` answers a clash.
- Loose files: keep their content aside on `/var` before the copy, then place
  them by the same three-way rule using the base's hashes. A removal counts as
  a change.
- Interrupted run: the other root has no boot entry until the last step, as
  with `copy`. The plan and the saved files stay on `/var`, so a rerun
  finishes. `copy` and `update` must not discard them silently.
- The shared `/etc` settings are outside all of this. Each root's own `etc/`
  underneath is part of the root and is included.
- **Also needed.** Recipe's own replay must not override a clash. An answered
  or dropped change must leave `other-root.json`, or Recipe writes it again.
- **Open.** A record entry is forgotten once a booted root holds it (say the
  person went back to A for one boot); how is that package replayed then? How
  is a release replayed? What if a recipe now produces another version?
- **Changes.** A new REQ, section 2, and the `other-check` text under REQ-8.

Not these instead:

- A block-level merge, as Android does: it merges an update's delta into one
  base. It has no way to settle two independent sets of changes.
- A real git repository of the root: size, and git does not keep ownership,
  extended attributes or hard links.
- A line-based text merge of system files: it can produce a file that neither
  side tested, or one that does not parse.

## 6. What the app needs from recab

- The relation and the lists of item 2.
- The choice of item 4, to read and set.
- The plan of item 5, its clashes and the answers.
- Progress events for copy and combine, and a safe stop.
- A way to pass "start the older one anyway" (item 3).
- "Drop the other root's changes", which must also clear Recipe's record.

Design: <https://claude.ai/artifact/Pjm6fCZUCz5cN9hfmEdPi9>. It shows changes by
the names Recipe knows. A loose file has no such name. Show it as its path with
"changed by hand" or "removed by hand". Group many into one "N files changed by
hand" entry that opens into the list. In a clash, offer the same two sides.

## What others do

- git: the merge base is "the best common ancestor(s) between two commits to
  use in a three-way merge"
  (<https://git-scm.com/docs/git-merge-base>).
- OSTree: on a new deployment, "a 3-way merge using the old default
  configuration, the active system's /etc, and the new default configuration"
  (<https://ostreedev.github.io/ostree/deployment/>).
- ABRoot (Vanilla OS): "generates local OCI images with the user's changes, and
  then applies them on top of the system's default image", the same idea as a
  rebase (<https://github.com/Vanilla-OS/ABRoot>).
- Android Virtual A/B: "the delta is written to a snapshot, and then merged
  into the base partition after confirming a successful boot"; an interrupted
  merge resumes (<https://source.android.com/docs/core/ota/virtual_ab>).
- SUSE transactional-update: without --continue a second change starts from the
  running system and leaves out the earlier snapshot's changes. The same trap
  as ours
  (<https://documentation.suse.com/sle-micro/5.5/html/SLE-Micro-all/sec-transactional-udate.html>).

## Checks

End-to-end scenarios, when built: the X and Y case above, a clash, hand changes
in a previous system, and a combine that is cut off and run again.

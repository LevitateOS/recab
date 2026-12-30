# The states of the two roots

One state for the root in use and one for the other root, and for every pair what a person sees and what the main
button is. `recab status --json` names both; `src/states.rs` works them out.

## Rules

1. **recab decides, front ends draw.** `recab status --json` has two fields, `booted_state` and `other_state`,
   each one word from the tables below, and so has the `status` in `recab changes --json`. The app, the web console,
   the terminal and an agent read the same word.
2. **Nothing is saved.** A state is worked out from the facts at every call: the boot, the boot entries, the
   records and the roots themselves. After a power cut there is no old state that could be wrong.
3. **The first row that fits wins.** The rows are in order of what matters most, so two states never fit at once.
4. **Every state is handled.** In recab and in the app a state without a row does not compile.
5. **Not knowing is a state.** It never looks like "the same" or "well".
6. **No new refusals.** The other root is open, copying is possible at any time, and the one warning is about
   starting a root that lacks something. A state changes what is said and which button stands out, not what is
   allowed. What recab refuses today, with its way around, stays as it is.

"A" is the root in use and "B" the other one in all texts below. After a start from B it is the other way round.

"The default" is the root this computer starts when nobody picks another one. In the words for a person that is
"the next start". A pick for the next start, once, changes no state; it is a line of its own.

A system with one root has no states: `recab status` refuses there and says so.

## The root in use

| | State | When (first that fits) | Under the letter |
|---|---|---|---|
| U1 | `restarting` | it is not the default, it did not finish starting, and the computer is going back to B | Going back to B |
| U2 | `starting` | it is not the default yet, and startup is not finished | Still starting |
| U3 | `held_back` | it is not the default, and something failed that did start on B | Not everything started |
| U4 | `not_kept` | it runs, and is not the default | The next start uses B |
| U5 | `unknown` | this account cannot read which root is the default | You are using this one |
| U6 | `kept` | it runs, and is the default | You are using this one |

It is locked in every state.

- **The default is always U6**, also while it starts. An ordinary start is no trial: nothing in it decides what
  starts next, and B is not a better way back. The same holds for a root that was kept while it was still starting.
- When the default root does not finish starting (`startup` is `inconclusive`), it is U6 too: there is nothing to go
  back to by itself. That it did not finish is a line beside it.
- An account that cannot read the default still sees U1 to U3, because `startup` says those. An ordinary start is U2
  there until it is finished.
- The default can be neither root: another system, or nothing that can be started. `boot_default` is then empty,
  and the words are "Neither root is started by default" in U4, and "what this computer starts by default"
  wherever U1 and U3 say "B".
- A start with the shipped settings (recovery) changes no default, so it is U6 or U4 as before that start. That
  the settings are temporary is a line beside it.

## The other root

| | State | When (first that fits) | Under the letter | Heart |
|---|---|---|---|---|
| O1 | `being_written` | a copy, an update or a Recipe change is writing into it now, and the program that does it runs | Being written | dark, the pulse is the progress |
| O2 | `copy_cut_off` | a copy or update into it began and is not recorded as finished | Not finished | dark |
| O3 | `change_cut_off` | a Recipe change into it began and is not recorded as finished | Not finished | dark |
| O4 | `cannot_start` | its boot files are missing | Cannot be started | dark |
| O5 | `should_not_start` | its checks of this start found a problem: the encryption, the filesystem, its marker or its init | Should not be started | dark |
| O6 | `did_not_start` | it was tried, did not start well, did not start well later either, and was not changed since | Did not start well | dark |
| O7 | `not_comparable` | what each has cannot be told, for example because it is not mounted, or was changed by hand and nobody looked | Not compared | lit, no beats |
| O8 | `both_changed` | each has changes the other lacks | 3 changes of its own | lit, beats on both sides |
| O9 | `ahead` | only B has changes | 3 changes | lit, beats at B |
| O10 | `behind` | only A has changes | Missing 3 changes | half dark, beats at A |
| O11 | `same_not_checked` | the same programs, and nobody looked for changes made by hand | Not looked for changes by hand | lit |
| O12 | `same` | nothing differs, and that was checked | No changes | lit |

One more fact stands beside the state: whether B is mounted. Only then does it say "Open" and offer its files.
Else it says "Not mounted". A root that is not mounted has any state: what is known of it still counts. An encrypted
one that does not open is O5 once its checks ran, and O7 before that.

### Is it still being written

`status` takes no lock and does not wait. Who writes is in the record of B, with the number of the process, when that
process started and in which start of the computer. All three are the same only while that very process runs, so a
number that was given out again does not count. `other_write` has what writes (`copy`, `update` or `recipe`), since
when, for an update the release, and `running`: true, false, or empty when it cannot be told. That is so for an
account that may not see the processes of others, in another process namespace, and after a write by a recab before
0.5.0. The state is then O2 or O3, and the words do not say that it was cut off:

| | Under the letter | Headline | One line |
|---|---|---|---|
| O2, O3 with `running` empty | Not finished, or still being written | recab cannot tell whether B is still being written | When nothing writes into it any more, copy A to B, or ask for the same change again. |

### Not changed since

A write by a copy, an update or Recipe is noted when it begins, beside the start that did not go well. No times are
compared, so a clock that is wrong does not matter. A change by hand is noted when recab looks: at the end of the
next start of A it notes how B is, and every later start and every `recab changes`, copy or start of B from recab
compares with that. Not seen is a change by hand between the start of A and that first note.

After a change the state is O7 to O12, and `other_did_not_start` stays, with `changed_since`. It is gone as soon as B
has started well, or was kept.

## What the page says

For U5 and U6, the usual case:

| | Headline | One line | Main button | Also there |
|---|---|---|---|---|
| O1 | Copying A to B; Release 1.4 goes into B; B is being changed | You can keep using A. | none | Stop, for a job this window started |
| O2 | B is not finished | Copy A to B to finish it. A is untouched. | Copy A to B | |
| O3 | A change into B did not finish | Ask for the same change again, or copy A to B. | Copy for agent | Copy A to B, Open the files of B |
| O4 | B cannot be started | Its boot files are missing. Copying A to B writes them. | Copy A to B | Open the files of B |
| O5 | B should not be started | What the checks found. | Copy A to B | Copy for agent, Start B... |
| O6 | B did not start well | What failed, and when. You are back on A. | Copy for agent | Start B again, Copy A to B, Open the files of B |
| O7 | recab cannot tell how A and B compare | Why, and what makes it possible again. | Copy A to B | Start B..., Open the files of B |
| O8 | A and B each have changes the other does not | Copying A to B erases what only B has. | Copy A to B | Start B..., Open the files of B |
| O9 | B has 3 changes to try | If B does not start, this computer starts A again by itself. | **Restart into B**, red | Copy A to B, Open the files of B |
| O10 | B is older than A | It is your way back, until you copy A to it. | Copy A to B | Start B..., Open the files of B |
| O11 | A and B have the same programs | Changes made by hand were not looked for. | Look | Copy A to B, Open the files of B |
| O12 | A and B are the same | Changes go into B, so there is always one that works. | Open the files of B | Copy A to B, Put the newest release in B |

"Start B..." is the way to the one warning: it lists what B lacks. "Restart into B" goes at once, because B lacks
nothing that is known. recab reads both roots before it, and lists what it finds then. Only that button is red. The
list of changes stands under O3 to O11 whenever there is one.

When the root in use is not settled, it comes first, and B is the way back:

| | Headline | One line | Main button | What changes for B |
|---|---|---|---|---|
| U1 | A did not start; going back to B | The computer restarts by itself. | none | nothing is offered |
| U2 | A is still starting | It stays when it has started well. | none | its state stands under its letter; Keep A and Copy A to B are there |
| U3 | A is running, but not everything started | What failed. The next start goes back to B, unless you keep A. | Copy for agent | Restart into B, Keep A, Copy A to B |
| U4 | The next start does not use A | It goes back to B, unless you keep A. | Keep A | Restart into B, Copy A to B |

In U1 to U4, B is the last system known to start well, and copying A to B replaces it. The button stays, is never the main
one, and says so: "B is the last one that started well." With B in O2 to O5 there is no working way back: the line
says "B cannot take over" with the reason, and "Restart into B" is not offered. In O6 neither root started well, which
happens only when neither is the default: the line says "B did not start well either", and "Restart into B" is "Start
B again". When neither root is the default, no line says that the next start goes to B.

## Every pair

What leads the page. "B leads" means the table of the usual case.

| | U1 restarting | U2 starting | U3 held back | U4 not kept | U5 unknown, U6 kept |
|---|---|---|---|---|---|
| O1 being written | U1 | B leads | B leads, U3 below it | B leads, U4 below it | B leads |
| O2 to O5 not usable | U1 | U2, no way back | U3, no way back | U4, no way back | B leads |
| O6 did not start | U1 | U2, B neither | U3, B neither | U4, B neither | B leads |
| O7 to O12 | U1 | U2 | U3 | U4 | B leads |

## How one state becomes another

| What happens | The other root goes to |
|---|---|
| A change by Recipe in B | O1 while Recipe writes, then O9, or O8 when A has changes too |
| A change by hand in B | O12 becomes O11 at once; O9, or O8 when A has changes too, after a look |
| That change is cut off | O3 |
| Copy A to B finishes | O12; O11 or O9 when somebody wrote into B meanwhile |
| `recab merge` finishes | O12, or O9 when B had changes of its own, which come back |
| Copy or update is stopped or fails | the state before it when nothing was written yet, else O2 |
| An update finishes | O9, with the release as a change |
| Restart into B, and B starts well | the letters change places: B is U2, then U6, and A is O10 |
| B starts, but a service fails | the letters change places: B is U3, A is O10 |
| B is kept after that | B is U6 |
| B does not finish starting | U1 for a moment, then A is U6 and B is O6 |
| After U3 the computer is restarted | A is U6 and B is O6 |
| Something in B is changed after that | O9 or O8 (O7 after a change by hand, until a look), with "B did not start well before this change" under it |
| B is tried again and does not start well | O6 again, whatever was changed before |
| Start the older B | the letters change places: B is U2, then U6, and A is O9 |
| Power is lost | nothing special: the state is worked out from what is on the disk |

## What stands beside a state

Facts that change no state, each with its own line: your `/etc/fstab` was set aside; settings that hide a file of
the release; B is picked for the next start, once; a release has to be chosen in the boot menu; the release is up
to date; notes of the checks; what a copy left out; the root in use did not finish starting, though it is the default;
this start uses the shipped settings; B did not start well before it was changed; changes made by hand were not looked
for (`by_hand_checked` is false), which in O8 to O10 means the list can be longer.

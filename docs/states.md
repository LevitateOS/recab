# The states of the two roots

A proposal, not built. It names one state for the root in use and one for the other root, and says for every
pair what a person sees and what the main button is. Today `recab status --json` gives separate facts and each
front end combines them itself.

## Rules

1. **recab decides, front ends draw.** `recab status --json` gets two fields, `booted_state` and `other_state`,
   each one word from the tables below. The app, the web console, the terminal and an agent read the same word.
2. **Nothing is saved.** A state is worked out from the facts at every call: the boot, the boot entries, the
   records and the roots themselves. After a power cut there is no old state that could be wrong.
3. **The first row that fits wins.** The rows are in order of what matters most, so two states never fit at once.
4. **Every state is handled.** In recab and in the app a state without a row does not compile.
5. **Not knowing is a state.** It never looks like "the same" or "well".
6. **No new refusals.** The other root is open, copying is possible at any time, and the one warning is about
   starting a root that lacks something. A state changes what is said and which button stands out, not what is
   allowed. What recab refuses today, with its way around, stays as it is.

"A" is the root in use and "B" the other one in all texts below. After a start from B it is the other way round.

## The root in use

| | State | When (first that fits) | Under the letter |
|---|---|---|---|
| U1 | `restarting` | it did not finish starting and the computer is going back to B | Going back to B |
| U2 | `starting` | startup is not finished | Still starting |
| U3 | `held_back` | it started, but something failed that did start on B | Not everything started |
| U4 | `not_kept` | it runs, and the next start uses B | The next start uses B |
| U5 | `unknown` | this account cannot read what the next start uses | You are using this one |
| U6 | `kept` | it runs, and the next start uses it | You are using this one |

It is locked in every state.

## The other root

| | State | When (first that fits) | Under the letter | Heart |
|---|---|---|---|---|
| O1 | `being_written` | a copy, an update or a Recipe change is writing into it now | Being written | dark, the pulse is the progress |
| O2 | `copy_cut_off` | a copy or update did not finish | Not finished | dark |
| O3 | `change_cut_off` | a Recipe change did not finish | Not finished | dark |
| O4 | `cannot_start` | its boot files are missing | Cannot be started | dark |
| O5 | `should_not_start` | its checks found a problem: the filesystem, its marker or its init | Should not be started | dark |
| O6 | `did_not_start` | it was tried, did not start well, and was not changed since | Did not start well | dark |
| O7 | `not_comparable` | what each has cannot be told | Not compared | lit, no beats |
| O8 | `both_changed` | each has changes the other lacks | 3 changes of its own | lit, beats on both sides |
| O9 | `ahead` | only B has changes | 3 changes | lit, beats at B |
| O10 | `behind` | only A has changes | Missing 3 changes | half dark, beats at A |
| O11 | `same_not_checked` | the same programs, and nobody looked for changes made by hand | Not looked for changes by hand | lit |
| O12 | `same` | nothing differs, and that was checked | No changes | lit |

One more fact stands beside the state: whether B is mounted. Only then does it say "Open" and offer its files.
Else it says "Not mounted".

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
| O8 | A and B each have changes the other does not | Copying A to B keeps what only B has. | Copy A to B | Start B..., Open the files of B |
| O9 | B has 3 changes to try | If B does not start, this computer starts A again by itself. | **Restart into B**, red | Copy A to B, Open the files of B |
| O10 | B is older than A | It is your way back, until you copy A to it. | Copy A to B | Start B..., Open the files of B |
| O11 | A and B have the same programs | Changes made by hand were not looked for. | Look | Copy A to B, Open the files of B |
| O12 | A and B are the same | Changes go into B, so there is always one that works. | Open the files of B | Copy A to B, Put the newest release in B |

"Start B..." is the way to the one warning: it lists what B lacks. "Restart into B" goes at once, because B lacks
nothing. Only that button is red. The list of changes stands under O3 to O11 whenever there is one.

When the root in use is not settled, it comes first, and B is the way back:

| | Headline | One line | Main button | What changes for B |
|---|---|---|---|---|
| U1 | A did not start; going back to B | The computer restarts by itself. | none | nothing is offered |
| U2 | A is still starting | It stays when it has started well. | none | its state stands under its letter; Keep A and Copy A to B are there |
| U3 | A is running, but not everything started | What failed. The next start goes back to B, unless you keep A. | Copy for agent | Restart into B, Keep A, Copy A to B |
| U4 | The next start does not use A | It goes back to B, unless you keep A. | Keep A | Restart into B, Copy A to B |

In U1 to U4, B is the last system known to start well, and copying A to B replaces it. The button stays, is never the main
one, and says so: "B is the last one that started well." With B in O2 to O5 there is no working way back: the line
says "B cannot take over" with the reason, and "Restart into B" is not offered.

## Every pair

What leads the page. "B leads" means the table of the usual case.

| | U1 restarting | U2 starting | U3 held back | U4 not kept | U5 unknown, U6 kept |
|---|---|---|---|---|---|
| O1 being written | U1 | B leads | B leads, U3 below it | B leads, U4 below it | B leads |
| O2 to O5 not usable | U1 | U2, no way back | U3, no way back | U4, no way back | B leads |
| O6 did not start | U1 | U2 | U3 | U4 | B leads |
| O7 to O12 | U1 | U2 | U3 | U4 | B leads |

## How one state becomes another

| What happens | The other root goes to |
|---|---|
| A change by Recipe or by hand in B | O1 while Recipe writes, then O9, or O8 when A has changes too |
| That change is cut off | O3 |
| Copy A to B finishes | O12, or O9 when B had changes of its own, which come back |
| Copy or update is stopped or fails | the state before it when nothing was written yet, else O2 |
| An update finishes | O9, with the release as a change |
| Restart into B, and B starts well | the letters change places: B is U6, A is O10 |
| B starts, but a service fails | the letters change places: B is U3, A is O10 |
| B is kept after that | B is U6 |
| B does not finish starting | U1 for a moment, then A is U6 and B is O6 |
| After U3 the computer is restarted | A is U6 and B is O6 |
| Something in B is changed after that | O9 or O8, with "B did not start well before this change" under it |
| Start the older B | the letters change places: B is U6, A is O9 |
| Power is lost | nothing special: the state is worked out from what is on the disk |

## What stands beside a state

Facts that change no state, each with its own line: your `/etc/fstab` was set aside; settings that hide a file of
the release; B is picked for the next start, once; a release has to be chosen in the boot menu; the release is up
to date; notes of the checks; what a copy left out.

## Where today differs

1. **O6 does not exist.** recab writes down that B did not start well (`fell-back.json`), but `status` does not say
   it. Back on A, the app says "B has 3 changes to try" with a red "Restart into B".
2. **O5 does not lead.** When the checks say B should not be started, the headline can still be "A and B are the
   same" or "B is older than A. It is your way back", and "Restart into B" can still be the filled button.
3. **O3 has no headline of its own.** It says "recab cannot tell how A and B compare", with a notice above it.
4. **O1 is not told from O2 and O3** when another program does the writing: `status` cannot tell running from cut off.
5. **"Open" is said of a root that is not mounted.**
6. **U3 hides the state of B.** It offers "Restart into A" also when A's checks failed.
7. **U1 is not shown.** The desktop can be up for a moment before the restart.

## What it takes

- recab: the two fields in `status` and `changes`, worked out in one function; `status` reads `fell-back.json`; a way
  to see that a write is still going on without waiting for it. The old fields stay.
- The Recab app and the web console: one table from state to page in place of their own conditions.
- recmcp: nothing new to decide; the words reach the agent with `status`.
- No change in the boot, in what is refused or in what is written to disk. Each program ships as its own update.

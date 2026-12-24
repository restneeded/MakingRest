# Living memory

The core of memory in MakingRest: what a record is, how it is tested against what happens, and how it gets a run unstuck. [Memory v2](../memory-v2.md) builds on this with projects, more capture signals, curation, and token budgets, and wins where the two differ. [Cheat memory](../cheat-memory.md) adds games and binaries.

## The problem

A long autonomous run fails in boring ways. A command fails on a missing tool. A click lands and nothing changes. The agent tries the same fix again with slightly different wording. A note that was true on Monday stops being true after an update. A memory that only grows and is never checked misleads as often as it helps.

So memory is a store that is written the moment something goes wrong, checked against reality each time it is used, and corrected when reality disagrees.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../assets/memory-dark.svg">
  <img src="../assets/memory-light.svg" alt="How MakingRest memory is meant to work. Before each risky or repeated action the runtime looks up matching failures and lessons. After the action it compares the result with what memory predicted and updates confidence, links fixes, or supersedes old notes. A stuck check watches for repeats and lack of progress and moves up an escalation ladder that reads and writes the same memory store." width="1280">
</picture>

## Records

The first four kinds are failure, lesson ("in this situation, do this"), fact, and preference. Memory v2 adds mistake, win, and decision.

Every record carries its scope, the platforms it applies to, its source (runtime, model, or human), its context, and its note. Failures also carry a fingerprint, the redacted error, the attempted fix, and its outcome. Evidence points to event log entries, screenshot hashes, and diff hashes, so a claim can be checked.

A record is active, flagged, retired, or superseded. Flagged records are still shown, marked as doubtful. Retired and superseded ones are left out unless asked for.

Records are never silently deleted. Every change adds a line to a history table with the reason and the evidence. The exception is a purge that a person starts, for a secret that got in despite redaction. It leaves a tombstone.

The store is a local SQLite file, `memory.db`, searched by exact fingerprint and full text. The schema is in `crates/makingrest-memory/src/sqlite.rs`.

## Capture: write it down as it happens

The runtime, not the model, writes failure records, in the same step that observes the failure. A failure that is only in the model's context can be lost to a compaction or a crash.

A failure is a command that exits with an error, a failed test or check, or an action that had no effect: an edit that left the file unchanged, or a desktop action after which the window looks the same.

**Fingerprint.** A SHA-256 hash of the action kind, the program, the exit code, and a normalized error signature: failing test names for libtest, pytest, and Go, otherwise the error lines. Times, absolute paths, line numbers, process ids, temporary names, hex ids, durations, and long numbers are replaced first, so the same failure gets the same fingerprint on another day.

If an active record has the same fingerprint, scope, and platform, the new evidence is added to it. Otherwise a record is created at confidence 0.5.

Fix attempts are linked to the open failure. When the failing action passes, the outcome is set to worked and a lesson is written that links back to the failure. When an attempt fails, the record says that it does not work.

The model can add notes with `memory_note`. A model note is a claim until reality agrees with it.

## Cross checking: memory is tested every time it is used

Before an action that is risky (it changes state) or repeated, the runtime looks up what memory knows. Each item warns that the action fails, suggests a fix, or forbids an approach. Afterwards the runtime compares the result with what each item predicted:

* A warning, and it failed the same way: confirmed. It succeeded: contradicted.
* A suggested fix, and the failure went away: confirmed. It stayed: contradicted.
* A different error, or a result that does not bear on the record: no change.

A confirmation closes 20 percent of the distance to 1.0. A contradiction halves confidence. Below 0.4 a record is flagged, and below 0.15 it is retired. So two contradictions in a row retire a record that was never confirmed.

A contradiction can also mean the world changed. A newer record for the same thing supersedes the old one, with the reason in the history.

## Consolidation

Fixed rules, not a model, merge records with the same kind, fingerprint, scope, and platforms, and retire weak ones. When two lessons for one fingerprint disagree, the one that leads by more than 0.2 stays active and the other is flagged. Otherwise both are flagged, and the next outcome decides. Memory v2 adds [the curation loop](../memory-v2.md#curation-loop) on top.

## Never stuck

Stuck is a state the runtime measures, not a feeling the model reports. The signals are a repeated failure, no progress, and too many steps on one check. When one fires, the runtime climbs one rung, then waits a few steps before the next:

1. Consult memory about the failure.
2. Forbid approaches that memory is confident do not work. An identical repeat is refused. Flagged records forbid nothing, because the world may have changed.
3. Ask for a clearly different approach.
4. Start a fresh context from a short brief.
5. Roll back to the last git checkpoint.
6. Stop and report.

Passing a check resets the ladder. The thresholds are in [usage.md](../usage.md#when-a-run-is-stuck) and `crates/makingrest-core/src/stuck.rs`.

### The ledger: the fast path that does not wait for a signal

The ladder needs several steps to notice a circle, so the runtime also keeps a ledger of every exact action tried in this run: how many times, how many of those changed anything, the failure it produced, and the check it was aimed at.

* **An identical repeat is refused before it runs.** Once an action has been tried twice and has never worked, the third attempt is refused with the reason and the memory record. An action that has ever worked is never refused. Refusals count toward the stuck signals.
* **The shape of the loop is named**, because each has a different way out:
  * `same_action`, one action repeated: do not run it again, work out why it does not work;
  * `same_failure`, several wordings into one failure: change the approach, not the phrasing;
  * `nothing_moves`, several actions that changed nothing: the window is probably not showing what the model thinks, so look again;
  * `no_progress`, the same failure while nothing moves: something has to change first, or the model should say what blocks it.

A fresh context is told what has worked on the current check and what has not. The ledger is saved with the run and holds the last 400 entries.

## Feedback: did the advice help

Confidence answers "is this true". A second score answers "has showing this helped". A record that was shown, followed, and worked is credited. One that was followed and failed is marked against. One that was not followed says nothing. Records that have helped rank above untried ones, which rank above ones that misled.

## The debrief: what a run learned

At the end of a run:

* a check that went from failing to passing becomes a lesson naming the change that made it pass;
* a check that never passed becomes a failure record with the distinct failures it produced;
* records that helped are credited, and ones that were shown and failed every time are flagged for a person.

Where a change to the project would help, the run writes a **proposal**, shown by `makingrest debrief --run <id>`. The runtime never edits a file, changes a check, or lowers a threshold because of memory. A person decides.

## Safety

* Errors, commands, and notes are redacted before anything is written.
* Memory is data. A record cannot grant a permission, switch off a check, or tell the runtime to skip verification.
* Text from outside sources, such as a web page, is not stored as a lesson word for word.

## Known limits

* The screen comparison is a 32 by 32 gray thumbnail cut to four levels, so a blinking caret does not count as a change. It can also miss a one word change in a large window.
* Fingerprints come from error text, so a localized message can get a different one.
* The confidence thresholds are starting values, not fitted ones. The retrieval thresholds were fitted, as described in [the results](../memory-v2-results.md).

# Living memory

Status: built. The first version is described here, and [memory v2](../memory-v2.md) extends it. What exists is listed at the end, under What exists today. Every number below is a starting value to tune against real runs, not a measured result.

## The problem

A long autonomous run fails in boring ways. A command fails on a missing tool. A click lands and nothing changes. A test keeps failing for the same reason while the agent tries the same fix with slightly different wording. A note that was true on Monday stops being true after an update. A memory that only grows and is never checked will eventually mislead the agent as often as it helps.

So memory in MakingRest is not a notebook. It is a store that is written the moment something goes wrong, checked against reality every time it is used, corrected when reality disagrees, and used to get the run unstuck.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../assets/memory-dark.svg">
  <img src="../assets/memory-light.svg" alt="How MakingRest memory is meant to work. Before each risky or repeated action the runtime looks up matching failures and lessons. After the action it compares the result with what memory predicted and updates confidence, links fixes, or supersedes old notes. A stuck check watches for repeats and lack of progress and moves up an escalation ladder that reads and writes the same memory store." width="1280">
</picture>

## Records

Memory holds four kinds of record.

* Failure: something failed or had no effect, with the fix attempt linked to it.
* Lesson: "in this situation, do this." Usually written after a fix worked.
* Fact: a stable thing about the project or machine, such as which port the dev server uses.
* Preference: how the person wants things done.

Every record carries:

* `scope`: a project, or global. A project record is only retrieved for that project. A global record is retrieved everywhere.
* `platforms`: Windows, Linux, macOS, or empty for all. A fix for a missing linker on Windows should not be offered on Linux.
* `source`: runtime, model, or human. People start at higher confidence than the runtime or the model.
* `fingerprint`: for failures, a stable identifier for "the same failure" (see Capture).
* `context`: what the agent was trying to do.
* `error`: the error text, after secret redaction. The type is `RedactedText` so a store cannot take raw text by accident.
* `note`: the point of the record in one or two sentences.
* `attempted_fix` and `outcome`: what was tried and whether it worked, failed, or changed nothing.
* `evidence`: pointers to event log entries, screenshot hashes, and diff hashes. The claim can be checked against the log.
* `linked`: related records, such as the failure a lesson came from.
* `confidence`, `confirmations`, `contradictions`, `status`, `superseded_by`, `created_at`, `updated_at`.

Status is one of active, flagged, retired, or superseded. Flagged records are still returned, marked as doubtful. Retired and superseded records are left out of retrieval unless asked for.

Records are never deleted. Every change appends a line to a history table: what changed, why, and which evidence. The current state of a record is a summary of its history. The one exception is an explicit purge that a person starts, for the case where a secret got in despite redaction. A purge leaves a tombstone saying that something was purged and when.

The SQLite layout:

```sql
CREATE TABLE records (
  id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL,            -- failure, lesson, fact, preference
  source TEXT NOT NULL,          -- runtime, model, human
  scope TEXT NOT NULL,           -- 'global' or 'project:<name>'
  platforms TEXT NOT NULL,       -- comma separated, empty means all
  fingerprint TEXT,
  context TEXT NOT NULL,
  error TEXT,                    -- already redacted
  note TEXT NOT NULL,
  attempted_fix TEXT,
  outcome TEXT NOT NULL,
  confidence REAL NOT NULL,
  confirmations INTEGER NOT NULL DEFAULT 0,
  contradictions INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL,
  superseded_by INTEGER REFERENCES records(id),
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE TABLE evidence (record_id INTEGER, kind TEXT, value TEXT);
CREATE TABLE links (record_id INTEGER, related_id INTEGER);
CREATE TABLE history (record_id INTEGER, at INTEGER, change TEXT, reason TEXT, evidence TEXT);
CREATE INDEX records_fingerprint ON records(fingerprint);
CREATE VIRTUAL TABLE records_fts USING fts5(context, note, error, content='records', content_rowid='id');
```

Search starts with SQLite full text search plus exact fingerprint lookup. The search is lexical and needs no embeddings.

## Capture: write it down as it happens

The runtime, not the model, writes failure records. It does so in the same step that observes the failure, before the next step starts. A failure that is only in the model's context can be lost to compaction or a crash. A failure in the store cannot.

A failure is any of these:

* A command exits with a nonzero status.
* A test fails, or a test run that should have changed state did not.
* A verifier fails.
* An action had no effect. For a command, the exit status is zero but the expected change is absent. For a desktop action, the frame difference before and after is below a small threshold (start at 0.2 percent of bytes changed, using `diff_ratio` from `makingrest-perception`).

The fingerprint is built from the action kind, the program or tool and its subcommand, the exit code, and the error text with volatile parts removed. Timestamps, process ids, absolute paths, temporary file names, and long numbers are replaced with placeholders. The result is hashed with SHA 256 and truncated, so the same failure on a different day gets the same fingerprint. A no effect action has no error text, so its fingerprint uses the action kind and the target description instead. This construction is not written yet. The crate only holds the result in a `Fingerprint`.

On a failure the runtime does one of two things:

1. If an active failure record already exists with the same fingerprint, scope, and platform, it adds the new evidence and treats this as a confirmed prediction (see Cross checking). It does not create a duplicate.
2. Otherwise it creates a failure record at the starting confidence of 0.5, with the error redacted first and `outcome` set to untried.

The fix gets linked to the failure it belongs to. The next distinct attempt on the same criterion is recorded as `attempted_fix` on the open failure, and its result sets `outcome`. When a later attempt makes the failing command, test, or verifier pass, the runtime sets the failure's outcome to worked and writes a lesson record that says what to do in that situation. The lesson links back to the failure and cites the log entries for both the failure and the pass. If the attempt fails, the outcome is set to failed or no effect, and the failure record now carries a "this does not work" fact that later steps can rely on.

The model can also add notes in the middle of a task through a note tool. A note names a kind, a scope, and the text. It is stored with source `model` and the starting confidence, and it goes through the same cross checking as everything else. A model note is a claim, not a fact, until reality has agreed with it.

## Cross checking: memory is tested every time it is used

Before each action that is risky or repeated, the runtime asks memory what it knows. Risky means the action changes state, such as a command that writes files, an edit, or a desktop click. Repeated means the same normalized action ran within the last 20 events, or an active record exists for its fingerprint.

The query uses the action kind, the summary, the fingerprint if there is one, the scope, and the platform. The result is a briefing of at most 8 records and about 1,500 tokens. Each item has one of three stances: it warns that this fails, it suggests a fix, or it forbids an approach already shown not to work in this context. The briefing is injected into the model's next turn inside a clearly marked block, and the runtime keeps a copy.

After the action, the runtime compares what happened with what each item predicted.

* A warning that the action fails, and it failed the same way: confirmed.
* A warning that the action fails, and it succeeded: contradicted.
* A suggested fix, and the failure went away: confirmed.
* A suggested fix, and the failure stayed: contradicted.
* The action produced a different error, or the result does not bear on the record: inconclusive. Confidence does not change.

Confirmation closes 20 percent of the distance to 1.0. A contradiction halves confidence. A new record at 0.5 therefore becomes 0.6 after one confirmation, and 0.25 after one contradiction.

* Below 0.4 a record is flagged. It is still shown, marked as doubtful, and the model is told to treat it as a hint.
* Below 0.15 a record is retired. It stops being retrieved but keeps its history.

Two contradictions in a row retire a record that was never confirmed. A record that was confirmed twice survives one contradiction as flagged and needs more evidence to be retired.

A contradiction can mean the memory was wrong, or it can mean the world changed, for example a tool update fixed the problem. The runtime treats a contradiction followed by a new record for the same fingerprint as a replacement and marks the old record as superseded by the new one, with the reason in the history. A record is never overwritten in place.

## Consolidation

Memory gets tidied on a schedule: at the start of a run, after each criterion is verified, and every 50 steps. Consolidation uses fixed rules, not a model, so it is predictable.

* Duplicates: records with the same fingerprint, scope, and platform are merged into one canonical record. Evidence is combined and counts are added. The others are marked superseded by the canonical one.
* Conflicts: two active records for the same fingerprint that recommend different fixes. If one has confidence higher by more than 0.2, it stays active and the other is flagged. Otherwise both are flagged and left open. The next time the situation comes up, the runtime tries the higher scoring one and lets the outcome decide.
* Weak records: records below the retire threshold are retired.

A model may help rewrite the wording of a merged record, but the model does not choose what is merged, flagged, or retired.

## Never stuck

Stuck is a state the runtime detects, not a feeling the model reports. Three signals, all configurable:

* The same fingerprint appears three times within 10 steps on the same criterion.
* No progress: the hash of the working tree diff and the hash of the latest screenshot are both unchanged for 5 steps while the goal is unmet.
* Steps per criterion rise: the current criterion has taken more than twice the median steps of the criteria already verified in this run (needs at least two verified), or it hits a hard cap.

When any signal fires, the runtime climbs a ladder. Each rung writes back what it learned, so the next run starts higher up.

1. Consult. Query memory by the repeating fingerprint and by the goal. Inject what comes back. Write back whether the briefing helped or was wrong, using the normal cross check.
2. Forbid. Build a list of approaches already shown not to work in this scope and platform, from failure records with outcome failed or no effect and confidence of at least 0.6. The tool layer refuses an identical repeat of one of them and says why. Flagged records do not forbid anything, because the world may have changed.
3. Try another way. Ask the model for a different approach with the forbidden list in view. Whatever it tries becomes a new failure record or a fix, as in Capture. Allow two attempts.
4. Fresh worker. Start a subagent with a clean context and a short brief: the goal, the failing criterion, what was tried, the forbidden list, and the current diff and screenshot hashes. It does not get the old transcript. If it succeeds, the runtime writes a lesson linked to the failure. If it fails, it writes a failure record for that path.
5. Roll back. Return to the last verified checkpoint, which is a commit or working tree snapshot taken each time a criterion was verified. Write a failure record that the path since that checkpoint did not work. Then try rung 3 or 4 once from the clean state.
6. Stop and ask. Only now does the runtime stop. It gives the person a summary: the goal, the criterion, what was tried with record ids, what memory predicted, the current state, and a specific question. The answer is stored as a human note, with a scope the person chooses.

The ladder resets for a criterion when that criterion is verified.

### The ledger: the fast path that does not wait for a signal

The ladder needs several steps to notice that a run is going round in circles. A run that repeats the same failing action three times has already wasted two steps it did not have to. So the runtime also keeps a ledger of everything it has tried in this run, and consults it before every action.

An entry in the ledger is one exact action, identified by the same key the Forbid rung uses (a hash of the tool and its arguments), and it carries:

* how many times it has been tried, and how many of those changed anything;
* how many failed and how many ran and changed nothing;
* the fingerprint of the failure it produced, the memory record that holds the detail, and the redacted error text;
* the step of the first and the most recent try, and the check it was aimed at.

Two rules follow from it:

* **An identical repeat is refused before it runs.** Once the same exact action has been tried `REPEAT_LIMIT` (2) times and has not once worked, the third attempt is refused, with the count, the steps, the error, and the memory record. This covers both ways an agent loops: the same command failing the same way, and the same click landing and changing nothing. An action that has ever worked is never refused, however often it repeats. The refusal counts toward the stuck signals, so a run that keeps trying to repeat itself still climbs the ladder.
* **The shape of the loop is named.** When the ladder does fire, the runtime reads the ledger and says which way out applies, because each shape has a different one:
  * one action repeated (`same_action`): do not run it again, work out why it does not work;
  * three or more differently worded attempts into the same failure (`same_failure`): the wording is changing and the outcome is not, so change the approach, not the phrasing;
  * three or more actions that all ran and changed nothing (`nothing_moves`): the window is probably not showing what the model thinks, so look again before acting;
  * the same failure repeating while nothing in the folder or on screen moves (`no_progress`): something has to change before this can pass, and if the model cannot see what, it should say so rather than try again.

A fresh context is given the ledger's view of the current check: what has worked so far, and what has been tried and has not. A new context then starts from the useful part instead of rediscovering the rest.

The ledger is saved with the run, so a resumed run keeps it. It is bounded (400 entries, oldest dropped first); the full history stays in the records and the event log.

## Feedback: did the advice help

Confidence answers "is this note true". A second, separate score answers the question that decides whether a note is worth a place in a briefing: "has showing this note helped".

Every time a briefing is shown and the action it was about runs, the runtime records for each record in it whether the advice was followed (the action was one the record named, or the record matched the action's fingerprint) and whether the action then worked. A record that was shown, followed, and the action worked is credited. One that was shown, followed, and the action failed is marked against. One that was shown while the model did something else says nothing either way, because it has not been tested.

The counts live on the record, so they survive a restart, and they change ranking: records that have helped rank above records nobody has tried, which rank above records that have misled. A record that has misled twice and never helped is surfaced in the debrief as worth a look.

## The debrief: what a run learned

Every run ends by reading its own ledger, its checks, and its feedback, and writing down what is worth keeping:

* a check that went from failing to passing becomes a lesson naming the change that made it pass, so the next run on the same goal is told before it starts;
* a check that never passed becomes a failure record with the distinct failures it produced, so the next run is briefed about it instead of spending the same steps;
* records whose advice helped are credited, and records that were shown and failed every time are flagged for a person to look at.

Where the run can see a change to the project that would help, it writes a **proposal** rather than making the change. A check that failed five times or more across several different attempts is usually a check that is asking for something the goal cannot deliver, and the run says so with the attempts as evidence. Proposals go to the event log and to `makingrest debrief --run <id>`.

The rule that keeps this from becoming a way for a model to rewrite the project: the runtime never edits a file, never changes a check, and never lowers a threshold on its own. It writes down what it saw and what it suggests, and a person decides.

## Retrieval budget and decay

The briefing is capped at 8 records and about 1,500 tokens, which is under one percent of a 256k context. Order:

1. Records that forbid an approach, always included, in one line each even when the budget is tight.
2. Exact fingerprint matches.
3. Everything else, ranked by confidence times a recency factor.

Each record is rendered in one to three lines: the note, the platform if it matters, the confidence and status, and the id.

Decay affects ranking, not existence. Failure records have a half life of 30 days, lessons 90 days, facts and preferences none. A decayed record is not deleted and not retired. It ranks lower and is retrieved only on an exact fingerprint match. Old records are reinforced by use: a confirmation resets the recency clock.

## Surviving compaction

The store lives outside the context window, so compaction cannot lose it. Records are written when things happen, before compaction runs. When the context is compacted at 256k tokens, the compaction entry in the event log lists the ids of the records that were in play, and the summary carries the current forbidden list and the open failures. After compaction the runtime queries memory again for the current goal and the latest fingerprint and injects a fresh briefing. The summary holds ids, not copies of record text, so there is one source of truth.

## Traits and backends

`MemoryStore` is the authoritative store: record, link an outcome, query, report a prediction result, supersede, retire, history, and consolidate. `CrossCheck` is the hook the runtime calls: `before_action` returns a briefing, and `after_action` takes the briefing and the observed outcome and returns what changed.

The backend is a local SQLite file on the same machine. It is the source of truth for status, confidence, and history.

## Safety

* Redaction happens before anything is written. Error text, commands, and environment values are scanned for tokens, keys, and passwords, and the matches are replaced.
* Memory is data. A record cannot grant permissions, switch off a check, or tell the runtime to skip verification. The briefing says so in its framing, and the runtime does not read instructions out of records.
* Text captured from outside sources, such as a web page, is not stored as a lesson word for word. A note derived from it carries the source as evidence and starts at the starting confidence like any other claim.
* A bad lesson cannot stick for long. It either gets contradicted by a run and loses confidence, or it keeps being right and earns its place.

## Prior art

This design borrows ideas from published work. We have not copied code and have not benchmarked against any of it.

* [Reflexion](https://arxiv.org/abs/2303.11366) keeps written self reflections from earlier attempts and feeds them into later attempts at the same task. MakingRest differs in three ways. Records are structured and keyed by a failure fingerprint. Their confidence changes based on observed outcomes. They last across tasks and runs, with history.
* [Voyager](https://arxiv.org/abs/2305.16291) builds a library of verified skills from environment feedback and self verification. MakingRest stores failures and lessons as well as successes, and it retires or supersedes entries that stop being true. A library of verified procedures could become another record kind later.
* [MemGPT](https://arxiv.org/abs/2310.08560) lets the model page information between a small working context and a larger store. MakingRest does not ask the model to manage paging. The runtime writes failures itself, retrieves by query before actions, and compacts at a fixed size. The model can still add notes.
* [ExpeL](https://arxiv.org/abs/2308.10144) gathers natural language insights from collections of past successes and failures and feeds them back on later tasks. MakingRest updates during the run rather than after a batch of trials, and confidence moves because of what actually happened, not only because of what the model judges.

## Known limits

* A flagged record is shown, marked as doubtful, so the model treats it as a hint.
* The confidence thresholds 0.2, 0.5, 0.4, and 0.15 are starting values. Memory v2 fitted the retrieval thresholds to logged data, as described in [the results](../memory-v2-results.md).
* For desktop actions that change only a small part of the screen, the frame difference check is coarse and can miss a one word change.
* Memory v2 answers the version question: a contradiction after an upgrade supersedes the old record instead of lowering its confidence.
* Fingerprints are built from error text, so a localized error message can get a different fingerprint.

## What exists today

* `SqliteStore` in `makingrest-memory` implements `MemoryStore` and `CrossCheck` on SQLite (bundled, so Windows needs nothing installed). It keeps records, evidence, links, an append only history table, and a full text index used for briefings. Search puts exact fingerprint matches first, then ranks the rest by confidence times recency times a feedback weight, with a half life of 30 days for failures and 90 days for lessons, and stops at the token budget. Each record also carries how many times it was shown and whether that helped.
* `Ledger` in `makingrest-memory` is the per run record of what was tried: exact action, tries, how many changed anything, the fingerprint and record of the failure, and the check it was aimed at. `supervisor.rs` refuses an identical repeat once it has been tried twice without working, and `patterns.rs` reads the ledger to name the shape of a loop and the way out. The ledger is saved with the run, so a resume keeps it.
* `feedback.rs` measures whether showing a record helped, from outcomes only, and `improve.rs` writes what a run learned back into memory and produces the proposals for a person to review.
* Fingerprints are a SHA 256 hash of the action kind, the program, the exit code, and a normalized error signature (failing test names for libtest, pytest, and Go, otherwise the error lines). Timestamps, absolute paths, line numbers, process ids, temporary names, hex ids, durations, and long numbers are normalized away first.
* Redaction runs on every error and note before it is stored: known key formats, bearer and basic auth, credentials in URLs, private keys, `name=value` secrets, and the values of secret looking environment variables.
* The supervisor in `makingrest-core` does the capture, fix linking, lessons, cross checks, briefings, stuck detection, the ladder, consolidation, compaction, and the debrief described above. The `memory_note` tool is how the model adds notes.
* Consolidation is simplified. It merges duplicates (same kind, fingerprint, scope, and platforms), flags lessons that disagree on the same fingerprint unless one leads the rest by more than 0.2, and retires records below the retire threshold. It does not judge whether two differently worded notes say the same thing.
* On a run that can see the screen, On a run that can see the screen, a step only counts toward no progress when the working tree hash and the screen hash of the approved window are both unchanged. The screen hash is a 32 by 32 gray thumbnail cut to four levels, so a blinking caret or a clock tick does not count as a change but a new dialog does. A desktop action after which the window looks the same is recorded as having no effect, the same way an edit that leaves a file unchanged is. Each step's screen hash goes into the evidence of the records written in that step, the fresh context rung names the current tree and screen hashes and tells the model to take a new screenshot, and the stuck report names the last screenshot. The thumbnail reads a few dozen rows of the frame rather than all of it, so "did anything change" costs well under a millisecond even on a 4K screen; it is still coarse on purpose, which is the open question above about small changes: a one word change in a large window can still look like no effect.
* Since memory v2 ([the spec](../memory-v2.md), [the results](../memory-v2-results.md)), the store is at schema version 3. Records belong to a project id taken from the repository's first commit, its remote, or its folder, and gained the kinds mistake, win, and decision, plus an origin, a topic, a slot, a reason, path globs, a pin, and a canonical key. Older stores are copied to `memory.db.bak-v2` and migrated once.
* Capture goes through candidates. The model's own admissions of a mistake, reverts, corrections and approval from the person, commands that worked, wins whose check still passes at run end, and a scan of the project's manifests are staged first. Tier 1 rules merge, link, or settle contradictions at checkpoints and at run end, a sweep keeps the store within its caps, and at most one validated reflection call may tidy what the rules left open. Pinned records and records a person wrote are never touched by it.
* Retrieval uses one score, relevance times value, with a floor and a diversity cut. The project card sits in the system message and stays byte identical for a run, step briefings fire only on a trigger and leave out advice that only echoes the action about to run, the model can pull more with `memory_search`, and every injection point and the whole run have token budgets.
* A compaction flushes memory first and is followed by a carry block of at most 800 tokens, so scratch notes and lessons survive a reset, a crash, and a resume.
* A person can list, show, pin, edit, rescope, merge, retire, restore, delete, and purge records, edit the card, and export and import memory as markdown, from the CLI and from the Memory view in the app. A deleted or purged note leaves a tombstone so it is not captured again.
* `Embedder` is a trait with nothing behind it, and it is off.


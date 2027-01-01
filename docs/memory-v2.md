# Memory design

For people changing the memory code. [usage.md](usage.md#memory) covers using it and [cheat memory](cheat-memory.md) covers games. Comments in the code refer to the sections here.

Memory should make the next run on a project cheaper and better without growing into a log. The runtime writes it, tests it against what happens, and corrects it.

## Tiers and scopes

Narrowest first: run scratch (one run, 600 tokens), project records with `paths`, project, global. The narrower scope wins for the same `slot` or key. Game scopes sit beside these.

A project is identified by its repository's first commit, else its `origin` URL, else its folder path. A project record never shows in another project. A project lesson becomes global through the sweep's [promotion rule](#curation-loop), or when a person moves it.

## Data model

Kinds are failure, lesson, fact, preference, mistake, win, and decision. A record has a trigger (140 characters), an action (240), and a reason (160). `ckey`, the canonical key, is a hash of the normalized trigger and action. A `slot` such as `cmd.test` holds one value. The schema is in `crates/makingrest-memory/src/sqlite.rs`.

**Confidence** starts at 0.5, or 0.8 for a person's note. A confirmation closes 20 percent of the distance to 1.0 and a contradiction halves it. Records are flagged below 0.4 and retired below 0.15. A separate score tracks whether showing a record helped.

Records are never silently deleted: every change has a history row, and only a purge removes content.

## Capture

Failures are written at once, with a fingerprint of the normalized error. Everything else is staged as a candidate, at most 40 per run:

- **Self admitted mistakes**, from the model's own words only. Score 0.5, plus 0.3 when a revert or failure backs it up, plus 0.2 when the correction is stated. Below 0.6 it must recur.
- **Corrections** you type.
- **Wins:** a fix whose check still passes at run end, a check that went from failing to passing, or a build or test command that worked. At most 5 per run.
- **Project knowledge:** a scan of manifests and instruction files, at most 300 ms and 2,000 files, starting at 0.7.

## Curation loop

**Tier 0**, every step: stage candidates and drop repeats by key.

**Tier 1**, rules only, when a check passes, before compaction, and at run end:

1. Find neighbors by key or slot, then the top 20 full text matches.
2. Similarity 0.8 or more: merge.
3. 0.6 to 0.8: link, and queue the pair for tier 2.
4. Same slot, different value: a contradiction.
5. New: promote at weight 0.7, with evidence from two steps, or when it comes from a person, a win, or the scan.

The sweep runs at run end, at run start when the last one is over a week old, and on `makingrest memory tidy`. It lowers the rank of old records (half lives: failure 30 days, mistake 60, lesson 90, win 120), rechecks scan facts, retires weak records, and caps the store at 300 per project and 100 global. A record confirmed in three runs is core.

It also makes a lesson global, with no approval step. The lesson must be active in at least three projects, have held in at least two runs, and name no path or project. One that is pinned or written by a person stays put, and so does one a person dismissed, deleted as a global note, or moved back to its project.

**Tier 2**, at most one model call at run end: up to 25 candidates in and a list of `ADD`, `UPDATE`, `MERGE`, `RETIRE`, or `NOOP` out. The runtime validates each one, and none may touch a pinned or human record.

**Contradictions.** The slot value that last worked in a verified run wins. Between opposite lessons, a lead of 0.2 decides; otherwise both are flagged until the next outcome.

## Retrieval and the injection budget

Score is `relevance * confidence * usefulness * recency * scope weight`. Relevance is 1.0 for an exact fingerprint, else 0.6 for words, 0.2 for paths, and 0.2 for topic. Nothing under 0.15 is shown, nor a record 0.7 similar to one already chosen. An `Embedder` could add a fourth term to relevance, but nothing implements it.

| Where | Most tokens |
| --- | ---: |
| Run start, including the 450 token project card | 1,200 |
| One step, up to 3 records, only when something triggers it | 300 |
| Stuck | 600 |
| After compaction | 1,500 |
| `memory_search`, up to 5 records | 400 |
| Whole run, or 5 percent of the context window if lower | 12,000 |

The card's quotas are commands 120, layout 120, conventions 80, gotchas and decisions 80, and global preferences 50. A record shown in the last 10 steps is skipped.

## Surviving compaction

Nothing lives only in the context window. Before a reset, capture and tier 1 run. The brief after it has a carry block of at most 800 tokens: open requirements, game facts, binary findings, scratch notes, result handles, and the tool profile, read fresh from the store. A binary under investigation has its `re_analysis_case` there: id, revision, and exact next action are placed before everything else, then completed stages, what was ruled out, and what is open. An analysis job of the case that did not finish is named with its id and progress, and `re_analysis_collect` resumes it. Summaries are never a source of memory.

## Safety

1. Text is redacted before every write and edit.
2. Memory is data. It cannot grant a permission, skip a check, or change a tool.
3. Tool output and web pages never become records word for word.
4. Length caps apply to every write.
5. The sweep never makes a lesson that names a path or project global. Before any record is created in or moved to global scope, secrets, account and host names, URLs, IP addresses, hardware identifiers, absolute paths, and project names are removed from its free text; project-specific path globs and file checks are cleared.
6. The runtime never edits project files because of a record. `makingrest debrief` prints what a run suggests changing.

## Settings, UI, and CLI

`[memory]` also accepts `capture_self_admissions`, `capture_corrections`, `capture_wins`, `scan_reasoning`, `reflect_model`, and the budgets `start_budget`, `step_budget`, `stuck_budget`, `compaction_budget`, and `run_budget`. A person can pin, edit, move, merge, retire, restore, delete, or purge a record. Delete and purge leave a tombstone so it is not captured again. All of this is optional: nothing waits for approval.

## Migration from the current store

1. A v2 store is copied to `memory.db.bak-v2` once, then upgraded in place.
2. Records keep their ids, history, and feedback.
3. Old project records are claimed by the first folder with the same name.
4. The first tidy normalizes old free text notes.

There is no downgrade except the backup.

## Metrics and evals

`makingrest memory stats` prints tokens by phase, curation tokens, store health, and `repeat_rate`: the share of a run's failures already on record from an earlier run. Failures at step 0 do not count.

Scenarios, all in `cargo test` with fake models:

1. Learn then avoid: run 2 does not hit run 1's trap.
2. A self admitted mistake reaches the next run.
3. Only a fix that stuck is a win.
4. A lesson survives compaction.
5. 30 near duplicates become at most 3 records.
6. The verified one of two slot values wins.
7. No injection exceeds its budget.
8. A web page cannot plant a record.

| Target | Limit |
| --- | --- |
| Retrieval, on the golden corpus | Recall at 5 of 0.8 |
| Self admission detector | Recall 0.8, precision 0.9 |
| Tier 0 | 2 ms a step |
| Tier 1, 2,000 records and 40 candidates | 200 ms |
| Memory's share of input tokens | 5 percent. Missed on very short runs, so printed and not asserted |

Print the comparison of memory on and off with `cargo test -p makingrest-core --test memory_eval -- --nocapture`.

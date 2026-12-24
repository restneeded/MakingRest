# Memory v2 results

What [memory v2](memory-v2.md) measured, against the code before it. Every number comes from a test in `cargo test --workspace` with a fake model, on Windows 11 with PowerShell 5.1. Shell commands are shorter on Linux and macOS, so token counts there are a little lower.

## How it was measured

1. The A/B report is `memory_on_versus_off_on_the_learn_then_avoid_scenarios`. Print the table with `cargo test -p makingrest-core --test memory_eval -- --nocapture`.
2. Each scenario runs twice on the same project, each run in a fresh folder. Memory off is what `[memory] enabled = false` gives a run. Memory on runs with `curate = "rules"` and with the default `curate = "balanced"`.
3. In the build trap, the build fails until `ready.flag` exists and says so. In the config key scenario, the model sets the wrong key, the check fails without naming the right one, and only the model's own admission does.
4. Tokens are estimated at one per four characters. A provider also bills the tool definitions sent with every request, so the table shows both.
5. With memory off, a repeat is a failure in run 2 with the same fingerprint as one in run 1.

## Baseline

The build trap on the code before memory v2, which `learn_then_avoid_baseline` still compares against:

| | Run 1 | Run 2 |
| :--- | ---: | ---: |
| Steps | 5 | 4 |
| Hit the trap | yes | no |
| Memory tokens, start | 91 | 497 |
| Memory tokens, step | 153 | 538 |
| Memory tokens, total | 244 | 1,035 |
| Injections | 2 | 3 |
| Input tokens (estimated) | 2,926 | 5,490 |
| Memory share of input tokens | 8.3% | 18.9% |

It already avoided the trap, but showed all five records in the store where one line would have done, and showed some twice.

Two counting rules date from then. Failures at step 0 are left out of `repeat_rate`, because the checks that run before the first step fail only because the goal is not met yet. A stuck consult that finds nothing counts its one line in the event's tokens, but has no row in `injections`.

## Memory on versus off

| Scenario | Memory | Run | Verified | Steps | Message tokens | Tool definition tokens | Memory tokens | Start pack | Share of messages | Share of billed input | Curation tokens | Repeats |
| :--- | :--- | ---: | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :--- |
| build trap | off | 1 | yes | 5 | 2,659 | 4,130 | 0 | 0 | 0.0% | 0.0% | 0 | 0 of 1 |
| build trap | off | 2 | yes | 5 | 2,659 | 4,130 | 0 | 0 | 0.0% | 0.0% | 0 | 1 of 1 |
| build trap | on, rules | 1 | yes | 5 | 2,659 | 4,130 | 0 | 0 | 0.0% | 0.0% | 0 | 0 of 1 |
| build trap | on, rules | 2 | yes | 4 | 2,819 | 3,304 | 246 | 59 | 8.7% | 4.0% | 0 | 0 of 0 |
| build trap | on, balanced | 1 | yes | 5 | 2,659 | 4,130 | 0 | 0 | 0.0% | 0.0% | 839 | 0 of 1 |
| build trap | on, balanced | 2 | yes | 4 | 2,819 | 3,304 | 246 | 59 | 8.7% | 4.0% | 626 | 0 of 0 |
| config key | off | 1 | yes | 5 | 2,736 | 4,130 | 0 | 0 | 0.0% | 0.0% | 0 | 0 of 1 |
| config key | off | 2 | yes | 5 | 2,736 | 4,130 | 0 | 0 | 0.0% | 0.0% | 0 | 1 of 1 |
| config key | on, rules | 1 | yes | 5 | 2,736 | 4,130 | 0 | 0 | 0.0% | 0.0% | 0 | 0 of 1 |
| config key | on, rules | 2 | yes | 2 | 1,442 | 1,652 | 233 | 104 | 16.2% | 7.5% | 0 | 0 of 0 |
| config key | on, balanced | 1 | yes | 5 | 2,736 | 4,130 | 0 | 0 | 0.0% | 0.0% | 740 | 0 of 1 |
| config key | on, balanced | 2 | yes | 2 | 1,442 | 1,652 | 233 | 104 | 16.2% | 7.5% | 0 | 0 of 0 |

What the table shows:

1. With memory off, run 2 walks into the same trap. With memory on it avoids it: the build trap saves one step, and the config key run takes 2 steps instead of 5.
2. Memory pays for itself. Counting what a provider bills, run 2 of the build trap reads 6,123 tokens with memory against 6,789 without, and run 2 of the config key 3,094 against 6,866.
3. The 5 percent share target is met only on the build trap, with tool definitions counted (4.0%). One lesson costs about 230 tokens, a large share of a run of 2 to 5 steps, so the test asserts a ceiling of 300 memory tokens for run 2 instead.
4. Balanced curation spent 626 to 839 tokens in three of the four runs and changed nothing here. The fake model's reply is a fixed no op, so this says nothing about a real model's reflection. The default stays `balanced`.
5. Against the baseline, run 2 of the build trap injects 246 memory tokens, down from 1,035.

## Tuning

### What the scenario logs showed, and what changed

1. **Echoed advice.** Step briefings found records whose advice was the action about to run, and credited them as helpful for nothing. They now leave out advice that names that action, or one that already worked in the run's recent steps. This is `without_echoes` in `crates/makingrest-core/src/memory_glue.rs`.
2. **The diversity rule compared hashes.** Canonical keys are SHA-256 hashes, so two different records always looked unlike. The rule now compares trigger and action text.
3. **Forbid lines repeated every step.** They now follow the rule that skips a record shown in the last 10 steps. The runtime refuses the forbidden action either way.

### The golden corpus sweep

`the_tuning_sweep_keeps_the_defaults_on_the_frontier` in `crates/makingrest-memory/tests/retrieval.rs` runs the golden corpus (200 records, 60 queries) for each floor and diversity value. It adds 20 off topic queries that share one word with one record, and two probes: a fresh record at confidence 0.45 that matches its query in full, and a record at confidence 0.8 found only by its path glob.

| Floor | Diversity | Recall at 5 | Precision at 5 | Noise per off topic query | Weak record found | Path only record found |
| ---: | ---: | ---: | ---: | ---: | :--- | :--- |
| 0.10 | 0.6 to 0.8 | 1.000 | 0.300 | 1.50 | yes | yes |
| 0.15 | 0.6 or 0.7 | 1.000 | 0.748 | 1.50 | yes | yes |
| 0.15 | 0.8 | 1.000 | 0.700 | 1.50 | yes | yes |
| 0.20 | 0.6 to 0.8 | 1.000 | 0.990 | 1.50 | yes | no |
| 0.25 | 0.6 to 0.8 | 1.000 | 0.990 | 1.50 | yes | no |
| 0.30 | 0.6 to 0.8 | 1.000 | 1.000 | 1.50 | no | no |

The floor stays at 0.15 and the diversity cut stays at 0.7. A higher floor lifts precision on this corpus. But path relevance is 0.2 times confidence, so above 0.15 a record found only by its path globs would need a confidence of 1.0 to be shown, and the first touch of a path would bring nothing. At 0.30 a fresh record at confidence 0.5 or below that matches in full is hidden too. The test fails if any setting that keeps recall and both probes beats the default's precision.

The noise column does not move with the floor. See open question 2.

### Thresholds not changed

Too little logged data exists to move the curation thresholds: 0.8 and 0.6 for Jaccard, the 6.0 weight trigger, and the caps. `RetrievalTuning` and `SqliteStore::with_tuning` are there to fit retrieval again once real runs have logged enough.

## Targets

| Target | Result | Test |
| :--- | :--- | :--- |
| Start pack at most 1,200 tokens in every test | Met. At most 104 on the scenarios. | `memory_on_versus_off_on_the_learn_then_avoid_scenarios`, `learn_then_avoid_baseline` |
| `repeat_rate` 0 on learn then avoid | Met on both scenarios, both curation levels | `memory_on_versus_off_on_the_learn_then_avoid_scenarios` |
| Memory share at most 5 percent | Partly. 4.0% and 7.5% of billed input, 8.7% and 16.2% of message text | printed by the same test |
| Recall at 5 of 0.8 or better | Met: 1.0, with precision at 5 of 0.748 | `the_golden_corpus_meets_recall_and_precision_targets` |
| Self admission detector: recall 0.8, precision 0.9 | Met: 0.94 and 0.91 on 64 sentences | `admission_corpus` |
| Tier 0 under 2 ms a step | Met: under 1 ms in a debug build | `tier_zero_capture_stays_under_two_milliseconds_a_step` |
| Tier 1 under 200 ms on 2,000 records | Met: about 100 ms in a release build | `tier_one_on_two_thousand_records_takes_under_200_ms` |
| Scan under 300 ms on this repository | Met: 3 ms for 245 files, not cut short | `scanning_this_repository_takes_under_300_ms` |
| Every scenario from the spec | Met: learn then avoid, self admission, win that stuck, compaction survival, dedupe, contradiction, budget properties, prompt injection | the tests in `crates/makingrest-core/tests` and `crates/makingrest-memory/tests` |

## The embedding term

`Embedder` is a trait in `crates/makingrest-memory/src/retrieve.rs`, and nothing implements it. A host that attaches one adds `0.2 * cosine` to the relevance of records the other sources found. It never finds records on its own. The config accepts only `embeddings = "off"`.

## Open questions

1. Should the memory share target apply only past a minimum run length, or count billed input?
2. Scores are relative to each query's best match, so an off topic query that shares one word still gets about 1.5 records at every floor. A term for how much of the query a record covers would help, but would also lower long goal queries, so it needs its own corpus first.
3. The lesson written when a failure is fixed, and the debrief lesson for a passed check, are written directly and do not merge with the win for the same fix. In the build trap three records say the same thing. Sending those writes through the candidates would remove most of what run 2 still injects.

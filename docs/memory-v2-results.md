# Memory v2 results

This file records what memory v2 measured at the end of the memory v2 work, against the [starting baseline](memory-v2-baseline.md). Every number comes from a test that runs in `cargo test --workspace` with the fake model, on Windows 11 with PowerShell 5.1. On Linux and macOS the shell commands in the scenarios are shorter, so token counts are a little lower.

## How it was measured

1. The A/B report is `memory_on_versus_off_on_the_learn_then_avoid_scenarios` in `crates/makingrest-core/tests/memory_eval.rs`. Run it with `cargo test -p makingrest-core --test memory_eval -- --nocapture` to print the table.
2. Each scenario runs twice on the same project, each run in a fresh folder. Memory off is what `[memory] enabled = false` gives a run: an empty store of its own, and no capture, scan, or curation. Memory on runs once with `curate = "rules"` and once with the default `curate = "balanced"`.
3. The scenarios are driven by `ReactiveModel`, which reacts to what is in its request. Scenario 1 is the build trap from the baseline: the build fails until `ready.flag` exists, and the build says so. Scenario 2 is the config key: the model sets the wrong key, the check fails without naming the right one, and the model admits "I was wrong, the config key is `max_steps`". So the lesson can only come from the self admission.
4. Tokens are estimated at one per four characters. The fake model counts only the message text as input. A provider also bills the tool definitions sent with every request, so the table shows both, and the memory share both ways.
5. `repeat_rate` with memory on comes from the store, as `makingrest memory stats` computes it. With memory off the store knows nothing, so a repeat is counted when a failure in run 2 has the same fingerprint as one in run 1.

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

1. With memory off, the second run walks into the same trap and takes the same steps. `repeat_rate` is 1.
2. With memory on, the second run of both scenarios avoids the trap. `repeat_rate` is 0. The build trap saves one step, and the config key run finishes in 2 steps instead of 5.
3. Memory pays for itself. Counting what a provider bills, run 2 of the build trap reads 6,123 tokens with memory against 6,789 without it, and run 2 of the config key reads 3,094 against 6,866. The test asserts that run 2 with memory reads fewer tokens than without it.
4. The memory share target of 5 percent is met on the build trap when tool definitions are counted (4.0%), and missed on the config key (7.5%). Counting messages only, as the baseline did, it is missed on both (8.7% and 16.2%). The config key run is only 2 steps long. About 230 tokens are what one lesson costs to carry, and that is a large share of a tiny total. The test prints the share and asserts a ceiling of 300 memory tokens per second run instead. See open question 1 below.
5. Balanced curation sends one reflection call at run end in three of the four runs, for 626 to 839 tokens, and in these scenarios the reply changes nothing. Rules only spend nothing and reach the same result. See open question 2 below.

Against the baseline, run 2 of the build trap now injects 246 memory tokens, down from 1,035 at the start and 406 after the retrieval work. Its share of message tokens fell from 18.9% to 8.7%. Run 1 injected 244 tokens at the start and now injects none, because nothing memory could show it was new to the model.

## Tuning

The design's thresholds were starting values. The evaluation fitted them to two kinds of logged data: the injection events and records of the scenario runs, and a sweep over the golden corpus.

### What the scenario logs showed, and what changed

1. **Echoed advice.** A step briefing is retrieved with the words of the action about to run, so it found records whose advice was that same action. Before writing `ready.flag`, run 2 was shown three records that all said "write `ready.flag`", 160 tokens. Before the build it was then shown two more saying the same thing, which the model had done one step earlier. Worse, the cross check counted the action as following that advice, so those records earned "helped" credit for nothing. Pre action briefings now leave out advice whose action names the action about to run, or one that already worked in the run's recent steps. Warnings, forbid lines, exact matches, and facts stay. This is `without_echoes` in `crates/makingrest-core/src/memory_glue.rs`.
2. **The diversity rule compared hashes.** The rule that skips a record too much like one already chosen compared canonical keys, but a canonical key is a SHA 256 hash. Two different records always looked about 0 percent alike, so the rule only ever cut exact canonical duplicates. The earlier retrieval test passed because its two records differed only by stop words. The rule now compares trigger and action text. In the scenario logs, a lesson and a win that both said "when the build fails, write `ready.flag`" are 0.79 alike and are now cut at 0.7.
3. **Forbid lines repeated every step.** Forbid lines were exempt from the rule that skips a record shown in the last 10 steps, so in the config key scenario one forbid line was shown three steps running, 290 tokens. The runtime already refuses the forbidden action with the record named, so the line now follows the repeat rule like any other. It still skips the card and learned checks.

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

The noise column does not move with the floor. An off topic query that shares one word with one record still gets that record about 1.5 times per query. That is the BM25 normalization question carried from the retrieval work: scores are normalized against the best match of each query, so a single shared word scores as if it were a full match. See note 3 below.

### Thresholds not changed

Too little logged data exists to move the curation thresholds: 0.8 and 0.6 for Jaccard, the 6.0 weight trigger, and the caps. These scenarios merge nothing near those lines. The sweep harness (`RetrievalTuning` and `SqliteStore::with_tuning`) is there to fit retrieval again once real runs have logged injections and feedback.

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

`Embedder` is a trait in `crates/makingrest-memory/src/retrieve.rs`, and nothing implements it. When a host attaches one, it adds `0.2 * cosine` to the relevance of records the other sources found, and nothing else changes. It never finds records on its own, so no vector store is needed. The config accepts only `embeddings = "off"`. The tests are in `crates/makingrest-memory/tests/adapters.rs`.

## Notes on the numbers

1. The 5 percent memory share target is hard to meet on runs of two to five steps, where carrying one lesson costs a share of a tiny total. Should the target apply only past a minimum run length, or count billed input including tool definitions?
2. Balanced curation spent 626 to 839 tokens per run on a reflection that changed nothing here. The design left the choice between `balanced` and `rules` to these numbers. On these scenarios `rules` reaches the same result for nothing. The fake model's reply is a fixed no op, so this says nothing about what a real model's reflection is worth. The default stays `balanced`, as the brief decided.
3. BM25 normalization: keep scores relative to each query's best match, or blend in how much of the query a record covers? The sweep shows 1.5 noise records per off topic query at every floor. A coverage term would also lower the score of long goal queries, so it needs its own corpus first.
4. Some redundancy is left, and it comes from capture, not retrieval. The v1 paths (the lesson written when a failure is fixed, and the debrief lesson for a check that passed) still write records directly, so they do not go through tier 1 and do not merge with the v2 win for the same fix. In the build trap, three records say "write `ready.flag` and `done.txt` to pass the check". Routing those writes through the candidate pipeline would remove most of what run 2 still injects.

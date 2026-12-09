# Memory v2 baseline

This file records what memory costs and does today, before any of the memory v2 design changes behavior. It is the starting point of [memory v2](memory-v2.md). The finished work is measured against these numbers in [the results](memory-v2-results.md).

## How the numbers were measured

Every time memory text reaches the model, the supervisor now writes one row per record to the `injections` table in the memory store and one `Memory` event with `action` set to `injected`, the phase, the record ids, and the estimated tokens of the whole text. Tokens are estimated at one per four characters, the same rule the briefing budget uses.

There are four injection points in the current code:

1. Start: the goal briefing queued before the first step.
2. Step: a briefing before a risky or repeated action, and the briefing right after a failure that memory has seen before.
3. Stuck: the memory consult rung, and the goal briefing that follows the fresh context rung.
4. Compaction: the goal briefing added to the compaction brief.

Pull had no source at that point. It came with the `memory_search` tool in the retrieval stage of memory v2.

`makingrest memory stats` reads every run in a state folder and prints memory tokens by phase, the share of input tokens, `repeat_rate`, `warned_repeat_rate`, and store health. It works on any existing state folder. Runs from before phase 0 have no injection events, so they show zero memory tokens.

## The learn then avoid scenario

The scenario is described in `fixtures/memory/learn-then-avoid/README.md` and runs in `cargo test` as `learn_then_avoid_baseline` in `crates/makingrest-core/tests/memory_baseline.rs`. It uses the `ReactiveModel` test helper, which reports one token per four characters of each request as its input usage. Two runs share one memory store and one project. Each starts in a fresh folder.

Numbers from Windows 11, PowerShell 5.1:

| | Run 1 | Run 2 |
| :--- | ---: | ---: |
| Verified | yes | yes |
| Steps | 5 | 4 |
| Hit the trap | yes | no |
| Memory tokens, start | 91 | 497 |
| Memory tokens, step | 153 | 538 |
| Memory tokens, total | 244 | 1,035 |
| Injections | 2 | 3 |
| Input tokens (estimated) | 2,926 | 5,490 |
| Memory share of input tokens | 8.3% | 18.9% |
| Distinct failures | 1 | 0 |
| `repeat_rate` | 0 | none (no failures) |
| `warned_repeat_rate` | none | none |

On Linux and macOS the build command is shorter, so the token counts are lower. The test pins the steps, the rules that fired, the repeat counts, and the number of injections exactly, and the token counts to a band.

## What the baseline shows

1. The current code already avoids the trap on this scenario. The start briefing finds the failure and its lesson because the goal shares the word "build" with the failed command, so run 2 saves a step.
2. That briefing is not selective. In run 2 the start briefing carries all five records in the store (497 tokens), including the start check failure and the debrief note, where one line about `ready.flag` would have done.
3. The same records are shown again within the run. Run 2 got a step briefing at step 0 for the start check and another at step 1 that repeated three records already in the start briefing. Memory was 18.9% of the input tokens in run 2, well over the 5 percent target in the spec.
4. Each injection is counted once. The text stays in the conversation and is sent again with every later request until a compaction drops it, so the real share of input tokens is higher than the figure above.

## Where this baseline differs from the design

1. The `injections` table was created at the start with `CREATE TABLE IF NOT EXISTS` and does not change `user_version`. The later schema v3 migration finds it already there.
2. `repeat_rate` matches failures to earlier records by fingerprint only, because the canonical key was added later. A record counts as earlier when it was written before the run started.
3. Failures recorded at step 0 are left out of `repeat_rate`. They come from the checks the runtime runs before the first step, which fail because the goal is not met yet. Counted, they would make every second run of the same goal a repeat, and run 2 above would show a `repeat_rate` of 1.
4. A stuck consult that finds nothing still sends one line of text. That line is counted in the event's tokens but has no row in `injections`, because a row needs a record id.

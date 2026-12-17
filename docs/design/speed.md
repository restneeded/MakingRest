# Speed audit and plan

Goal: with a model that writes 300 tokens a second, the harness should never be what a run waits on. Every second the harness spends between a model reply and the next request is a second the model sits idle, and at that speed a second is 300 tokens of work.

## How it was measured

All numbers below were taken offline, on this machine, with no model provider:

* A scripted model (`fake:`) and a local stand-in for an OpenAI compatible server that records every request and answers at once. With the model taking no time, everything left is harness.
* A copy of this repository (221 files) and a generated project of 15,000 files as working folders.
* The 80 earlier live runs under `.makingrest/` (1,335 model replies with free models), for what real models do: output tokens per step, tool calls per reply, how long tools and checks took, and how often a handoff was sent back.
* Offline timing of the frame code on 1080p, 1440p, and 4K frames.

Nothing on the screen was captured: the desktop findings come from reading the code and timing the frame processing.

## Findings

### 1. Checks run far more often than they need to (the biggest cost)

In a planner and executor run with an instant model, 6.0 of the 7.5 seconds went to running the one check, five times over:

| When | Why it runs |
| --- | --- |
| Run start | baseline, expected to fail |
| Before the handoff | `broken_checks`: can it run at all |
| Before the handoff, again | `checks_already_pass`: does it already pass |
| Executor start | the executor's own baseline, on the same tree as the two before |
| Executor finish, then planner finish | claims, the second on a tree the first already checked |

A check that is a small PowerShell command costs 0.8 to 1.2 s a run; across the live runs the median was 0.76 s. A real check such as `cargo test` or a build costs tens of seconds, and it is run four or five times per handoff, most of them on a working folder that has not changed since the last run.

### 2. Every shell command starts a new PowerShell

`shell` running `echo hi` takes 0.69 s, nearly all of it Windows PowerShell 5.1 starting up. In the live runs `shell` had a median of 0.82 s and was 235 of the 237 seconds spent in tools; reading, editing, and writing files take under 5 ms. Checks are run the same way, so they pay it too. A check written as `powershell -Command "..."` pays it twice.

### 3. Handoffs sent back cost a planner turn each

Of 235 handoff results in the live runs, about 150 were refusals: 94 "too vague", 24 the wrong number of tasks for `delegate_parallel`, 15 a problem in one task, 9 overlapping areas. Each one makes the planner, the larger model, write the whole handoff again, typically 500 to 1,500 tokens: two to five seconds at 300 tokens a second, plus the time to first token. These were weaker free models, but the cost per refusal holds for any model.

### 4. Models make one call per reply

84% of replies had a single tool call, though reading three files or running a search and a read are independent. Each extra reply is a full round trip: time to first token plus the reply. The prompts only suggest batching in reverse engineering mode, and the runtime runs several calls in one reply one after another.

### 5. Output tokens per step

A median of 120 and a mean of 276 output tokens per step, most of it reasoning. At 300 tokens a second that is 0.4 to 0.9 s a step. The prompts do not ask for short replies, and executors use the same effort setting a person sets for them.

### 6. The harness's own work per step is small

Between a tool result and the next request the harness takes 2 to 4 ms on a small project and 17 ms on 15,000 files (the working folder fingerprint, with file digests cached). Building the request, memory, and the event log are all inside that. The HTTP connection is reused across steps and streams are read to the end, so there is no handshake per request. Startup before the first request is about 0.25 s, plus the baseline check.

### 7. Prompts are lean and cache friendly

A single run sends a 2 KB system prompt and 10 KB of tool definitions (15 tools); a planner 8.5 KB and 13 KB; an executor 3.5 KB and 11.5 KB. Each request only appends to the one before, so a provider's prompt cache holds, and old screenshots are dropped in batches for the same reason. Some tools are always sent though rarely used: `github` alone is 1.8 KB, and the six git tools together 3.7 KB, about a third of the tool text. There is a typo in the base prompt ("you you keep working").

### 8. Computer control

The design is already careful: a window that is already still is confirmed in one poll, the window is shown after an action in the same reply, `desktop_batch` runs many steps in one call, and the UI tree is read with a cache request. What remains:

* Window captures use `PrintWindow` with full content rendering, which makes the app redraw itself. Settling takes at least three captures (before, and two matching polls 30 ms apart), and showing the window takes one more.
* Desktop duplication is built for each capture and released straight after; building it costs far more than copying a frame.
* Fixed waits: 50 ms after a focus change (twice when it is refused) and 120 ms after raising a covered window, where polling would usually finish in a few milliseconds.
* Each screenshot shown is resized and encoded serially, 25 to 30 ms at 1080p to 4K, and the element list is read after it rather than at the same time.
* The fingerprint behind settling, the 32 by 32 gray grid, takes 0.1 to 0.2 ms; that is not a cost.

## Plan

Each phase ends with the full test suite passing, the offline benchmark run again to show what it saved, and an installer.

### Phase 0: a benchmark to hold every phase to

* Turn the stand-in server and scripted runs into `makingrest bench`: a single run, a planner with one handoff, side by side work, and a run with checks, each timed offline. It reports the harness time per step, how many times checks ran, time in tools, and request sizes.
* Done when it gives the numbers above for the current code, so each phase can show its saving.

### Phase 1: run each check once per state of the working folder

* Keep each check's verdict with the fingerprint of the working folder (and the screen, for visual checks) it ran on. A check asked again on the same fingerprint returns the kept verdict instead of running.
* One run answers both pre-handoff questions, and the executor's baseline uses the planner's verdict when the tree is the same. The planner's finish after an executor that verified the same checks on the same tree does not run them again.
* Run independent checks at the same time, with a setting to keep them one at a time for checks that share a build folder.
* Expected: from five check runs per handoff to two, saving whole check durations, which is seconds with small checks and minutes with builds and tests.

### Phase 2: a shell that stays open

* One PowerShell kept running per run (and per executor), sent each command on its standard input with markers around its output and exit code. The working directory and the UTF-8 settings are set before each command.
* A command that times out or is stopped ends that PowerShell and its child processes, as today, and a fresh one is started in the background, so the next command does not wait for it. One is started at run start, while the first model request is in flight.
* Checks run in a PowerShell of their own, so nothing the agent's commands left behind can change a verdict. `powershell -Command "..."` checks are unwrapped and run directly in it.
* Expected: `shell` from 0.7 to 0.8 s to tens of milliseconds, and the same for every check run.

### Phase 3: fewer round trips

* Handoffs: the runtime fills in what it can (it already takes `owns` from the task's actions) and sends back one refusal that lists every problem at once. The planner can answer a refusal with only the fields that were missing instead of writing the handoff again. A single task in `delegate_parallel` goes out as a `delegate`, as do the other shapes the runtime can read.
* Several calls in one reply: the prompts tell the model to put independent reads, searches, and looks in one reply, and the runtime runs the calls that only read (read_file, the git read tools, memory_search, ui_tree) at the same time.
* Short replies: the prompts ask for no narration between tool calls. An executor effort default for fast models, shown next to the model in Settings.
* Expected: a third fewer planner turns in runs like the live evals, and fewer, fuller replies everywhere.

### Phase 4: faster computer control

* Settle from desktop duplication kept open while a run is using the screen (released after a few idle seconds): a frame that did not change, by its dirty regions, counts as still, without a capture and fingerprint per poll. `PrintWindow` stays for covered windows.
* Windows Graphics Capture for an approved window that is covered, with its frame pool kept for the run, instead of making the app redraw on every capture.
* Poll for the foreground and for a raised window instead of the fixed 50 and 120 ms waits.
* Read the element list while the screenshot is resized and encoded, and reuse it when the screen has not changed since it was read.
* A faster resize and JPEG encode.
* Expected: a click that changes nothing on screen confirmed in under 20 ms, and the shown window after an action ready about 50 ms sooner.

### Phase 5: prompts and tools

* Send `github` only when a GitHub token is set. Fold the read-only git tools into one `git` tool. Executors working side by side do not get the tools for commits and branches, which the runtime handles.
* Trim the planner prompt, which is the longest, and fix the typo. Keep stable text first and changing text last, so the cache keeps holding.
* Measure each change with the benchmark's request sizes, and against the eval cases once a provider can be used again, so nothing is trimmed that models needed.

### Phase 6: off the critical path

* Start the next model request as soon as the tool results are in, and do the per-step bookkeeping (the working folder fingerprint, memory capture, stuck signals) while it is in flight. A stuck signal still stops the run; it acts on the request already sent.
* When a reply has several tool calls, start running each one that only reads as soon as its arguments have arrived in the stream.
* Expected: the harness's own time per step, now 3 to 17 ms, close to none.

## Order and what to expect

Phases 1 and 2 are the bulk of it and are safe: they change how often and how quickly the same commands run, not what runs. Phase 3 saves the most model time but changes what models are asked, so it is checked against the evals. Phase 4 is for computer control specifically. Phases 5 and 6 are smaller savings on top.

## What was done

Measured with `makingrest bench` on this machine, Windows PowerShell 5.1, before the work and after the last phase:

| | before | after |
|---|---|---|
| a shell command | 677 ms | 19 ms (the first one waits for the PowerShell started at run start, about 0.8 s) |
| single model run: 8 reads, 8 writes, 8 shell commands | 7.0 s | 0.86 s |
| planner hands one piece to an executor | 7.5 s | 0.85 s |
| checks per handoff | 5 run | 2 run, 2 reused |
| the harness's own work per reply | 6.2 ms | 6.1 ms |

* Phase 0: `makingrest bench`, with fake models, so it measures the harness alone.
* Phase 1: done as planned.
* Phase 2: done. The PowerShell takes each command's script over a local connection rather than on its standard input, which stays closed as before. Checks use the same kept PowerShell, since every command already starts from the working directory with the environment it started with; one kept separately would only cost a second start. A timeout ends the command and what it started, and spares programs earlier commands left running.
* Phase 3: read-only calls at the start of a reply run together (`read_file`, the git read tools, `web_search`, `web_fetch`); `memory_search` and `ui_tree` are runtime tools handled in turn. A refused handoff can be fixed with only the missing fields. The vague handoff refusal already lists every problem at once; the other refusals (broken checks, checks that already pass, a repeat of a failed handoff, work that could go side by side) still come one at a time, since each depends on the one before being settled. No effort default was added: it is a per-model setting the person already has.
* Phase 4: the fixed waits poll, the element list is read while the picture is encoded and is reused for exactly the same pixels in the same place. Desktop duplication kept open and Windows Graphics Capture were not built: they cannot be tested here without capturing the real screen.
* Phase 5: `github` only with a token, and never for executors side by side. The read-only git tools were not folded into one: models call them by name often, and a merged tool would need its own description of every mode, which saves little. The planner prompt was left as it is: it holds the handoff rules that cut the refusals, it is the same on every request so the provider's cache holds it, and it can only be judged against the evals, which need a provider.
* Phase 6: the working folder is walked only when a tool that changes things has run since the last walk, or after 30 seconds. Starting the next request before the bookkeeping, and running calls while the reply streams in, were not done: the stuck signals and memory capture decide what the next request says, so moving them after it would change what models are told.

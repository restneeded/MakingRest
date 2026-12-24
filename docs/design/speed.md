# Harness speed

With a model that writes 300 tokens a second, a second the harness spends between a reply and the next request costs 300 tokens of work. This records what an audit found, what was changed, and what was left alone and why.

## Measuring

`makingrest bench` runs scripted models that answer at once, so everything left is the harness. See [Timing the harness](../usage.md#timing-the-harness). The audit also read 80 earlier live runs (1,335 replies from free models) and timed the frame code offline on 1080p, 1440p, and 4K frames.

Before and after, on one Windows machine with PowerShell 5.1:

| | Before | After |
| --- | --- | --- |
| A shell command | 677 ms | 19 ms (the first waits about 0.8 s for PowerShell to start) |
| Single model run: 8 reads, 8 writes, 8 shell commands | 7.0 s | 0.86 s |
| Planner hands one piece to an executor | 7.5 s | 0.85 s |
| Checks per handoff | 5 run | 2 run, 2 reused |
| The harness's own work per reply | 6.2 ms | 6.1 ms |

## What cost the most

1. **Repeated checks.** One check ran five times per handoff, mostly on an unchanged folder: 6.0 of 7.5 seconds with an instant model.
2. **Starting PowerShell.** Each command and check started a new one, about 0.7 s each. In the live runs `shell` was 235 of the 237 seconds spent in tools.
3. **Refused handoffs.** About 150 of 235 handoff results were refusals, and each made the planner write the handoff again, typically 500 to 1,500 tokens.
4. **One call per reply.** 84% of replies had a single tool call, though many reads were independent.

The harness's own work per step was already small: 2 to 4 ms on a small project and 17 ms on 15,000 files.

## What was changed

- A check's verdict is reused while the working folder's fingerprint is unchanged.
- One PowerShell stays open for commands and checks. It takes each script over a local connection, so standard input stays closed. A timeout ends the command and what it started, and spares programs that earlier commands left running.
- Calls that only read, at the start of a reply, run together.
- A refused handoff can be fixed by sending only the missing fields.
- Fixed waits in computer control became polls. The element list is read while the picture is encoded, and is reused for identical pixels in the same place.
- `github` is offered only with a token, and never to executors working side by side.
- The working folder is walked only after a tool that changes things has run, or after 30 seconds.

## What was left alone

- **Desktop duplication kept open, and Windows Graphics Capture.** They cannot be tested without capturing the real screen.
- **One merged read-only `git` tool.** Models call the separate tools by name often, and describing every mode would save little.
- **A shorter planner prompt.** It holds the rules that cut refusals and is served from the provider's cache. Judge a change to it with the evals.
- **Bookkeeping after the next request is sent, and tools started while a reply streams.** Stuck signals and memory capture decide what the next request says, so moving them would change what models are told.
- **A separate PowerShell for checks.** Every command already starts from the same folder and environment, so it would only cost a second start.
- **An effort default for executors.** Effort is already a setting for each model.

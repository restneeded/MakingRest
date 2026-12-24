# Using MakingRest

A model takes steps toward a goal using a shell and file tools, and every step is written to an event log on disk. A goal can come with checks, commands that must succeed or images that must show something, before the run counts as done. Failures and the fixes that worked go into a living memory that later runs use. A killed run can be resumed. On Windows a run can also look at windows you approve and, when you allow it, use the mouse and keyboard in them. See [Seeing and driving the desktop](#seeing-and-driving-the-desktop).

## Running a goal

From the repository root:

```
cargo run -p makingrest-cli -- run --goal "Create a file named hello.txt containing the word hello" --model fake --workdir <folder>
```

Options:

* `--goal` is what the agent should get done.
* `--verify "<command>"` adds a check: a command that must exit with 0. It can be repeated. See [Goals and checks](#goals-and-checks).
* `--goal-file <file>` reads the goal and its checks from a JSON file instead.
* `--model` is one of:
  * `fake`, a built in script that writes `hello.txt`, reads it back, and finishes. It ignores the goal. It exists so the loop can be tested without a key.
  * `fake:<script.json>`, a script of your own. The file is a JSON array of replies, each with optional `text` and a list of `tool_calls`, for example `[{"tool_calls": [{"name": "finish", "arguments": {"summary": "done"}}]}]`.
  * `<provider>:<model>`, a real model, for example `openrouter:minimax/minimax-m4`, `venice:qwen-4-max`, `uncensuredai:glm-5.3-flash-abliterated`, `ollama:llama3.2`, or `openrouter:openai/gpt-4o-mini`. Config-defined providers can use the Anthropic and Gemini adapters too. Use a model that supports tool calls. [providers.md](providers.md) lists every provider.

  Without `--model`, the run uses `default_model` from the config file.
* `--base-url` and `--api-key-env` point a provider somewhere else, or give `compat` the server and key variable it needs.
* `--config` reads a config file other than `config.toml` in the state folder.
* `--workdir` is the folder the agent works in. It defaults to the current folder.
* `--game-dir` is an optional game install folder shared read-only with the planner and every executor. Use it for local game binaries; writes stay in `--workdir`, and resumes keep the selected folder.
* `--max-steps` is the most model calls the run may make. The default is 50.
* `--max-time` is the wall clock limit, such as `90s`, `15m`, or `2h`. The default is `30m`.
* `--shell-timeout` is the longest one shell command may run. The default is `2m`.
* `--image <file>` attaches a png, jpg, gif, or webp image to the goal. It can be repeated.
* `--verify-timeout` is the longest one check may run. The default is `10m`.
* `--project <name>` names the memory scope for the run. It defaults to the name of the working folder.
* `--compact-at <tokens>` sets when the conversation is compacted. See [Compaction](#compaction).
* `--git-checkpoints` commits the working folder at the start and each time a check passes, and is what lets a stuck run roll back. A folder that is not a git repository is made into one (`git init`) when the run starts, unless it is the top folder of a drive.
* `--state-dir` changes where run data is kept.
* `--quiet` stops events being printed while the run goes.
* `--window <title>`, `--process <exe>`, `--full-screen`, `--allow-control`, `--visual "<description>"`, and `--judge-model` are the desktop options. See [Seeing and driving the desktop](#seeing-and-driving-the-desktop).

The run ends when every check passes and every requirement of the goal is shown (see [What the goal asks for](#what-the-goal-asks-for)), when the model says it is done and something is left for you to judge, when a budget runs out, when the model replies twice in a row without calling a tool, when the model keeps failing, or when the run is stuck and has tried everything on the escalation ladder. The exit code is 0 for verified, 8 for needs review, 3 for stopped without finishing, 4 for a model error, 5 for stuck, 7 for stopped by you with the stop hotkey or `makingrest stop`, and 1 for a setup problem such as a missing key. When a run stops without finishing, the last line says how to resume it.

## Goals and checks

A check is a command that runs in the working folder, in the same shell the shell tool uses (PowerShell on Windows, `sh` elsewhere). It passes when it exits with the expected code, 0 by default.

```
makingrest run --goal "Make the tests pass" --verify "cargo test" --model <provider>:<model> --workdir <project>
```

The model's `finish` call is only a claim. When it calls `finish`, the runtime runs every check again. If one fails, the model sees the output and keeps working. The run ends as verified only when all of them pass and the finish audit, below, finds the rest of the goal shown too. The model can also call `verify` to run the checks at any time. The checks run once before the first step too, and a goal whose checks already pass, and show all it asks for, ends right away. A check failing then is expected, since the work is what makes it pass, so it is shown as not passing yet rather than as a failure. Memory still keeps it, so it learns what made the check pass and which attempts did not; a check that fails after the work has started is reported as a failure.

A goal file has this shape:

```
{
  "goal": "Make the tests pass and keep clippy clean",
  "criteria": [
    {"description": "unit tests", "verify": {"kind": "command", "command": "cargo test"}},
    {"verify": {"kind": "command", "command": "cargo clippy -- -D warnings", "expect_exit": 0}}
  ]
}
```

### What the goal asks for

Checks prove what they test, which is often less than the goal. So when a run starts, the runtime also splits the goal's own words into requirements, without a model: one for each sentence or list item, and one more for each condition inside a sentence, such as `clean /W4`, `sv_allowcslua 0`, or `map-change persistence`. Each names what can prove it:

* `command`: a check or a command that succeeds. This is the default.
* `live_test`: the real thing, tried while it runs. Used for a real server, a map change, a server or client variable, and the like.
* `log`: log or console output.
* `screenshot`: a visual check, or something seen on screen.
* `user_confirmation`: only you can say. Used for questions, and for wishes such as "looks good".

To write them yourself, add `requirements` to the goal file. They replace the ones read from the goal:

```
"requirements": [
  {"text": "Builds clean at /W4", "kind": "constraint", "proof": "command"},
  {"text": "Keeps working after a map change on the real server", "proof": "live_test"}
]
```

When the model says it is done and the checks pass, a finish audit runs: one more call to the run's own model, in a fresh context with no tools. It sees the goal, the requirements, and the results of the run, and none of the model's reasoning; the finish summary goes in as a claim. For each requirement it names the results that show it. The runtime then checks each name itself: the result has to exist, to have succeeded, to be of the right kind, and to come from after the last change to the files. Edits, notes, and an executor's report are not evidence.

* Everything shown, and the checks pass: the run ends as `verified`.
* Something not shown: the model is told what, and goes on. After two such rejections the run ends as `needs_review`.
* Only you can confirm what is left, the goal has no checks, or the audit itself failed: the run ends as `needs_review`. A run without checks never ends as verified.

A run that needs review lists what was not proven. Resume it to have the model go on, or take it as it is:

```
makingrest accept --run <run id>
```

That ends the run as `finished`, and the ledger keeps what you accepted apart from what was proven. `makingrest status --run <run id>` shows each requirement and what proved it. An executor's run is not audited: it does one piece of the goal, and its planner checks the work.

"After the last change" goes by the times of the files in the working folder. Build output, logs, pictures, and folders whose name starts with a dot do not count as changes. A file that was only deleted is not noticed.

A visual check looks at an image and decides whether it shows something:

```
{"verify": {"kind": "visual", "description": "the heading reads MakingRest", "image": "shot.png"}}
{"verify": {"kind": "visual", "description": "the dialog says Saved", "window": "Notes"}}
{"verify": {"kind": "visual", "description": "the home page", "image": "shot.png", "reference_image": "expected.png", "threshold": 0.02}}
```

The picture comes from `image`, a PNG in the working folder, or else from a capture of the approved window whose title contains `window`, or of the front most approved window. With `reference_image` the picture is compared pixel by pixel with that PNG and passes when no more than `threshold` of the pixels differ (0.01 by default). A judge model reads `description` and says pass or fail when there is no reference, or when `"judge": true` is set. Every part that is set up has to pass. `--visual "<description>"` on the command line adds a check of the front most approved window.

The judge is `--judge-model`, or the run's own model when it is a real one that takes images. `--judge-model recorded:<file>` replays verdicts recorded earlier, which is how tests run visual checks without a key. A visual check that has no judge to ask fails and says so.

A check is run once for each state of the working folder. Asked again within two minutes, with the folder's fingerprint unchanged and no tool run since that changes anything (an edit, a command that is not read only, a desktop action, a commit, a merge), the runtime reuses the verdict it has instead of running the command again; the check row in the log says it was reused. That covers the repeats a run makes: the checks of a handoff are tested before it goes out, the executor takes its own baseline, and a planner that finishes right after its executor verified the same checks asks once more. A check that timed out is always run again.

### Changing a check

A command check is parsed by the shell before a run starts, and a run with one the shell cannot read does not start. A check can still turn out to be wrong later: it can never pass as written, or it tests something that has since been renamed. The model then calls `update_check` with the check's number, the new command, whether the old one was `malformed` or `stale`, and the reason. The new command has to parse, must not be one that cannot run here, and is run once right away. The checks a run has are never changed any other way.

The change is written to the log as a `check_updated` event, and the old check, the new one, and the reason stay in `goals.db` with the run, every change of it. The changed check starts open again, so only a run of the new command counts. When the run ends as verified or needs review, its summary lists the checks that were changed and why, and an executor's report tells its planner. A resume uses the changed check.

An executor's check that passed before it did anything does not count toward its work until it is changed. If it is left as it is, the executor's run ends as `needs_review`, not as verified.

Manual checks are not supported, and a goal file that uses one is refused. Budgets are steps and wall clock time only (`--max-steps`, `--max-time`). There is no money budget.

Each time a check passes for the first time, the runtime takes a checkpoint: a snapshot of the task list, a hash of the working folder, and the run state, plus a git commit when `--git-checkpoints` is on. Checkpoints are in `goals.db` in the state folder; each run keeps its newest 20, plus the newest one with a git commit. New files over 20 MB, and dumps, archives, and disk images over 1 MB, are left out of git checkpoints and snapshots, so a run's output never ends up in the repository's history, and a rollback leaves them where they are.

## Resuming a run

If a run is killed or stops, continue it with:

```
makingrest resume --run <run id>
```

Resume rebuilds the conversation from the event log and the run state from the task store. Game memory in it is brought up to date: old game briefs are taken out and the current one is shown. Any tool call that never got a result is answered as interrupted, so the model knows its effect is unknown. Then every check runs again, including ones that had passed, because the kill may have landed in the middle of a change. Steps already in the log are not taken again. The task store is integrity-checked before it opens; a malformed database is preserved, a verified clean backup is restored when available, and missing runs are rebuilt from their event logs. New logs retain the full contract and settings for exact recovery.

Resume uses the model the run started with unless `--model` says otherwise. `--max-steps` and `--max-time` replace the budget for the whole run, counting what was already used. A run that has used up its steps or its time is not resumed under the same limit, since it would only end again: name a larger one, such as `--max-steps 120` for a run that used 50 and should get 70 more. The limit is never raised for you. A claim that was cut off before its audit is audited then. A run that ended as verified, finished, or needing review can be resumed too: it does not end again because its checks still pass, and the model is told you want it carried on, to finish what is left, fix what is wrong or weak, and finish again when the work is truly done. A message (see `say` below) is the way to say what to do next. A run that got stuck can be resumed, after you have had a look, and its escalation ladder starts over.

## A planner and an executor

A run can split the work between two models: a stronger one that plans and checks, and a cheaper one that does the hands-on work.

```
makingrest run --goal "add a --json flag to the export command" --verify "cargo test"   --model venice:qwen-4-max --executor venice:venice-uncensored-1-2
```

With an executor, the run's model is the planner. It never writes: it keeps `read_file`, the shell for commands that only read, the checks, memory, and web research, for as many steps as it likes, and every change goes to an executor. Its system prompt casts it as the team's lead engineer and reviewer, lists its tools and what each is for, walks through how it works (understand, plan, split and brief, hand out, check, steer, finish), shows one executor's plan done well, and ends with the rules that do not bend. A call to any tool it was not offered, such as `write_file` or a desktop action, and a shell command that writes, is refused with what to hand out instead. A command reads when every stage of it, and of every script block and `$( )` inside it, starts with a program that only reads (`Get-ChildItem`, `Select-String`, `rg`, `git log`, `ForEach-Object` with a block, and the like), nothing is redirected into a file, and no .NET method is called; quoted text, such as a search pattern, is never mistaken for a command; after two refusals since its last handoff it is reminded in full that its next call should hand the work out. It gets two more tools:

* `update_plan` writes the planner's own plan down: the phases of the goal, in order, as broad as it likes, and the `brief` every executor is told first. The run view pins it on top of the planner's chat and marks each phase as it goes.
* `delegate` hands one piece of work to an executor with its own precise plan. The executor sees only what the planner wrote for it, plus the goal it belongs to, not the planner's conversation. Each handoff runs as a full run of its own: its own checks (the ones the planner gave, or the plan step's), memory, stuck ladder, and step limit. When it ends, the planner gets a report of how it ended, the executor's summary, which checks passed, and which files changed (`git status`, in a git repository), and decides what comes next.

The goal's own checks still decide when the run is done: the planner's `finish` is a claim, as always.

The executor can lean on the planner in two ways, each a single call to the planner model with no tools. The planner is shown the executor's task, its recent actions, the failures still open, the changed files, and the diff, so it can answer without the executor's conversation.

* `ask_planner` lets the executor ask a question when the task is unclear, up to three times per handoff.
* When the executor gets stuck, its ladder is shorter than a normal run's. The first time, the runtime checks memory and asks the planner together; then it forbids repeats and asks for another way. Where the ladder would end the run, the runtime does not end it alone: the planner checks in, as at the step limit, and answers CONTINUE with what to do differently (and, if it likes, how many steps it gets) or STOP. CONTINUE lets the executor go on with those words; if it looks stuck again, the planner is asked again, up to two times, after which the run ends. STOP, an unclear answer, or no answer ends the run and hands the problem back. The planner knows the whole goal and can re-plan, so the executor does not restart or roll back on its own.

* A read-only setup handoff with `probe: true` needs no owned files, checks, report file, or git setup and is capped at six steps with at most two actions. Use it for session, helper, target-architecture, and compiler discovery before broader implementation work.
* Each other handoff gets `executor_max_steps` (60 by default, and never fewer) before the planner checks in. A config file that sets it lower is corrected to 60 the next time the CLI reads it, and the program says so; a run resumed with a smaller number stored gets 60. An executor's own timeline opens with its step limit. The planner may give a large piece more with `max_steps`, never fewer: a smaller number is raised to it, since planners sized handoffs small and every executor that ran out cost a check-in. When they are used, the planner is shown the executor's work and answers CONTINUE, with how many more steps and what to finish next (CONTINUE 20: ...), or STOP. CONTINUE gives the executor those steps, at least 10, with the planner's words, or half its first budget (at least 10) when no number is named; STOP ends the run and the planner gets its report. There is no limit on check-ins. Without an answer from the planner, an executor that made progress in its last five steps gets one more stretch. The planner is shown the executor's plan as it has marked it, and the answer may open with bold or a heading (`**CONTINUE 10**`). Each check-in shows in the run view as its own row, under every filter: what the planner decided, or that it could not answer and what the runtime did instead, and the new step limit.

**The run view.** The planner's chat comes first, with its phases on top. Each executor gets a chat of its own below it, with its own plan on top, marked as it works: two executors working side by side are two chats. Every chat is a card of its own, laid out the same way: its Now line, its plan, its steps, and its message box. The plan stays on top while the steps scroll inside the card, and the bar along the card's bottom sets its height (a double click puts it back). The chats stack down the page, which scrolls as any page does. While executors work, the planner's Now line says which ones it is waiting on, and each executor's own Now line says what that executor is doing. Each executor's pane has its own message box, which goes to that executor alone; the box under the planner's chat goes to the planner. While an executor works, **Stop** at the top right of its pane stops that executor alone. It stops before its next step, cutting short a model reply or command in progress, and an executor working side by side in a process of its own that has not stopped 20 seconds later is ended. The planner and the other executors go on. The planner's report says you stopped it, keeps what it changed (merged back, for one working side by side), and tells the planner not to hand the same task out again as it was. From a terminal, `makingrest stop --run <run id> --executor <number>` does the same.

The executor model shows in the run's heading, and while the run is going or can be resumed, clicking it picks another. A running run takes it before its next handoff, so executors it starts from then on, one at a time or side by side, run on the new model, while one already working keeps its own; the planner is told, and the change shows in its chat. A stopped run uses it when it is resumed. Either way the run keeps it for later resumes. From a terminal, `makingrest set-executor --run <run id> --model <provider>:<model>` does the same, and `resume --executor` changes it for a resume. The planner changes the same way: click the Planner model in the heading (the Model, in a run without an executor), or run `makingrest set-planner --run <run id> --model <provider>:<model>`. A running run takes it at the start of its next step and carries on the same conversation with it, compacting where the new model's window has it; a stopped run uses it when it is resumed. The model is checked first, so one without a key or tool calls is refused before the run sees it. The `delegate` call in the planner's chat links to the chats it started. A chat goes away once its executor ends, and its line in the planner's chat brings it back; the × at its top right puts it away again. A run that has gone on for hours opens a page of 1,500 events at a time, and the heading counts them as they come in; the window stays usable while it fills in, and rows off screen are not drawn until they scroll into view.

The advice shows in the run view under the executor's step, and its tokens count as the planner's. The report the planner gets when a handoff ends includes the end of each failing check's output and the diff of tracked files, so it can see what is still wrong and review the change before moving on.

The executor's events go into the planner's log, so `makingrest log` and the run view show the whole run in one place. In the app each executor run sits under the `delegate` call that started it, open while it works and folded once it reports, and the Now line follows the executor while it runs. The planner waits while a handoff is out, so an executor still shown as working when the planner takes its next step, the run is resumed, or the run ends is marked stopped without a report and put away: its process ended before it could log its end. A message you send while the executor works reaches the executor at its next step, and the planner sees it in the report.

### Several executors at once

The planner also gets `delegate_parallel`. It hands two to ten independent pieces of work to executors that run at the same time, and the planner is told to split as finely as the files allow, often one file or a file and its test per executor, since ten small pieces finish sooner than three large ones. Each executor's own PowerShell and process take about 120 MB while it works, so ten at once need about 1.2 GB. Each executor:

* runs as a `makingrest run` process of its own
* in a git repository, works in its own git worktree, made from a snapshot of the working tree, so it sees your uncommitted changes and new files too; in any other folder, works in the folder itself, inside its own area
* gets its own checks, step limit, and planner to ask

The snapshot goes through a temporary index. Your index, HEAD, and branches are not touched, and the worktrees sit in the run's folder in the state folder.

The executors think side by side but take turns running their checks, so two builds or test runs never go at once and the machine needs the memory of one, not ten. The turn is a lock on `checks.lock` in the planner's run folder. A check that waits longer than its own time limit plus half a minute runs anyway, and an executor that is killed lets go of the turn.

While they work, the planner copies their events into its own log, so the run view shows each executor under the call with its task and follows it live. When all have ended, each one's changes to its own files are applied to the working tree in turn, finished runs first. Changes it made outside its own files, by a shell command, a formatter, or anything else, are not applied: they are saved as `<executor run id>-outside.patch` in the run's folder and reported to the planner as crosswork that was not merged, so it can hand them to the executor that owns those files. If a change no longer applies because an earlier one touched the same lines, none of it is applied. Its patch is saved in the run's folder, the planner's report says so, and the planner can hand out a task that makes the change again. Each piece was checked in its own copy, so the planner is told to run the checks on the combined tree before it finishes.

Stop stops the executors too. A run that resumes after its process was killed asks any executors still going to stop and removes their worktrees. Executor runs started this way have their own folder under `runs`, marked with an `executor_of` file, and run lists leave them out. Live drafts of their replies are not shown; their steps appear as each one finishes.

Several `delegate` calls in one reply go out together, side by side, as if they were one `delegate_parallel` call; its result answers the first of them, and the others say so. On a run with the desktop they run one after another instead, and a lone `delegate` is not sent back to be split: there is one screen, only an executor that `delegate` runs gets it, and side by side executors are started without the mouse and keyboard, so two executors never control the computer at once. In a git repository each side by side executor works in a copy of it, and the changes are merged back when all are done. In any other folder they all work in the folder itself at the same time, each inside its own area, which the areas being apart keeps from clashing.

Tokens are counted per role: `makingrest run` and `resume` print a line for the planner and one for the executor, the run view's token card splits them, and `makingrest runs` counts both.

Set it up once in the config file instead of on every run:

```toml
[roles]
planner = "venice:qwen-4-max"             # used when --model is not given
executor = "venice:venice-uncensored-1-2" # turns planning on for every run
planner_effort = "high"                   # the run's model, also when it hands nothing off
executor_effort = "low"
executor_max_steps = 60                   # steps before a check-in, at least 60; the planner may give more, not fewer
```

A run is told when three quarters of its step budget is used and again with three steps left. An executor is not hurried: with three steps left it is told that its planner checks in when the budget is used. The planner orchestrates a team of up to ten executors working at once, and briefs them as new colleagues who know nothing of the project. The planner's plan is its phases and may stay broad; the precision goes into each handoff, which is the executor's own plan: `task`, what it does in a line; `owns`, every file or folder it changes, its tests included, and nothing another executor changes; `reads`, the files it reads first, all at once, so it does not search; `detail`, its briefing on why the work exists, how it connects to the other areas, and what to avoid, with the names, signatures, and current lines it needs pasted in; `actions`, two to eight changes in order, each starting with the file it changes, one it owns, then exactly what to add or change, code included where it matters, so each is a tool call or two; `checks`; and `step`, the phase it is part of. Several executors may share a phase. The plan's `brief` goes to every executor: what the project is and how it is laid out, its conventions, and the names, signatures, and formats the areas share. When the planner can work side by side, a handoff is refused with the reasons when the plan has no brief (unless the work is one executor's on one file), or the handoff has no `owns`, claims the whole project or more than six paths, has no briefing, has fewer than two or more than eight actions, has an action too short to name a file and a change (under 30 characters), has an action that names no file or changes only files outside its `owns` (on a run without the screen), or has no check; a first look-around that changes nothing may have none of these. A handoff that leaves something out takes it from its phase, and one with no `owns`, or one that claims the whole project, owns the files named in its task's first sentence and first in each action, leaving out tests when it names other files too. A refused handoff can be fixed by sending the same call again with only the fields it lacked and no `task` (for `delegate_parallel`, each task's fields in its place in `tasks`): the rest is taken from the refused one, so the planner does not write the whole handoff out again. After two such refusals in a row the next handoff goes out as it is, and the planner is told what it lacked: the refusal is advice, and a model that cannot follow it still has work to hand out. Fields written into the `task` text as lines, such as `owns: [...]`, `detail: ...`, or `actions:` with a numbered list below, are taken out into fields of their own, and the planner is told to give them on their own next time. A handoff split over several entries of `tasks`, one with the task, the next with its `owns` and `detail`, is put back together, and a `delegate_parallel` left with one task goes to one executor as a `delegate`. A `step` given when there is no plan is left out. One executor handed out alone is sent back once per phase, so the planner splits the work into pieces that run side by side; sent again, it goes. Work on one file is never sent back for that. When several `delegate` calls in one reply go out as one handoff that is refused, each of them is told so, and a `finish` in the same reply as a handoff that did not get its work done is not checked. The executor gets its actions as its plan, sees it in its context, and marks steps with `mark_step` as it works (an executor whose task came without a plan is not given the tool): the step it starts as running, the ones it finishes as done. The plan is worked in order, so marking a later step settles the earlier open ones as done. After three replies with no mark, the executor is shown its plan as the person sees it and asked to mark where it is. The runtime ticks the plan off too, so it moves even when the executor does not mark it: the first step not settled shows as running, a step whose named files have all been changed is done, whether they were changed with the file tools or by a shell command (a formatter, a generator, a script), and when the run ends every open step is done if it finished, or the one it was on is failed if it did not. A step the executor marked itself is left as it marked it. Every executor is told what earlier handoffs got done and where, and who is working on which files at the same time, and to keep its changes inside its area. An executor working side by side can change only the files it owns with `write_file` or `edit_file`: anything else is refused, with whose it is when another executor owns it, and it is told to say in its report what it needs there. The executor is told its plan is exact, to read what it names in one reply, to send calls that do not depend on each other together, not to explore beyond what a step needs, and not to run its checks over and over, since they run when it finishes. When side by side work is merged, files an executor changed outside its area are left out of the working tree and reported to the planner as crosswork, and an executor whose changes are already in the tree, because one before it made the same ones, is reported as having nothing more to apply rather than as a failed merge. Patches keep Windows line breaks byte for byte, so work on a file that has them merges. A piece that ran out of steps is to be split. When a handoff fails, the planner reads what it did to find out why and hands out a narrower plan; it is never given write tools. A handoff that is nearly the same task, in words, as one that failed earlier in the run is refused once with how that one ended, so the planner changes something first; sent again unchanged, it goes through. A check written as `powershell -Command "..."` with `$` variables inside the double quotes would have them replaced by the outer shell before the inner one runs, so it is unwrapped to the code inside and run as plain PowerShell, which is what was meant; the handoff goes out first time. Before a task is handed out, its checks are read by the shell's parser and then run once in the folder its executor will work in: the working folder for `delegate`, and each executor's own copy of the repository for `delegate_parallel`. A check that cannot pass as written is refused with the reason. So is one that passes already, every time it is sent: it cannot show that the work was done, so it has to be changed or left out. When a side by side handoff is refused, none of its tasks goes out and the copies are removed.

`--no-executor` runs one model for a single run even when the config names an executor. A resume rebuilds the same executor (`--executor` replaces it). If the process is killed while the executor works, the resumed planner is told the handoff was interrupted, the step goes back to pending, and the files the executor changed are still there for the planner to look at.

Splitting the work is not always cheaper. Each model keeps its own prompt cache, so a planner that reads a lot and an executor that starts from scratch on every handoff can spend more than one model at a lower effort. Try both on your own goals.

## Talking to a run

A run is a conversation, and you can join it while it works:

```
makingrest say <run id> "use tabs, not spaces"
makingrest status --run <run id>
```

`say` drops your message in the run's `inbox` folder. A message sent from an executor's pane in the app goes to that executor's own inbox: its run folder when it works side by side in a process of its own, or `executors/x<n>` inside the planner's run folder when it runs in the planner's process. A run that is going reads it at the start of its next step and sees it as a message from you, so it can change course or answer a question in a short reply. A run that is not going, including one that finished or was stopped, is continued with your message as a follow up, under the limits it had. `--max-steps` and `--max-time` set new ones for the whole run, and a run that has used up a limit needs a larger one: without it the message is refused and not queued. Add `--no-resume` to only queue the message. Because the inbox is a folder, the same works from the app, the command line, or a run started by either.

`status` shows whether the run is going, its steps, its tokens, and any messages still waiting to be read.

## Tokens

`makingrest audit --run <run id>` shows where a run's tokens went: calls, input and output tokens, the share served from the provider's cache, the largest prompt, and the replies with no tool call, for the planner and the executors apart; memory briefings, how many distinct records they showed, and the most times one record was shown; trims and compactions; how each executor run ended; and the tools that sent the most text back to the model. `--json` prints the numbers.

Every reply from the model is logged with the tokens the provider reported: sent, written, and the part served from a cache when the provider says so. The run view shows how full the conversation is against the model's window, with a mark where automatic compaction happens (256,000 tokens unless set lower), and the totals burned. `makingrest runs` shows a total per run, and `status` and the last line of `run` and `resume` show the same numbers. The totals come from the log, so they carry on across a resume. The Usage tab, `status`, and the end of `run` and `resume` also count what the whole run did: model calls and tool calls, with the executors' part, compactions, executor runs, sessions, and the time it worked, without the gaps between sessions. The cost shows where it is known.

`log`, `runs`, `status`, and the app say why a run ended: verified, finished, needs review, step limit reached, time limit reached, stopped, stuck, model stopped early (it stopped calling tools), model error, or context full. The event log keeps the short names, such as `step_budget` and `wall_clock`.

Each of those places also shows what the run cost, when it is known: OpenRouter reports the cost of each reply, local and `:free` models cost nothing, and the config file can set a price for any other model. [providers.md](providers.md#costs) has the details.

## Memory

Memory lives in `memory.db` in the state folder, or wherever `[memory] path` in the config file points. It follows [design/memory.md](design/memory.md). In short:

* When an action fails (a check, a shell command, a file edit), the failure is written down in the same step with a fingerprint of the error. A slip in calling the tool, such as an argument left out or a command the shell could not parse, is not written down: it says nothing about the project, though it still counts toward noticing that the run is stuck. Secrets in the error text are masked first: API keys, tokens, passwords in URLs, private keys, and the values of environment variables whose names contain KEY, TOKEN, SECRET, PASSWORD, or CREDENTIAL.
* Changes made after a failure are linked to it. If the same failure comes back, they are marked as not working. If the action passes, they are marked as the fix and a lesson is written with the same fingerprint, so the next run that hits that failure is told what worked.
* Before a risky action (a file edit or a shell command that is not a test run and does more than read) or a repeated one, the runtime looks up matching records and shows them to the model as a briefing. Each record is shown once per conversation, and a "do not repeat" line, or a failure found by its words rather than its exact fingerprint, only before an action that looks like the one that failed. A failure this run (or its planner or executor) saw and has not yet tried to fix, such as a check not passing before the work, is never shown: the model already has it in front of it. A win records the actions that changed things on the way to a passing check, never the reads and searches along the way. Afterwards it compares what happened with what the records predicted. A record that keeps being right gains confidence. One that is wrong loses it, is flagged below 0.4, and is retired below 0.15. Every change is kept in a history table.
* The model can save its own notes with the `memory_note` tool. They start as claims at confidence 0.5. Notes you add by hand start at 0.8.
* Every run keeps a ledger of what it tried and how it went: the exact action, how many times, how many of those changed anything, and what the failure was. The ledger is what stops a loop (see below).
* Memory records carry a second score next to confidence: whether showing them has helped. A record that was shown and the action then worked is credited; one that was shown and the action failed anyway is marked against. Records that have helped rank above records nobody has tried, which rank above records that have misled.

To look at memory:

```
makingrest memory                     # active records
makingrest memory --all               # include flagged, retired, and superseded ones
makingrest memory --run <run id>      # records with evidence from one run
makingrest memory --id 3              # one record in full, with its links and history
makingrest memory --add "The build needs Node 20" --project myapp
```

### What a run learned

When a run ends it writes down what it learned, so the next run starts higher up:

* A check that went from failing to passing becomes a lesson naming the change that made it pass.
* A check that never passed becomes a failure record, so the next run is briefed about it before it spends the same steps.
* Memory records whose advice helped are credited, and ones that were shown and failed every time are marked as worth a look.

Where the run can see a change to the project that would help, it writes a proposal. A check that failed many times across many different attempts is usually a check that is asking for something the goal cannot deliver, and the run says so. **Proposals are never applied.** The runtime does not edit your files, change a check, or lower a threshold on its own. It writes down what it saw and what it suggests.

```
makingrest debrief --run <run id>     # what the run learned and what it suggests
```

### When a run is stuck

Stuck is measured, not guessed: the same failure three times within ten steps, no change to the working folder for five steps (and, on a run that can see the screen, no change to the approved window either), or too many steps on one check (100, 60 when stuck early, 200 when patient, or twice the median of the checks already passed, but never under half of that cap). That last one does not apply to an executor: its step budget bounds it, and its planner checks in when the budget is used. When a signal fires, the runtime climbs one rung and waits three steps before the next:

1. Consult memory about the failure and show what it finds.
2. Forbid: approaches that memory is confident do not work (confidence 0.6 or more) are refused if the model repeats them exactly.
3. Ask for a clearly different approach. This rung is used twice.
4. Fresh context: the conversation is replaced by a short brief with the goal, the checks, what failed, and what was tried, plus the hash of the working folder and of the screen so the model knows where things stand. On a desktop run it is told to take a new screenshot before it acts.
5. Roll back to the last git checkpoint and start fresh again. Without `--git-checkpoints` this rung is skipped.
6. Stop and print a report, with exit code 5. On a desktop run the report names the last screenshot.

Passing a check resets the ladder.

The ladder is the slow path. The fast path is the ledger, and it does not wait for a signal:

* **An identical repeat is refused before it runs.** Once the same exact action has been tried twice and has not once worked, the third attempt is refused with the reason, how many times it was tried, and the memory record that holds the detail. This covers the two ways an agent loops: the same command failing the same way, and the same click landing and changing nothing. An action that has ever worked is never refused, however often it repeats.
* **The shape of the loop is named.** When the ladder does fire, the runtime reads the ledger and says which way out applies: one action repeated (do not run it again), several differently worded attempts into the same failure (change the approach, not the phrasing), several actions that all changed nothing (the window is not showing what the model thinks, so look again), or the same failure with nothing moving (something has to change before this can pass). This replaces a bare "you are stuck" with the specific thing that is wrong.
* **A fresh context is told what worked.** The brief after a reset lists what has worked on the current check and what has not, so a new context starts from the useful part instead of rediscovering the rest.

## Memory v2

**Clean memory.** The Memory tab's Clean memory button deletes the whole memory database with its journal files: every lesson, fact, preference, project card, and note, for all projects. It asks first, and it is refused while a run is going. Runs then start with no memory and build it up again. The one thing a run writes before its first step is a scan of the project's manifests (Cargo.toml, package.json, and the like): the languages, build and test commands, and layout, as facts on the project card. That is new, from the project's own files, not something kept from before; Settings, Memory, "Read the project's files into memory" turns it off (`[memory] scan_project = false`).

**Memory and the team.** An executor's memory is about its own task: its briefings are looked up with the task the planner wrote, not the project brief, team news, and plan the runtime adds to it, its own files count as touched from the start, and the notes it leaves quote only that task. When a side by side executor had to change files outside its area, memory keeps a fact that those files change together, once per pair, and a later plan that would hand them to steps running at the same time is warned.

Memory v2 keeps memory short and checked. The design is in [memory-v2.md](memory-v2.md) and the measured results in [memory-v2-results.md](memory-v2-results.md).

**Cheat memory (1.3).** Games, target binary versions, unified target facts from `binary.db` and RE findings, recipes, crashes, and game-scoped lessons live behind one read model. A deterministic game brief (at most 500 tokens) is injected when a game is selected or a target is detected, and rides through compaction in the carry block. New run has a **Game** selector (or auto-detect from target) and the CLI accepts `--game <id|name|hash>` on `run` and `resume`. The Memory tab has **Games / Playbook / Runs / Needs a look**, shows the exact brief in a Run preview, lets you edit/merge games, confirm/stale/refute facts, assign unlinked targets, and inspect each run's memory budget including the Game phase. Full details are in [cheat-memory.md](cheat-memory.md).

What changes for a run:

1. Memory belongs to a project, found from the repository's first commit, its remote, or its folder. Two folders with the same name stay apart, and a clone keeps its memory. Records can also be global.
2. The run starts with a short project card in the system message: the commands, layout, conventions, gotchas, and decisions memory knows for this project. After that, memory speaks only when something calls for it, such as a risky action, a failure memory has seen before, or the first touch of a file it has notes about. The model can ask with the `memory_search` tool.
3. The runtime notices more than failures: the model saying it was wrong, a revert, a correction you type, a command that worked, and a fix whose check still passes at run end. These wait as candidates and are tidied into records at run end.
4. Memory has token budgets for the start, each step, a stuck run, and after a compaction, and a cap for the whole run.

The `[memory]` section of the config file:

```toml
[memory]
enabled = true            # false gives each run an empty memory of its own
curate = "balanced"       # off, rules, balanced, or model
capture_self_admissions = true
capture_corrections = true
capture_wins = true
scan_project = true
start_budget = 1200
step_budget = 300
stuck_budget = 600
compaction_budget = 1500
run_budget = 12000
embeddings = "off"        # the only value
```

Looking after memory by hand:

```
makingrest memory list                          # active and flagged records
makingrest memory show 12                       # one record with its history
makingrest memory pin 12                        # always on the card or start briefing
makingrest memory edit 12 --action "new text"   # your words, checked for secrets again
makingrest memory scope 12 global               # or a project name
makingrest memory merge 12 15                   # fold 15 into 12
makingrest memory retire 12                     # and restore 12 to bring it back
makingrest memory delete 12                     # retire it and never capture it again
makingrest memory purge 12 --yes                # remove it for good, leaving a tombstone
makingrest memory card                          # the project card exactly as a run sees it
makingrest memory why <run id>                  # what a run was shown, the game brief, and target facts/crashes it saved
makingrest memory export --out memory.md        # and memory import memory.md
makingrest memory tidy                          # curate now
makingrest memory stats                         # tokens, repeat rates, games, target facts, and store health
makingrest memory games                         # game profiles built from probed targets
makingrest memory game demo                     # one game's targets, facts, recipe, crashes, and brief
makingrest memory brief --game demo             # the compact game brief a run receives
makingrest memory stale                         # old target versions and stale facts
makingrest memory search "Player hp"            # search notes, target facts, and crashes
makingrest memory note "Player hp is +0x10" --game demo --topic target
makingrest memory scope 12 game:demo            # move a note to a game
```

The Memory view in the app does the same with Project, Global, This run, and Needs a look tabs and a card editor.

## Compaction

When the conversation reaches the limit, the runtime replaces it with a brief: the goal, every check and whether it has passed, the failures still open with their memory ids, the approaches it will refuse, the recent actions, and a fresh memory briefing. Memory is written as things happen, so nothing is lost with the old transcript. The compaction is logged with the new messages, so a resume rebuilds the same conversation.

The limit is 256,000 tokens, or 80 percent of the model's context window when that is smaller (the window comes from the model's capabilities, see [providers.md](providers.md)). Change it with `--compact-at` or in the config file:

```
[compaction]
compact_at = 128000

[memory]
path = "memory.db"
```

Tokens are estimated as one per four characters of text, plus four per message, 1000 per image, and the tool definitions once. When the provider reports how many tokens the last request used, the larger of the two numbers counts.

Before that, once the conversation passes 60% of the limit, old tool output is shortened to its start and end and old memory briefings are dropped, in one batch that frees at least 15% of the limit. The last 16 messages are never touched. Doing it in batches keeps the provider's prompt cache hitting between them.

A request the provider says is longer than the model takes does not end the run either: the window the error names (or three quarters of what was sent) becomes the compaction limit, the conversation is compacted, and the step is sent again. When a provider refuses a request because of its pictures, the run does not end. If the refusal names limits (how many pictures, how many pixels, how many KB), the newest pictures are kept within them, shrunk to JPEG; otherwise, or if that is refused too, the run goes on without pictures and reads windows as text. What was learned is kept per model in `model_quirks.json` in the state folder, so the next run of that model sends what it takes from the start. Delete the file to forget it.

Every reply that has tools on offer is asked to be a tool call (`tool_choice` on OpenAI style servers, `any` on Claude when extended thinking is off, `ANY` on Gemini), since `finish` is a tool and a reply with nothing to do costs a whole request. A server that refuses the setting gets the request again without it, and the run stops sending it. A reply to a message from you can still be plain text.

If compacting would happen a third time within ten steps, or the brief alone is over the limit, the run stops instead of compacting over and over. Raise the limit or split the goal.

## Tools

* `shell` runs a command in the working directory. On Windows it uses PowerShell 7 (`pwsh.exe`) when it is installed, which has `&&` and `||`, and Windows PowerShell 5.1 (`powershell.exe`) otherwise, where `a && b` and `a || b` between commands are rewritten as `a; if ($?) { b }` and `a; if (-not $?) { b }`, since models write them out of habit. Set `MAKINGREST_POWERSHELL` to a program to choose one, such as `powershell.exe`. Files a command writes with `>`, `Out-File`, `Set-Content` or `Add-Content` are UTF-8, not the UTF-16 or ANSI that Windows PowerShell 5.1 writes by itself. Python's output is set to UTF-8 (`PYTHONIOENCODING`) unless you set it. Elsewhere it uses `sh`. On Windows a PowerShell is kept running for commands and checks instead of starting one for each (which takes about 0.7 s): each command is the same script a fresh PowerShell would run, in the working directory, and the environment variables it changed are put back after it, so one command leaves nothing for the next. Its input is closed, as before. One is started when a run starts, so the first command rarely waits. Windows PowerShell holds about 80 MB after its first command and grows slowly as it runs more; one holding over 130 MB after a command, even after it is asked to collect its garbage, is closed and a fresh one is started in the background, so a run and its PowerShell stay near 150 MB at most however long it goes. `MAKINGREST_SHELL_HOST=0` gives every command a PowerShell of its own again. Each command has a timeout, after which the process and anything it started are killed, as they are when you stop the run; programs an earlier command left running in the background are not. Each output stream is capped at 16 KiB, keeping the start and the end, since everything kept stays in the conversation.
* `shell` with `background` set to true is for a command that keeps running or takes long, such as launching a game or a server, attaching to a process, or following a log. It returns a job id, such as `job-1`, at once, and the timeout does not apply. `job_output` returns what the job printed since the last read, each stream capped like a command's, and whether it is still running or how it ended; `wait_secs`, up to 30, waits for it to end first. Up to 256 KiB of each stream is kept until it is read, its start and its end. `job_kill` ends the job and every program it started, also ones still running after the command itself finished. Up to eight jobs run at once. They belong to the run: when it ends or is stopped, every job and what it started is ended, so a resumed run starts with none.
* `read_file`, `write_file`, and `edit_file` work on text files inside the working directory. `read_file`, `grep`, and `list_dir` also take absolute paths into the `--game-dir` folder, the current run's folder, and MakingRest's payload, and its `config.toml`; a link that leads out of those folders is refused, and the file tools never change the game's folder, even when it is inside the working directory (a project kept inside the game's folder stays writable). `read_file` returns at most 800 lines (and 40,000 characters) at a time, with a last line that says where to go on; `offset` and `limit` read a part. Given a folder, `read_file` lists the names in it, folders first. Reading the same thing again when nothing changed returns a short note that the earlier output is still current; read once more, it returns the text again, and from the fourth unchanged read on, of a file of any size, only a note to stop rereading and get on with the work. `edit_file` replaces exact text and refuses to guess when the text matches more than once. In a file with Windows line breaks, the text is matched with those, so an edit written with plain line breaks still applies, and the file keeps its own. UTF-16 text, with or without a byte order mark, is read and edited as text and written back as UTF-16, up to 32 MB. A file with zero bytes that is not UTF-16 is binary: `read_file` refuses it and suggests `re_probe` or `Format-Hex`.
* `read_file` with `lines` (`120-180`, or one line, `120`) reads exactly those lines, still at most 800 at a time. With `since`, a step of the run, it returns a diff of what changed in the file since that step started, or a short note when nothing did, in place of the text. `diff_since` does the same for the working directory: the files changed, new, and deleted since the start of a step, whatever changed them, committed or not. This needs no git: text up to 1 MB a file and 32 MB in all is kept in memory while the run's process lives, so after a resume the history starts at the step it resumed from. Changes made outside the run's tools count for the step that notices them, and build and package folders are left out.
* `grep` searches text files for a regular expression and returns `path:line: text`, 100 matching lines or `max` (at most 500), under a `path` and for the files a `glob` picks. `list_dir` lists a folder, `depth` levels deep (at most 8). Neither needs `rg` installed, follows a link it comes across, or goes into build and package folders such as `target` and `node_modules` unless `path` names one.
* Calls at the start of a reply that only read, `read_file`, `git_status`, `git_diff`, `git_log`, `git_show`, `web_search` and `web_fetch`, run at the same time, and their results come back in order. A call after one that may change something runs in its turn, so it sees the change.
* `finish` claims the goal is met. With checks, the runtime runs them and the run only ends if they pass. Without checks, the run ends.
* `verify` runs the open checks now. It is only offered when the goal has checks.
* `update_check` changes the command of a check that is wrong itself. It is only offered when the goal has checks. See [Changing a check](#changing-a-check).
* `memory_note` saves a lesson, fact, failure, preference, or decision to memory. With kind `scratch` it keeps a working note of at most 240 characters for this run only: the note stays in view when the conversation is compacted and is not saved to long term memory. A longer note is refused, and when the notes are full the reply names the oldest ones it dropped.
* `web_search` and `web_fetch`, the research tools, are on by default. `web_search` finds pages and needs no key: it uses DuckDuckGo, or Tavily or Brave Search when a key for one is saved or set as `TAVILY_API_KEY` or `BRAVE_API_KEY` (Tavily first, then Brave, then DuckDuckGo, and a failing key falls through to the next). `web_fetch` reads a page and returns its text without scripts, menus, and footers, cut to a length the model chooses and pageable with `start`. It reads HTML, plain text, and JSON, and says plainly when a page is a PDF or needs JavaScript. Turn research off with `research = false` under `[run]`, `--no-research` on `run` or `resume`, or the switch in Settings.
* The git tools and `github` are on by default; see [Git and GitHub](#git-and-github) below.
* The desktop tools, on a run with `--window` or `--full-screen`, are in [the next section](#seeing-and-driving-the-desktop).

With a `--game-dir`, a shell command or check that names that folder may read it, copy files out of it, and start the programs in it. One that would create, change, or delete something there is refused before it runs, whether by a full or relative path, through a link, by a redirect, or by an option that says where a build goes, and so is a program not known to only read that is given a path there: copy the file into the working directory first. The command is read, not run, so a path that no part of it spells out is not caught: one in the code of a script or program it starts, one put together while it runs or joined from pieces, one read from a file, or one through a link the same command makes. What the game itself writes is not stopped. The `workbench` tool's arguments are held to the same: its options that read, such as `--binary` and `--file`, and `launch` may name the game's folder, and any other argument that does, such as `--out`, is refused, as is a `build` without `--out` whose spec is there. The same holds when a shell command runs `makingrest-wb`. A program `launch` starts from the working directory may be told where the game is, but not to write there; any other, such as `cmd.exe`, is judged as if the shell ran it. Paths inside a build spec or a Lua file are not looked at.

The file tools refuse paths outside the working directory. The shell tool is not sandboxed. It runs as you, with your permissions. Point runs at a folder you are happy for it to change, and do not run it with a real model against anything you cannot afford to lose.

### Git and GitHub

In a git repository a run gets:

* `git_status`: the branch, how far it is ahead of or behind its upstream, and what is changed, staged, or new.
* `git_diff`: unstaged changes, or `staged`, or against a `base` ref or range such as `main...HEAD`, narrowed to `paths`, or as `stat` for files and line counts only.
* `git_log`: recent commits as hash, date, author, and subject, for a `ref`, a `path`, or commits whose message has `grep` in it.
* `git_show`: one commit with its diff, or a file as it was at a commit.
* `git_branch`: list branches, create one and switch to it, or switch.
* `git_commit`: commit what is staged, or stage `paths` or `all` first. It uses the git identity set on your computer and runs the repository's hooks.
* `github`, when a GitHub token is found (below): the repository the `origin` remote points at, or any as `owner/name`. It lists and reads issues and pull requests with their comments, a pull request's files, reviews, and diff, CI results for a pull request or commit, files at any ref, and searches code and issues.

Git runs directly, with no shell in between, so a commit message or a path is never read as a command. Git never prompts. A ref that looks like an option, or a path outside the working directory, is refused.

`github` is offered only with a token, since without one it could only read public repositories at GitHub's low anonymous rate limit, which `web_fetch` does as well, and its description would be sent with every request for nothing. A token also lets runs read private repositories and search code. It is read from `GITHUB_TOKEN` or `GH_TOKEN`, then a token saved under Keys in the app (saved in Windows Credential Manager like the other keys), then the `gh` command line's sign-in if you have used `gh auth login`. A GitHub Enterprise server is used when `GITHUB_API_URL` names its API, such as `https://github.example.com/api/v3`.

Writing to GitHub is off by default, because it acts in public under your account. With `github_writes = true` under `[run]`, or **Let it push and post on GitHub** in Settings, runs also get `git_push` and the `github` actions that comment, open issues, and open pull requests. `git_push` pushes a branch with the credentials git already has on your computer and sets its upstream. It refuses force pushes and refuses to push to the default branch (main, master, or whatever the remote calls its default), so the way to land work is a branch and a pull request.

In a folder that is not a git repository, and does not become one through git checkpoints, none of these are offered, so they cost nothing there. A planner has the read only git tools and `github`. Executors that work side by side get no `github`, `git_commit`, branch changes, or `git_push`, because each works in a copy of the project that is merged back as a diff; the planner or a lone executor commits afterwards. Turn all of it off with `git = false` under `[run]` or the switch in Settings.

## Binary analysis

Every run gets the binary analysis tools; there is no toggle. Nine `re_*` tools cover programs without source and crash dumps, backed by the bundled tools:

* `re_probe` identifies a file without running it: format (PE, .NET, ELF, Mach-O, minidump), architecture, SHA-256, sections and imported DLLs, which analysis tools are ready (Ghidra, JDK, dnSpyEx, Detect It Easy), and what earlier runs saved about that exact binary.
* `re_inspect` reads a binary's structure locally: PE views `summary`, `sections`, `imports` (standard and delay-load), `exports` (named, ordinal, forwarded), `strings`, `load_config` (TLS callbacks, CFG flags/table, security cookie, SafeSEH), `resources` (type/name/language, RVA/size/digest), `entropy` (file, per-section, high/low runs); on .NET targets, `types` (member signatures, enums, constants) and `native` (P/Invoke boundaries) come from the dnSpyEx cache.
* `re_search` searches `strings`, `symbols` (PE exports/imports, Ghidra labels, .NET names), `procedures` (Ghidra function index or .NET cache), `instructions` (capstone disassembly text), and `bytes` (IDA-style patterns such as `48 8B ?? 05` over executable sections).
* `re_decompile` gets pseudocode, assembly, callers, or callees for one function. Native targets use Ghidra C and capstone assembly; .NET targets use dnSpyEx C# and IL and take `Type.Method` or `Namespace.Type::Method`. Addresses may be a VA or an RVA.
* `re_trace` navigates the cached Ghidra function index: `call_graph` (direction `callers` or `callees`, depth, limit), `path` (shortest observed call path), and `feature` (literal match over function names, exports, and strings with one batched xref run). It is offered on native, Source, Unity IL2CPP, and Unreal profiles; .NET and Unity Mono get eight tools without it.
* `re_evidence` saves symbols, struct layouts, offsets, findings, and crash root causes against a binary's hash, lists them, and reads large results back by handle (`rs_...`). Findings survive compaction, are shared with parallel executors, and are shown to later runs. Legacy `ev_...` handle rows stay readable.
* `re_crash_logs` finds recent crashes in one call: Application Error (1000), Windows Error Reporting (1001), and .NET Runtime (1026) events, dumps in WER, CrashDumps, and engine crash folders, and error lines and exit codes from log folders (`log_dirs` under `[re]`, or `dirs`).
* `re_crash_analyze` reads a minidump locally: exception code and meaning, faulting module, base, and RVA, the crashing thread, top frames as module and RVA, registers, and the main modules. A fault inside Windows or the C runtime is blamed on the first calling frame outside them. The signature (module, RVA, exception code) is saved, so a repeat says how often it was seen and what it was diagnosed as.
* `re_crash_correlate` explains a crash site in one call: the RVA and the next frames in that module mapped onto the local binary, Ghidra/dnSpyEx pseudocode, the disassembly around the faulting instruction, the callers, and the struct layouts, offsets, and earlier crashes saved for that binary. It says when the local binary is a different build.

**Choices select the tools.** The run's cheat mode (`external`, `internal`, `dma`), game profile (engine and anti-cheat), probed target, pinned menu template, visual goal, and control setting resolve a tool profile. Cheat mode selects the helper commands (local `mem` roots and the CE bridge for external/internal; `mem --root dma`, `dma`, and `agent` for DMA) and the build/launch/verify recipes. All nine analysis tools keep stable native and managed schemas across starts, detection changes, executors, and resumes. When the workbench is enabled the model also gets a `workbench` tool: one runner for the bundled `makingrest-wb.exe` whose allowlist and description follow the profile (for example `mem scan --type u32 --value 100 --root process`). A command outside the profile is refused with the allowed list; `shell` remains for files, scripts, and fallback. A target detected mid-run updates the guidance with a short tool-profile note, while the system prompt stays cache-stable. The New run page shows a **Tools for this run** preview using the same resolver, and a game profile's preferred mode appears as a **Use &lt;mode&gt;** link when it differs from the chosen mode.

**Bundled tools and caches.** Analysis needs no Node.js, no npm, and no external agent runtime. Ghidra headless runs on the bundled Temurin JDK with one persistent project per binary under `<state folder>\cache\ghidra-v2\<sha256>\`; later function decompiles and xref batches reuse it. dnSpyEx console output is cached under `<state folder>\cache\dotnet-v1\<sha256>\`. capstone handles disassembly and instruction/byte search, Detect It Easy summarizes non-PE artifacts, and crash dumps are read locally. Time limits: decompiling one function may take 30 minutes (`[re] decompile_timeout_secs`), importing/analyzing a binary or building a dnSpy project 20 minutes (`[re] open_timeout_secs`), and other xref/index/IL calls 10 minutes (`[re] call_timeout_secs`). `[re] ghidra` overrides the bundled Ghidra folder; `log_dirs` feeds `re_crash_logs`; `max_output_bytes` caps inline results. Large results are written to `re` in the run folder and the model gets an outline with a handle (`rs_...`) instead.

Legacy `[re]` keys still parse: `enabled`, `install_dir`, `node`, `ida`, `hopper`, `kuna`, and `server_side_families` are ignored. `--re` and `--no-re` and the `makingrest re` subcommand are gone.

```toml
[re]
ghidra = "C:/Tools/ghidra_12.2"
log_dirs = ["C:/Users/me/AppData/LocalLow/Studio/Game"]
max_output_bytes = 6144
```

## Where run data goes

The state folder is, in order:

1. `--state-dir`, if given.
2. `MAKINGREST_HOME`, if set.
3. On Windows, `%LOCALAPPDATA%\MakingRest`.
4. Elsewhere, `$XDG_STATE_HOME/makingrest`, or `~/.local/state/makingrest`.

Each run gets `runs/<run id>/events.jsonl` in that folder. The task store and checkpoints are in `goals.db` and memory is in `memory.db`, both in the state folder itself. The run id is the UTC start time plus a short suffix, such as `20261207T144428Z-79a0`. Each line is one event:

```
{"seq":4,"at_ms":1796741068123,"kind":"tool_result","data":{"step":1,"id":"fake_1_0","name":"write_file","ok":true,"content":"wrote 5 bytes to hello.txt"}}
```

Event kinds are `run_started`, `user_message`, `model_message`, `tool_call`, `tool_result`, `model_error`, `run_ended`, `run_resumed`, `verification`, `check_updated`, `checkpoint`, `memory`, `stuck`, `compaction`, `requirements`, and `desktop`. A `requirements` event is written for every finish audit and when you accept a run. A `desktop` event is written for every mouse or keyboard action and for every refusal, with the reason. Messages the runtime adds, such as check reports and memory briefings, are `user_message` events from `runtime`. A `model_message` includes any reasoning the model returned with the reply. Each line is written out before the next step, so the log is readable after the process is killed; it is forced onto the disk at once for starts, ends, resumes, checkpoints, compactions, and changed checks, and otherwise at most every two seconds. Images attached with `--image` are logged by name and size only. Screenshots are saved as JPEG files, at the size the model saw, in `runs/<run id>/screens` and logged by path, so a resumed run shows the model the same pictures.

To read a log:

```
cargo run -p makingrest-cli -- runs
cargo run -p makingrest-cli -- log --run <run id>
cargo run -p makingrest-cli -- log --run <run id> --json
```

## Seeing and driving the desktop

This part works on Windows and was tested on Windows 11. The desktop commands are for Windows, and on Linux they say so. The recorded variants below work on Linux too.

A run only sees windows you name:

```
makingrest run --goal "Fill in the form and press Save" --window "Expense Form" --allow-control --model <provider>:<model>
```
* `--window <title>` approves every window whose title contains that text, ignoring case, plus the dialogs those windows open. It can be repeated. `--process <exe>` approves every window of an app by its executable name, such as `notepad.exe`, which holds when the title changes as the app works. It can be repeated too. `--full-screen` approves the whole desktop instead.
* Without `--allow-control` the agent can look (screenshots and the UI tree) but cannot click or type. `resume` keeps the control the run had; pass `--allow-control` or `--no-allow-control` to change it.
* To stop a run that has control, press Ctrl+Alt+Backspace, or run `makingrest stop --run <run id>` from another terminal. `--executor <number>` stops only that executor of a planner's run, and the planner goes on. The run stops before its next step or its next action, with exit code 7, and can be resumed.
* MakingRest runs as a normal program under your account. It is not a Windows service and should not be run as one, because a service has no desktop to see.

### What the agent can do

* `screenshot` captures an approved window. The image is shrunk to fit 1280 by 800 and sent to the model with the next message. Click coordinates are pixels in that image, and the runtime maps them back to the screen, even if the window moved since. The last three screenshots stay in the conversation and older ones are replaced by a note. Giving `x`, `y`, `width`, and `height` zooms into that part of the last screenshot at full resolution, for reading small text; click coordinates keep referring to the full screenshot, and the reply says how a point in the zoomed view maps to it. A screenshot of a window also lists its clickable elements (buttons, fields, links, list, menu, and tab items) with their ids and where they are in the image, such as `[e7] button "Save" at (412, 88)`, up to 30 of them, so the model can click by id straight from what it was shown. The elements are read while the picture is encoded, and a screenshot whose pixels and window position are exactly those of one in the last 20 seconds shows that one's list without reading the window again. A click at a point outside the image that looks like it was given in the screen's own pixels is refused with the point it most likely meant.
* `ui_tree` reads the window's accessibility tree: buttons, text boxes, menus, and their text. Each element gets an id such as `e7`, and `find` narrows the list. Elements also carry the state that matters for acting on them: whether a check box is on, whether a list or tab item is selected, whether a menu is open, and whether a control is disabled. A password field is marked and its text is never read.
* `list_windows` lists the approved windows that are open, each with its `window_id`. Every tool that works on a window takes either `window`, a part of its title, or `window_id`, which is exact and stays the same when the title changes. A title that fits several windows is an error that lists them with their ids, unless it is the whole title of one of them. A click, scroll, or drag given a `window_id` lands on that window or a dialog of it, or is refused.
* `wait_for_screen` waits until an approved window stops changing and returns as soon as it is still, looking every 130 ms, or fails after 3 seconds. It can also wait for a `text` to show, an `element` to appear, or a `region` of the last screenshot to look different from when the model last saw it, however much else moves; those fail after 10 seconds. With `text` or `element`, `region` is where to look for them. `timeout_ms` changes either limit, from 300 to 15000. A wait that fails shows the window as it was last captured, after the error, even with `look: false`. It saves the model from guessing how long to wait, and from taking screenshots until something changes.
* `open_browser` opens a page in Edge or Chrome with a clean temporary profile, so the agent can look at something it built. It takes an http or https address, or an HTML file inside the working folder. The browser window is approved for the run and closed at the end.
* `open_app` starts a program from the working folder, such as a game or an app the agent built, and approves its windows for the run, so the agent can look at it and use it without you approving it by hand. On Windows it takes an `.exe` inside the working folder, with optional arguments. The program is closed when the run ends. A program that hands off to another program, such as a launcher, gets only its own windows approved.
* Games and other apps that draw their own interface have no UI tree. For them `ui_tree` reads the text on screen with the text recognition built into Windows and lists each line as a `text` element that `click` accepts like any other; pass `"read_text": true` to read the screen of an app that has a tree too. Reading text is slow, so only what is needed is read: the part a `region` names, or, while waiting for a text, the rows of the window that changed since its text was last read. A window that looks the same is not read again. Windows needs a text recognition language, which comes with most display languages.
* With `--allow-control`: `click`, `type_text`, `press_key`, `scroll`, `drag`, `hover`, `focus_window`, `desktop_batch`, and `close_window`. Anything that takes a point also takes an element, by id or by its exact role or name, such as `"element": "Done"`. `hover` moves the pointer without pressing, for a tooltip or a hover menu. `focus_window` brings a window to the front so keys go to it without a click.
* `press_key` takes one key or combination, several separated by spaces (`tab tab enter`), and `repeat` for the same keys again (`down` five times). Every press is checked before any is made, and one call makes at most 50.
* `desktop_batch` runs several actions in one call, in order, and stops at the first step that fails, showing the window as it was then. Use it when the whole sequence is already known, such as click a field, type, press Tab, type again. It is the difference between filling a form in one step and one step per field. Each step waits for the window to settle before the next, so a menu or dialog one step opens is there for the step after it. Steps may also be `focus_window` and `wait_for_screen`, so one call can click Play, wait for "Join server", and click that. A step that names no window uses the batch's. It takes up to 20 steps.
* Calls are read forgivingly, since models learn computer use on more than one convention. A single `computer` tool with an `action` (`left_click`, `type`, `key`, `scroll`, `left_click_drag`, `zoom`, and so on), names such as `double_click` or `mouse_move`, `coordinate: [x, y]`, keys as a list or with xdotool names such as `Return` and `Page_Down`, a scroll as a direction and an amount or in pixels, and batch steps written flat are all read as the matching desktop tool, so a model is not sent back for using another tool's spelling.

After an action the runtime waits for the window to stop changing rather than for a fixed time, so a quick click is not padded out and a slow app is still given the time it needs. A window that is already still is confirmed in a few tens of milliseconds. It then shows the model a screenshot of the settled window in the same reply, so acting and looking cost one step instead of two; `desktop_batch` shows it once, after its last step, and `"look": false` on an action skips it. `"zoom": [left, top, right, bottom]` on an action shows only that part of the window afterwards, at full resolution, which saves a second call to zoom. A model that takes no images gets no screenshot and is told to read the window with `ui_tree`.

The desktop tools are the only way the agent reaches the screen. The planner and every executor are told which tools they have, and a run or an executor without them is told so. A shell command that drives the mouse, the keyboard, windows, or the screen is refused before it runs, and so is a command that runs a script file in the working folder that does. That covers Python input libraries such as `pyautogui`, `pynput`, `pywinauto`, and `keyboard`; `SendKeys` and `AppActivate`; user32 calls such as `SetCursorPos`, `SendInput`, and `SetForegroundWindow`; screen grabs such as `CopyFromScreen` and `ImageGrab`; and AutoHotkey, AutoIt, `nircmd`, and `xdotool`. Writing such code is allowed, since a project may be about it; running it is not, because it would act outside the windows you approved. Commands that only read, and `git` commands, are not checked.

### What is refused

Every refusal is written to the log as a `desktop` event and shown to the model, so it can adjust.

* A click, scroll, hover, or drag whose point is not on an approved window, or is on a window that covers it. When an approved window is only covered by another one, it is brought to the front first and the point is checked again.
* A window that appears on top between the check and the press. The pointer is moved to the point first, and what is under it there is checked again, so a notification or a dialog that pops up takes no click.
* Typing when an approved window is not in front. Text is typed in short pieces, with a check before each that the approved window still has focus.
* Key combinations that switch windows or open system screens, such as the Windows key, Alt+Tab, Ctrl+Esc, and Ctrl+Alt+Del, and the stop hotkey itself.
* Anything at all while the screen is locked. The lock is read from the input desktop Windows gives the process, so it is caught even when no lock screen window is in front.
* A point the pointer cannot be moved to. The position is read back after every move, so a click never lands somewhere other than where it was aimed.

### Desktop commands

```
makingrest windows                                    # monitors and open windows
makingrest monitors                                   # monitors with names, sizes, scale, and stable ids
makingrest monitors --identify                        # flash each monitor's number on its screen
makingrest windows --at 640,400                       # which window is at a point
makingrest capture --window "Calculator" --out frame.png
makingrest drive --demo                               # the control self test
makingrest verify-visual --image shot.png --goal "the heading reads MakingRest" --model <provider>:<model>
makingrest stop --run <run id>
makingrest stop --run <run id> --executor 2             # stop one executor; the planner goes on
makingrest set-executor --run <run id> --model <provider>:<model>   # executors from the next handoff, or on resume
makingrest set-planner --run <run id> --model <provider>:<model>    # the run's own model from its next step, or on resume
```

Coordinates are physical pixels on the whole desktop, so a 4K screen at 200 percent scaling is 3840 wide, not 1920. Captures use DXGI desktop duplication for monitors and the window's own drawing for windows, so a window behind others is still captured. GDI is the fallback for both. The first frame a fresh duplication hands out is sometimes black, so a black frame is read again before it is taken as a real black screen. The duplication object is released after each capture, so a run never stops you sharing or recording your screen. A frame captured a moment ago for the same area is reused while it is fresh, so the probes the runtime does around one action cost one real capture instead of three. The screen hash is read from a few dozen rows of the frame rather than all of it, which is what makes "did anything change" cost well under a millisecond on a 4K screen.

`drive --demo` starts `makingrest-helper`, a small window from this repo with a text box and a Done button. A scripted model takes a screenshot, reads the UI tree, types a known line into the text box, tries a click outside the window and the Windows key (both refused and logged), and presses Done. The helper reports what it received, and the demo passes when that matches and both refusals are in the log. `drive --demo --recorded` does the same on an in memory desktop, which needs no display. Build the helper first with `cargo build --workspace`.

`verify-visual` checks one image. `--reference <png>` compares it with a reference, and `--model <provider>:<model>` asks a model. `--model fake` replays `recorded.json` next to the image (or `--recording <file>`), and `--record` with a real model saves its verdict there. The fixtures in `fixtures/visual` were recorded that way:

```
makingrest verify-visual --image fixtures/visual/broken.png --goal "the heading reads MakingRest" --model fake   # fails, exit 6
makingrest verify-visual --image fixtures/visual/fixed.png --goal "the heading reads MakingRest" --model fake    # passes
```

The headed tests drive the real desktop, so they are off by default. On Windows, with the screen unlocked and nothing important in front:

```
cargo build --workspace
$env:MAKINGREST_HEADED = "1"
cargo test -p makingrest-cli --test phase3_exit_test -- --ignored
```

## Timing the harness

`makingrest bench` times the harness itself, with scripted models that answer at once, so everything it measures is the harness: how long a shell command takes, how many checks ran and how many were reused, the time in each tool, and the harness's own work between replies. It runs a single model scenario and a planner with one executor, on a small project it makes under `bench/` in the state folder (or `--out <folder>`), and needs no provider or key. `--json` prints the numbers as JSON; they are also saved as `report.json` there.

## Trying a real model

Each provider reads its key from an environment variable, such as `OPENROUTER_API_KEY` or `VENICE_API_KEY`, or from a key saved in Windows Credential Manager. The environment variable wins when both are set. The key is sent only in a request header and is never written to the event log, printed, or included in error messages. [providers.md](providers.md) has the variable for each provider. The example here uses OpenRouter.

The quickest way on Windows is to save it once:

```
makingrest keys set openrouter
```

It asks for the key without showing it and saves it as `MakingRest/openrouter` in Credential Manager. The desktop app's Settings, Keys tab does the same. Or set an environment variable for your user, then open a new terminal:

```
[Environment]::SetEnvironmentVariable('OPENROUTER_API_KEY', '<your key>', 'User')
```

Then run a small goal in a scratch folder:

```
mkdir $env:TEMP\mr-try
cargo run -p makingrest-cli -- run --goal "Create notes.md with three facts about the Rust language, then read it back" --model openrouter:openai/gpt-4o-mini --workdir $env:TEMP\mr-try --max-steps 10 --max-time 5m
```

On Linux, `export OPENROUTER_API_KEY=<your key>` in the shell first.

`makingrest keys list` and `makingrest providers` show which keys are set, and where from, without showing them. Linux has no key store, so use environment variables there.

## Run defaults

The `[run]` section of `config.toml` holds what every run starts with, so you do not have to repeat flags. The app's Settings, Defaults tab edits the same section. A flag on the command line always wins.

```
default_model = "openrouter:stealth/tinsel-alpha"

[run]
allow_control = true          # mouse and keyboard, in approved apps only
apps = ["notepad.exe"]        # approved by program name
windows = []                  # approved by window title
full_desktop = false
checks = ["cargo test"]       # must pass before a run counts as done
visual_checks = []            # judged from a screenshot
max_steps = 50
max_time = "30m"
git_checkpoints = false
when_stuck = "normal"         # early, normal, or patient
monitor = "primary"           # primary, all, or a stable monitor id
research = true               # web_search and web_fetch; false turns them off
git = true                    # the git tools and github; false turns them off
github_writes = false         # true lets runs push branches, comment, and open issues and pull requests
disk_warn_gb = 5              # tell the model once a run has added this much; 0 is off
disk_stop_gb = 50             # pause the run once it has added this much; 0 is off
keep_runs = 0                 # keep only the newest run folders; 0 keeps them all

[compaction]
compact_at = 256000
```

Checks given with `--verify` or `--visual` replace the default checks for that run, and `--no-default-checks` skips them. Windows or apps given with `--window` or `--process` replace the default ones. `--no-allow-control` turns control off for one run when the default turns it on. `when_stuck` sets how soon a run counts as stuck: `early` changes course after fewer repeats, `patient` waits longer.

Every five steps the run measures how much it has added to the working folder. Past `disk_warn_gb` the model is told once, with the biggest files written since the run started. Past `disk_stop_gb` the run is paused with the same list; make room or raise the limit, then resume it. With `keep_runs`, starting a run removes the folders of older runs beyond that many, except runs that can still be resumed; an executor's folder goes with its planner's.

## The desktop app

MakingRest also comes as a Windows app. It is a window over the same files the CLI uses, so anything started in one shows up in the other.

* **New run.** One big box for the goal in plain words, an optional work folder, and Start. Directly below **Visual goal** are three run choices: **Cheat mode** (External, Internal, or DMA), **Game** (auto-detect from target, a saved game profile, or no game profile), and **Menu template** (the saved overlay menu to build, with **Open menu builder** beside it). Below them, a **Tools for this run** card previews the analysis tools, memory/build helpers, and guidance the run will get for those choices; it refreshes as the mode, game, menu template, visual goal images, or control setting change, and shows **Use &lt;mode&gt;** when the game profile prefers another mode. The Game hint shows the profile's engine, anti-cheat, preferred mode, facts, and open crashes. The cheat mode and game are saved with the draft like the other fields on the form. The work folder starts empty, with the placeholder `Desktop (default)`, and is never filled in from an earlier run. When it is left empty the run works in your Desktop folder, found through the Windows known folder for the Desktop, so a Desktop moved to OneDrive is found too (on Linux, the XDG desktop folder, then your home folder). The command line is unchanged: `makingrest run` without `--workdir` still uses the current folder. Everything else comes from your defaults, and a line under Start says what they are. **More options** changes things for that run only: the model (shown by name, such as MiniMax M4 through OpenRouter), mouse and keyboard on or off, more apps to approve, extra checks or skipping the default ones, step and time limits, and reading the goal from a goal file. Picking DMA also shows a short helper status with a link to Settings when the helper is not paired yet. **Game folder (read only)** is optional, stays with the draft, and is passed as `--game-dir`; a folder that does not exist is refused before the run starts.
* **Menus.** A website-builder style menu builder for overlay menu templates. Pick a saved template or start a new one on the left, drag or click bricks (Panel, Group, Label, Checkbox, Slider, Keybind, Combo, Button, Separator, Tabs, Whole number, Multi-select, Colour, Status) onto the canvas, move them with the pointer, and resize from any of the eight handles. Shift keeps a corner brick's proportions; the grid snaps to 8 pixels and can be switched off. Click a brick to edit its label, values, position, size, and z-order in the inspector; with nothing selected the inspector edits the canvas size, colours, corner radius, and opacity. Undo/redo, paste, zoom, a clean preview, and duplicating or deleting the whole template are in the toolbar. Templates are stored as JSON in `<state folder>\menu-templates\<id>.json`; the built-in `default` template is seeded on first use and cannot be deleted. The right column has **Inspector** and **AI helper** tabs. The AI helper uses the default model from Settings: describe the menu or ask for a change, and it replies with a short message and applies a complete template as one undoable edit so you can adjust it on the canvas. Enter sends, Shift+Enter adds a new line, and a missing default model shows an **Open Settings** card. The conversation lasts for the current builder view; Undo restores the menu before an AI change.
  * **Groups hold their bricks.** A brick added, or moved by itself, to lie wholly inside a Group brick joins that group, and a group can sit inside a larger one. Drag it out to take it out again. Moving a group, by dragging it, with the arrow keys, or with X and Y in the inspector, takes its contents along at the same offsets and stops where any of them would leave the canvas. Bricks a group is moved over do not join it. Resizing a group leaves its contents where they are; it takes in loose bricks it now surrounds and lets go of those whose middle is no longer inside. Duplicating or deleting a group does the same to everything in it.
  * **Pages.** Add a Tabs brick, name its pages in the inspector, and pick a **Page** for each brick that belongs on one. A brick without a page is on every page. Click a page's name on the canvas, or use **Page on the canvas** in the inspector, to work on that page; bricks on the other pages are not drawn, selected, or put into groups meanwhile. New bricks are on every page unless they are added inside a group, which gives them its page.
  * **Shown when** and **Enabled when** make a brick depend on a checkbox, keybind, combo, tabs, or multi-select, or on whether a game is attached. A hidden or disabled control keeps its value. The page and both conditions of a group are set for everything in it: bricks with a **Shown when** of their own keep it, and the control that a condition asks about is left out. A brick that joins a group takes on its page and **Shown when**. A choice that would make a brick depend on itself is not offered.
  * **Ids and options keep their links.** Changing a brick's **Id**, or the name of a page or option, updates every page and condition that uses it. Deleting a brick takes away the conditions that ask about it, and what was on the pages of deleted tabs moves to the page the tabs were on. Copies made together depend on each other. Pasted into another template, bricks lose the pages and conditions that name a brick left behind, and a message says how many.
  * **Preview** follows pages and conditions as the built menu does. **Game attached** in the inspector stands for a running game, and a keybind that a condition asks about gets a switch there as well, because the preview reads no hotkeys.
  * **Select several bricks** with Shift+click, which adds a brick or takes it out, or by dragging a box from an empty part of the canvas or beside it. The box picks the bricks it touches, but a panel or group only when it is wholly inside. Hold Shift to add the box to the selection; it can then start on top of a brick. Escape cancels a box or a drag. The selected bricks move as one block, and one undo takes back the whole move.
  * **Align and Distribute** show in the inspector while several bricks are selected. **Left**, **Center**, **Right**, **Top**, **Middle**, and **Bottom** line up two or more bricks within the space they take together. **Across** and **Down** make the gaps between three or more equal, and leave the first and last where they are. A group counts as one block with its contents.
  * **Copy and paste** with Ctrl+C and Ctrl+V, or **Copy** in the inspector and **Paste** in the toolbar, within a template or from one template to another. A group is copied with its contents. Pasted bricks keep their place, shifted when the original is still there, and are moved in to fit a smaller canvas. A bind name the template already uses gets a number, so `aim` becomes `aim_2`, and a message lists what changed; other bind names stay as they are. Copied bricks are kept until the app closes. Ctrl+D duplicates the selection without its bind names, and Delete removes it. These shortcuts edit the menu only outside text fields and the preview.
  * **Problems** are marked while you edit: on the brick, on the field, and in a list below the inspector that opens the field to fix. A template with an error, such as a slider whose Max is not above its Min, is not saved until it is fixed. A warning does not block saving.
  * **A late AI reply is not applied by itself.** If you edited the menu or opened another one after asking, the AI helper says so and waits for **Replace** or **Discard reply**.
  * **A template file that cannot be read** is listed with its path and error beside the good templates. MakingRest leaves the file as it is and does not give its id to a new menu.
* **Welcome tour.** On first launch (and once after upgrading from 1.1), a four-step modal explains what MakingRest does, lists the remaining built-in providers with live key status and an **Open Keys** shortcut for each, introduces cheat modes, menus, helpers, and DMA pairing, and links to setting up a key, the menu builder, and starting a run. Back/Next, the progress dots, Skip, and Escape close or move through it; the **Show welcome tour** button in Settings, Advanced reopens it.
* **Run view.** The activity trail and message composer stay primary. Right-rail tabs hold Usage, Checks, Screenshots, Memory, and Output one at a time. **Stop** uses the same stop path as the CLI and Ctrl+Alt+Backspace. **Resume** keeps the run's previous control setting; **Options** holds control variants, the step and time limits, the game folder, and compaction. A changed game folder is kept for later resumes, an emptied one resumes the run without it, and the heading shows the one in use. When a run has used up a limit, a box for the new one shows beside **Resume**, and neither Resume nor a message continues the run until it holds a larger number. Long runs still open at their newest 3,000 events with bounded DOM history and **Load the whole run** available. Crash details appear when a process stopped unexpectedly.
* **Runs.** Every run in the state folder, newest first, with tabs for running, needs a look, and done. **Clear runs** removes every stopped run's folder, executor folders, and `goals.db` rows after a confirmation; each row and the run header also have a **Delete** button. Live runs are skipped or refused with a message to stop them first, and `memory.db` and `binary.db` stay intact.
* **Memory.** The **Games** tab lists game profiles with filters, target versions, the exact **Run preview** brief (token count, omitted counts, workspace card preview), facts grouped by kind with source/version filters and Confirm/Stale/Refute actions, recipe slots and game notes, crashes, and linked runs. Editing a profile suggests engines (`native`, `dotnet`, `unity_mono`, `unity_il2cpp`, `unreal`, `source`) and anti-cheat classes while keeping custom text, and shows a read-only **Tools for this game** preview for the chosen mode. **Playbook** browses every note with filters for game, scope, kind, topic, retired state, and search, and keeps pin, edit, scope change, merge, retire, restore, delete, purge, and history actions plus the workspace card editor under the Workspace filter. **Runs** shows a run's memory budget by phase including Game and Tool profile, the injected game brief, target facts and crashes saved, records shown with outcomes, candidates, and records written. **Needs a look** groups stale game versions, open crashes, unlinked targets (with assignment), facts to confirm, and flagged/contradicted/misled/proposal/import review items. A **What a run sees** button previews a game's exact brief. Notes added by hand still go through the CLI and start at 80 percent confidence.
* **Settings.** Three tabs. **Defaults** is what every run starts with, in plain words, saved to the `[run]` section of `config.toml` (see Run defaults above): the default model, whether it may use the mouse and keyboard, the apps it may control, checks to run every time, checking the result by looking at the screen, git checkpoints, git and GitHub and whether runs may push and post there, when to summarize long conversations, what to do when stuck, and limits. Memory has its own section with the on switch, how much tidying runs, what gets captured, and how much memory a run sees. The **Game workbench** section has two cards. **Ready to use** checks the CLI, bundled tools, workbench helper, **Binary analysis (Ghidra)** (requiring the bundled Ghidra headless and JDK and reporting dnSpyEx, x64dbg, and Detect It Easy availability), Cheat Engine bridge, DMA card, screen/capture/admin probes, DMA helper pairing, and menu-template folder, showing a state and a fix for each. **DMA helper connection** copies the helper to the Desktop, checks reachability, starts pairing, shows the six-digit code to compare, confirms, and unpairs. The old Reverse engineering section and REA card are gone; analysis is always on. **Keys** has a row per provider with a masked field and Save, Remove, and Test buttons. Saved keys go to Windows Credential Manager, and the window only learns whether each key is set. A second card holds the optional Tavily and Brave search keys for the research tools, and a third the optional GitHub token; its Test says which account it signs in as. **Advanced** has the provider list with kinds and base URLs, where files live, a **Show welcome tour** button, and an editor for `config.toml`, checked with the same parser the CLI uses before it is saved. The AI menu helper uses the default model and key from **Defaults** and **Keys**; OpenAI, Anthropic, and Google Gemini are no longer built-in providers, though config-defined `[providers.anthropic]` and `[providers.gemini]` entries still use their adapters.

Runs started from the app are launched through the `makingrest` CLI with their output written to a file, so a run behaves exactly as it does in a terminal and keeps going if the window is closed, or if the app is ended from Task Manager.

The window is kept light. While it is minimized it asks WebView2 to hold as little memory as it can, and takes it back when shown. It draws without the graphics card, so it holds no video memory of its own, and nothing on it animates smoothly forever: what blinks to show a run is working blinks in two steps. Screenshots come to it at the size they are shown at, thumbnails as small JPEGs and the large view at most 1,600 pixels wide, while the full size picture stays on disk. A tool's result comes as its first 600 characters, and the rest is read from the log when you open the call. The run list and the context card follow a live run's log by reading only what was written since they last looked. Dark theme is the default, with a light theme one click away at the bottom of the sidebar. It keeps what it reads of each run's log down to running totals, the start and end events, and the newest plans, with no read buffer left behind per run (one left behind for every run listed came to a gigabyte with a few hundred long runs). Rows the trail takes out of the page are kept to be put back, up to 3,000 (1,000 for an executor's chat); older ones are let go, and **Load the whole run** reads them again and keeps them all.

**Text size and spacing.** Settings, Defaults, Display sets the text size (Small, Default, Large, Larger) and the spacing (Compact, Default, Roomy) of the whole window. They take effect at once and are kept for the next time the window opens. Every font size in the window is a step of one scale and every padding and gap a step of another, so each changes all at once and stays in proportion.

### Game-cheat workbench and overlay menus

A run started from the app picks its **Cheat mode**, **Game**, and **Menu template** below the visual goal on the New run page. The same choices are on the command line:

* `--game <id|name|hash>` preloads a saved game profile and its current target; leave it out to auto-detect from the first probed target. `resume --game ...` replaces the stored game.

```
makingrest run --goal "..." --mode external --menu-template default
```

* `--mode external|internal|dma` overrides `[workbench] mode` for the run. The New run page always sends the mode selected in its dropdown, so the old `[workbench] mode` setting is only a CLI fallback; it is no longer shown in Settings.
* `--menu-template <id|file>` resolves a saved template from `<state folder>\menu-templates\` or a template file path. The template is validated and copied byte-for-byte to `<run folder>\workbench\menu.json`; the run stores the template id and SHA-256. Editing or deleting the saved template later does not change that run. Resume keeps the pinned snapshot; removing the snapshot fails with `MenuTemplateMissing` and a fix, and `resume --menu-template <id|file>` pins a new copy.
* `makingrest-wb build` picks up the template automatically from `$env:MAKINGREST_WORKBENCH_DIR\menu.json` when `cheat.toml` does not name one, or from `menu = "menu.json"` in the spec. It writes deterministic ImGui C++ to `<out>\generated-menu.hpp`, defines `MAKINGREST_MENU`, adds the output folder to the include path, and records the template and header hashes under `menu` in `build-manifest.json`.
* `makingrest-wb menu check` prints every problem in a template as JSON and exits 1 only when one is an error; warnings are listed but do not block. `makingrest-wb menu generate` writes the menu's C++ and compiles it with the bundled external scaffold, so a template can be tried without a cheat or a game; `--out` picks the folder, `menu-build` in the workbench folder by default. Both take `--template <id|file>` and otherwise use the run's pinned template, then `default`. `makingrest-wb build` lists the same warnings under `warnings`.
* A build with a menu, or with `overlay = true`, also compiles the overlay host from `payload\templates\overlay-d3d11` and defines `MAKINGREST_OVERLAY`. The host opens the overlay window, runs the frame loop, and calls the cheat's `on_frame(State&)` with the menu's values. Insert shows or hides the menu and End closes the overlay; clicks go to the game except while the pointer is over the open menu.

Runs started from the app show the chosen cheat mode, game, menu template, and a **Tools** line in the run header (for example `External · Unity IL2CPP · 9 tools · CE bridge`), with a hover title listing the profile's groups and commands. A profile update detected mid-run appears as a compact `Tool profile` note in the timeline and is counted under that phase in the run's memory card. The model gets a profile-aware `workbench` tool when the workbench is on; its allowed command families and description follow the mode and game choices, and `--no-workbench` leaves the analysis tools available while turning off the workbench guidance and tool. Settings, Defaults, Game workbench shows whether each tool and service is ready to use and owns the DMA helper connection flow.

#### Tabs, pages, conditions, and live values

Menu templates use schema 2. A schema 1 file still opens and builds with nothing changed in how it works, and is written as schema 2 when it is next saved. Schema 2 added these kinds:

| `kind` | `default` | In the generated `State` |
| --- | --- | --- |
| `tabs` | One of its `options`, which are its pages; otherwise the first | `int`, the open page counted from 0 |
| `int_slider` | A whole number. `min`, `max`, and `step` are whole numbers too | `int` |
| `multi_select` | A list of its `options`; otherwise none | `has("Ammo")`, `any()`, and `count()` |
| `color_picker` | `#RRGGBB` or `#RRGGBBAA`; otherwise white | `Color` with `r`, `g`, `b`, and `a` from 0 to 1, which can be passed to an `ImDrawList` |
| `status` | The text it starts with; otherwise whether a game is attached | `std::string` for the cheat to change |

Any widget can have a `page` and a `visible_when`, and any control an `enabled_when`:

```json
{
  "schema": 2,
  "id": "pages",
  "name": "Pages",
  "widgets": [
    {"id": "pages", "kind": "tabs", "label": "", "x": 20, "y": 20, "w": 420, "h": 30, "options": ["Aim", "Visuals"]},
    {"id": "aim-on", "kind": "checkbox", "label": "Enable", "x": 32, "y": 70, "w": 200, "h": 28, "page": {"tabs": "pages", "name": "Aim"}},
    {"id": "bones", "kind": "int_slider", "label": "Bones", "x": 32, "y": 110, "w": 200, "h": 34, "min": 1, "max": 9, "default": 3, "bind": "max_bones", "page": {"tabs": "pages", "name": "Aim"}, "enabled_when": {"control": "aim-on"}},
    {"id": "loot", "kind": "multi_select", "label": "Loot", "x": 32, "y": 70, "w": 200, "h": 30, "options": ["Weapons", "Ammo"], "default": ["Ammo"], "bind": "loot", "page": {"tabs": "pages", "name": "Visuals"}},
    {"id": "ammo-color", "kind": "color_picker", "label": "Ammo", "x": 32, "y": 110, "w": 200, "h": 30, "default": "#FF404080", "bind": "ammo_color", "page": {"tabs": "pages", "name": "Visuals"}, "visible_when": {"control": "loot", "is": "Ammo"}},
    {"id": "players", "kind": "status", "label": "Players", "x": 20, "y": 500, "w": 300, "h": 24, "bind": "players", "visible_when": {"attached": true}}
  ]
}
```

A condition has either `attached`, which is true or false, or the id of a `control`. What `is` can be depends on that control:

| Control | `is` |
| --- | --- |
| checkbox, keybind | `true`, which it is without `is`, or `false` |
| combo, tabs | One of its options, which has to be given |
| multi_select | An option that has to be on; without `is`, any |

A page or condition that names a missing widget or option, or that leads back to its own widget, is an error. Groups are only there for editing: the generated menu does not pass a group's page or conditions on, so a template written by hand needs them on each widget.

```cpp
static void on_frame(makingrest_overlay::State& state) {
    state.players = std::to_string(count) + " in range";
    if (state.loot.has("Ammo")) draw_list->AddText(at, state.ammo_color, "Ammo");
}
```

A game counts as attached while the overlay runs with a `target_pid`. A cheat that reaches its game another way, such as over DMA, says so itself with `makingrest_menu::attached() = true;`.

#### Keybinds, bind names, and button actions

These menu template fields are optional apart from a keybind's `key`. Set them in the builder's inspector (**Mode**, **Bind name**, **Action**), ask the AI helper for them, or edit the template's JSON. A duplicated brick does not keep its bind name. A pasted one does, with a number added if the template already uses that name.

| Field | On | Meaning |
| --- | --- | --- |
| `key` | keybind | The starting key, such as `F1`, `INSERT`, `LSHIFT`, or `MOUSE4`. Spellings such as `Page Up` and `ins` are accepted, and saving stores the canonical name. An unknown key is an error. A `default` from an older template is ignored in favor of `key`, and saving removes it. |
| `mode` | keybind | `hold` (the default) is on while the key is down, `toggle` switches with each press, and `always` is always on. |
| `bind` | checkbox, slider, int_slider, keybind, combo, tabs, multi_select, color_picker, status, button | The widget's name in the generated `State`. Without one it is named after its id: `w_fire`, or `w_aim_2d_key` for `aim-key`. |
| `action` | button | `close` hides the menu, `reset` restores every default, `save` writes the settings file, and `load` reads it back. |

```json
{
  "id": "keys",
  "name": "Keys",
  "widgets": [
    {"id": "aim-key", "kind": "keybind", "label": "Aim key", "x": 24, "y": 24, "w": 220, "h": 32, "key": "MOUSE4", "mode": "hold", "bind": "aim_key"},
    {"id": "esp-key", "kind": "keybind", "label": "ESP key", "x": 24, "y": 64, "w": 220, "h": 32, "key": "F2", "mode": "toggle", "bind": "esp_key"},
    {"id": "refresh", "kind": "button", "label": "Refresh", "x": 24, "y": 104, "w": 120, "h": 32, "bind": "refresh"},
    {"id": "save", "kind": "button", "label": "Save", "x": 24, "y": 144, "w": 120, "h": 32, "action": "save", "bind": "save_settings"}
  ]
}
```

The cheat reads them by those names. A button's `consume_<name>()` is true once for each click, whether or not it has an action:

```cpp
static void on_frame(makingrest_overlay::State& state) {
    if (state.aim_key.is_active()) { /* the key is held */ }
    if (state.esp_key.is_active()) { /* switched on */ }
    if (state.consume_refresh()) { /* once for each click */ }
}
```

Bind names must be different from each other and are 1 to 64 lowercase letters, digits, or single `_`, starting with a letter and not ending with `_`. These mistakes stop a template from being saved or built:

| Template has | Error |
| --- | --- |
| two widgets with `"bind": "aim"` | ``duplicate bind name `aim` `` |
| `"bind": "class"`, `"near"`, or `"fire_pressed"` | ``bind name `class` is reserved in the generated C++`` |
| `"bind": "Aim Key"` on `aim` | ``bind name of `aim` must be 1 to 64 lowercase letters, digits or single '_', starting with a letter`` |
| `"key": "F99"` on `aim` | ``keybind `aim` key `F99` is not a known key, such as F1, INSERT or MOUSE4`` |
| `"action": "save"` on the checkbox `on` | ``checkbox `on` does not use an action`` |

Saved settings go to `<template id>-settings.ini` beside the cheat's EXE or DLL. They hold the values of checkboxes, sliders, combos, multi-selects, colours, and keybind keys by the widget's id, but not whether a toggle is on, which page is open, or the text of a status. Nothing is loaded at startup unless the cheat calls `makingrest_menu::load()` before `makingrest_overlay::run`. `makingrest_menu::save(path)` and `load(path)` use another file, and `makingrest_menu::reset()` restores the defaults.

### Installing on Windows

Run `MakingRest_<version>_x64-setup.exe`. It installs for the current user only, with no admin prompt, to `%LOCALAPPDATA%\MakingRest`. That is also the state folder, and the installer only adds its own files next to your run data. The app is `makingrest-app.exe`. The `makingrest` CLI and the helper go in `bin`, and that `bin` folder is added to your user PATH, so `makingrest` works in any new terminal. You get a Start menu shortcut, and the last page offers a desktop shortcut. Uninstall from Settings, Apps. The uninstaller removes the program files, the shortcuts, the uninstall entry, and the PATH entry. Runs, `goals.db`, `memory.db`, and `config.toml` are kept. The box to delete app data only clears the window's WebView cache.

If the app says a key is not set right after you set one, it was started before the change. Close it and open it again so it picks up the new environment.

The installer is not code signed, so SmartScreen may warn the first time. Choose More info, then Run anyway.

### Building the installer

```powershell
pwsh scripts/build-installer.ps1
```

This needs Rust, Node 20 or newer, WebView2 (already on Windows 11), Lazarus/FPC 2.2.6 (`lazbuild.exe`), and the Visual Studio 2022 x64 C++ and Windows kernel-mode driver toolsets. It builds the CLI, helper, workbench, agent, and pinned Cheat Engine fork in release, stages and hashes every payload file, then has Tauri wrap everything in an NSIS installer. Both installers land in `target\installer-output`. CI installs the pinned Lazarus toolchain, builds the same installers, runs the front-end tests and live staged Ghidra/dnSpy tests, and keeps both installers in the `makingrest-windows-installer` artifact. To sign later, set `MAKINGREST_SIGN_COMMAND` to a signing command with `%1` for the file, and the script passes it to Tauri.

### Working on the app

```powershell
cd crates/makingrest-app/ui
npm install
npx tauri dev
```

`tauri dev` serves the front end with hot reload and runs the app in debug, which finds the CLI next to it in `target\debug`. Build the CLI first with `cargo build -p makingrest-cli`.

## Choosing a monitor

With more than one monitor, a run can be limited to one of them. The choice is `primary` (the default), `all`, a monitor index as `makingrest monitors` lists them (counting from 0), or a stable monitor id, which is the monitor's device path on Windows and stays the same across restarts. If a saved id is not connected any more, the primary monitor is used and a note says so.

```
makingrest run --goal "..." --full-screen --allow-control --monitor primary
makingrest run --goal "..." --full-screen --allow-control --monitor 1
makingrest run --goal "..." --full-screen --allow-control --monitor "\\?\DISPLAY#GSM5B09#5&..."
```

The default lives in `[run] monitor` in `config.toml`. In the app, Settings, Defaults has a Monitor picker and an Identify button, and More options on the New run screen overrides it for one run.

What the choice changes:

* **Screenshots.** A screenshot of the desktop, and a visual check that looks at the desktop, show only the chosen monitor. A screenshot of an approved window that reaches onto another monitor is cut to the chosen one. A window wholly on another monitor is refused.
* **Coordinates.** The model gives points in the pixels of its last screenshot, which starts at the top left of the chosen monitor. The runtime adds the monitor's position on the virtual desktop, which can be negative when the monitor is left of or above the primary, and undoes any shrinking of the image. All of these are physical pixels, so different scaling on different monitors does not change them.
* **Input.** The guard refuses a click, scroll, or drag that lands outside the chosen monitor, and refuses typing when the window with keyboard focus is wholly on another monitor. The refusal is reported to the model and logged.

`makingrest capture --monitor <index>` still captures one monitor by index without changing any run.

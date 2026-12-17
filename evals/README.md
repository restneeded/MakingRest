The eval suite: a fixed set of small goals run before every release.

Each folder is one case:

* `eval.json`: the `goal`, the `checks` that decide whether it was met, `max_steps`, `max_time`, and `about`, a line saying what the case tests.
* `project/`: the files the run starts from.
* `solution/`: files that meet the goal when laid over `project/`.

The cases need `git` and `python` (3.9 or later) on the PATH.

Check the cases themselves, without a model. Every check must fail on the project, and pass once the solution is laid over it. `cargo test` does this too:

```
makingrest eval --validate
```

Run them with a model:

```
makingrest eval --model openrouter:nvidia/nemotron-3-ultra-550b-a55b:free --executor openrouter:nvidia/nemotron-3.5-lightning:free
```

Each case runs in a new git repository as its own `makingrest run`, with a new state folder for the whole eval, so memory from your own runs does not help. After each run, the eval runs the checks again itself instead of trusting the run. It prints one line per case, then writes `report.json` and `report.md`. Each case's line and report entry include the replies, tokens, cost and time it took, and the most memory it held: the run's process plus any executor processes it started, sampled while it went. Programs the run started, such as tests, do not count.

The gate passes when at least `--min-pass` of the cases pass (0.8 by default). With `--baseline <earlier report.json>`, it also fails when a case that passed in the baseline fails now. The exit code is 0 when the gate passes, so a release script can stop on it.

A new case should be small, run in a few minutes, and test one thing the agent must do well. Run `--validate` before adding it.

`re-toolpack/` is different: an offline eval of the reverse engineering tools with no model and no `eval.json`, so `makingrest eval` skips it. `cargo test` runs it; see its README.

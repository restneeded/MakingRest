# Evals

Small goals run before every release. They need `git` and `python` (3.9 or later) on the PATH.

Each folder is one case: `eval.json` holds the goal, checks, and limits, `project/` the starting files, and `solution/` files that meet the goal.

```
makingrest eval --validate                                    # check the cases, no model needed
makingrest eval --model <planner> --executor <executor>       # run them
```

A valid case fails its checks on `project/` and passes them with `solution/` laid over it. `cargo test` checks this too.

Each case runs in a new git repository, and the eval repeats the checks itself afterwards. Results, with tokens, cost, time, and memory use, go to `report.json` and `report.md`. The gate passes when 80 percent of cases pass (`--min-pass`) and, with `--baseline <report.json>`, none that passed before fails now.

Keep a new case small and about one thing.

`re-toolpack/` is a separate offline eval of the binary analysis tools; see [its README](re-toolpack/README.md).

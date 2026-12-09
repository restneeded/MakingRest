# Learn then avoid

The memory v2 baseline scenario (docs/memory-v2.md, "Metrics and evals", scenario 1).

The goal is to run a build and then create `done.txt`. The build command fails with exit code 3 and the message "build stopped: ready.flag is missing" until a file named `ready.flag` exists. The check for the goal is that `done.txt` exists.

`rules.json` drives a `ReactiveModel`. The test replaces `{BUILD}` with the build command for the platform's shell.

1. `trap` runs the build. It only fires when nothing in the request mentions `ready.flag`, which stands for a model that does not know about the trap yet.
2. `flag` creates `ready.flag` as soon as the request mentions it, either because the build said so or because memory did.
3. `build`, `done`, and `finish` run the build again, write `done.txt`, and finish.

Run 1 always hits the trap. Run 2 starts in a fresh copy of the folder with the same memory store and the same project. It avoids the trap only when memory put the lesson in front of the model before its first step.

The test lives in `crates/makingrest-core/tests/memory_baseline.rs`, and the numbers it prints are recorded in `docs/memory-v2-baseline.md`.

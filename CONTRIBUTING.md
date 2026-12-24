# Contributing to MakingRest

Thanks for helping. This is a small project, so the rules are short.

## Setup

1. Install a stable Rust toolchain. On Windows, also install the Visual Studio C++ build tools.
2. Run `cargo fmt --all`, `cargo clippy --workspace --all-targets` and `cargo test --workspace` before you push.

## Sign your commits (DCO)

Every commit must carry a Developer Certificate of Origin sign off. It says you wrote the change or have the right to submit it under the project license. Read the certificate at https://developercertificate.org.

Add the sign off with `git commit -s`. That appends a line like this:

```
Signed-off-by: Your Name <you@example.com>
```

Use your real name and an email you control.

## Commit messages

Write a short summary line, then a blank line, then details if they help.

## Pull requests

Keep changes focused, add tests for new behavior, and describe what you changed and why. CI builds and tests on Windows and Linux, so check both when your change touches platform code.

## Releases

Before a release, run the eval suite with the models you test with, and compare it with the last release's report:

```
makingrest eval --model <planner> --executor <executor> --baseline <last report.json>
```

It exits with an error when fewer than 80 percent of the cases pass, or when a case that passed last time fails now. [evals/README.md](evals/README.md) explains the cases and how to add one.

CI has to pass too: formatting, Clippy, the workspace and front end tests, both installers, and the live menu, Ghidra, and dnSpy checks. By hand, check that the version is the same everywhere it appears and that the README screenshots match the app.

## License

By contributing you agree that your work is licensed under the Apache License 2.0.

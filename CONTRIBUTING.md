# Contributing to MakingRest

Thanks for helping. This is a small project, so the rules are short.

## Setup

1. Install a stable Rust toolchain. On Windows, also install the Visual Studio C++ build tools.
2. Run `cargo fmt --all`, `cargo clippy --workspace --all-targets` and `cargo test --workspace` before you push.

## Commit messages

Use a short [Conventional Commits](https://www.conventionalcommits.org) summary, with a scope if it helps:

```
type: summary
type(scope): summary
```

* Types: `feat`, `fix`, `docs`, `refactor`, `perf`, `test`, `build`, `ci`, `chore`, and `release`.
* Write the summary as an instruction, in lowercase with no period: `fix: reject stale snapshots`. Aim for 50 characters and stay under 72.
* Make one logical change per commit. Add a body after a blank line only when the reason is not obvious from the change.
* No emoji, no AI attribution, and no trailers such as `Signed-off-by` or `Co-authored-by`.

To see these rules in your editor, turn on the template for this clone:

```
git config --local commit.template .gitmessage
```

This applies to new commits. Published history keeps its older messages and is not rewritten.

## Pull requests

Keep changes focused, add tests for new behavior, and describe what you changed and why. CI builds and tests on Windows and Linux, so check both when your change touches platform code.

## UI and writing style

* Warm grey and nearly monochrome, with no accent color. Use the CSS variables in `crates/makingrest-app/ui/src/style.css`, and `--err` only for real errors.
* Instrument Serif for headings and Manrope for everything else. MakingRest is a typographic mark, so do not add a pictorial logo.
* Short labels, essential actions first, advanced setup collapsed. No feature tours, stat cards, or instructions under ordinary controls.
* Write plainly: say what a thing does and does not do. No dashes as punctuation.

## Releases

Before a release, run the eval suite with the models you test with, and compare it with the last release's report:

```
makingrest eval --model <planner> --executor <executor> --baseline <last report.json>
```

It exits with an error when fewer than 80 percent of the cases pass, or when a case that passed last time fails now. [evals/README.md](evals/README.md) explains the cases and how to add one.

CI has to pass too: formatting, Clippy, the workspace and front end tests, both installers, and the live menu, Ghidra, and dnSpy checks. By hand, check that the version is the same everywhere it appears and that the README screenshots match the app.

## License

By contributing you agree that your work is licensed under the Apache License 2.0. You also certify the [Developer Certificate of Origin](https://developercertificate.org): you wrote the change, or have the right to submit it under that license. No sign off line is needed.

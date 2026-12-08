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

## License

By contributing you agree that your work is licensed under the Apache License 2.0.

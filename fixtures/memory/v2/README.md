# Schema v2 store

A small memory store written by the store code at commit 44503b0, before any memory v2 work, for the migration test in `crates/makingrest-memory/tests/migration_v3.rs` (docs/memory-v2.md, "Migration from the current store").

1. `memory.db` is the store. It has 11 records under `project:app`, `project:other`, and `global`, covering every v1 kind and status: a failure with a linked fix, a lesson confirmed twice, a lesson contradicted until it retired, a superseded lesson and the one that replaced it, a record retired by hand, and feedback counts on three records.
2. `expected.json` is what the old code read back from it: each record's kind, scope, status, confidence, counts, history length, evidence, and links, plus the ids returned by nine fixed searches and the time those searches ran.
3. `generator.rs.txt` is the program that wrote both files. It was run as an example of the memory crate in a worktree at 44503b0 and is kept here as a record of how the fixture was made. It is not compiled.

The test copies `memory.db` to a temp folder, opens it with the current code, and checks that the migration kept ids, history, and feedback, wrote `memory.db.bak-v2`, and that the same searches give the same ids.

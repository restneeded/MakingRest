Offline eval of the direct binary analysis toolpack (`crates/makingrest-re`). It is not a
model case: there is no `eval.json`, so `makingrest eval` skips it, and it costs nothing
to run.

```
cargo test -p makingrest-re --test re_eval -- --nocapture
```

It checks six things against the limits in `expect.json` and prints the numbers:

* Schema size: the bytes of the fourteen tool definitions the model sees, the same
  for .NET and native profiles, with no stale vendor wording.
* Routing: how fast the first and warm tool calls run through an in-process fake
  `Analysis` engine, how many engine calls each model call costs, and how many model
  calls a crash diagnosis takes.
* Composition: a search and the decompilation of the five procedures it found, as six model
  calls and as one `re_analysis_compose` with `foreach`. Both must give the same results from
  the same engine calls, with no procedure read twice.
* Crash extraction: exception, faulting and blamed module, RVA, nearest export, and
  signature from the two dumps in `dumps/`, mapped onto `bin/game.dll`.
* Stored queries: page bytes and time for a plain, top, distinct, and group query over
  one large synthetic result, for a join of it to another as large, and for diffs of it
  with a later version of itself. The times include reading and parsing them.
* Evidence persistence: three runs sharing one memory database. The second sees the first
  run's diagnosis and layouts; the third sees the crash counted three times.

`dumps/*.dmp` and `bin/game.dll` are synthetic, made by the generators in
`crates/makingrest-re/src/crash.rs` and `src/probe.rs`. A unit test checks they still
match; after changing a generator, rewrite them with:

```
MAKINGREST_WRITE_FIXTURES=1 cargo test -p makingrest-re eval_fixtures
```

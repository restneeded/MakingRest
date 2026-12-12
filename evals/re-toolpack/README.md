Offline eval of the reverse engineering toolpack (`crates/makingrest-re`). It is not a
model case: there is no `eval.json`, so `makingrest eval` skips it, and it costs nothing
to run.

```
cargo test -p makingrest-re --test re_eval -- --nocapture
```

It checks four things against the limits in `expect.json` and prints the numbers:

* Schema size: the bytes of the ten tool definitions the model sees, against the full REA
  tool list (over 3 MB, emulated) and one family's one-line listing.
* Routing: the first call (tool list, opening the target, the call) and warm calls through
  the stdio MCP client, how many server requests each warm call costs, and how many model
  calls a crash diagnosis takes.
* Crash extraction: exception, faulting and blamed module, RVA, nearest export, and
  signature from the two dumps in `dumps/`, mapped onto `bin/game.dll`.
* Evidence persistence: three runs sharing one memory database. The second sees the first
  run's diagnosis and layouts; the third sees the crash counted three times.

`dumps/*.dmp` and `bin/game.dll` are synthetic, made by the generators in
`crates/makingrest-re/src/crash.rs` and `src/probe.rs`. A unit test checks they still
match; after changing a generator, rewrite them with:

```
MAKINGREST_WRITE_FIXTURES=1 cargo test -p makingrest-re eval_fixtures
```

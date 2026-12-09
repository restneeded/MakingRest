# Self admission corpus

Labeled sentences for the self admission detector (docs/memory-v2.md, "Metrics and evals", item 4). Each item has the model's text, whether the step before had a failing result, and whether a person reading it would call it the model admitting its own mistake.

There are 32 real admissions in varied phrasing and 32 near misses: quoting someone else, hypotheticals, questions, "wrong" inside code or error messages, and sentences that use the same words about something other than the model's own work. The corpus was written before the detector was run on it, and is not edited to make the detector pass. Some near misses are expected to fool it.

The test in `crates/makingrest-memory/tests/admission_corpus.rs` requires recall of 0.8 or more and precision of 0.9 or more, and prints the misses.

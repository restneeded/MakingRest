//! What kind of error a toolpack error is.
//!
//! The toolpack gives its errors as text alone, so the code, the advice, and whether to try
//! again are read from that text, in one place for single calls and composed steps.

/// The kind of an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Failure {
    /// Stable and machine readable, such as `NotFound`.
    pub code: &'static str,
    pub fix: &'static str,
    /// Whether making the same call again, unchanged, is safe and may work.
    pub retryable: bool,
}

/// Reads the kind of an error from its text. A text none of these know is an
/// `AnalysisFailed`, which is never retryable.
pub fn classify(message: &str) -> Failure {
    let has = |marks: &[&str]| marks.iter().any(|mark| message.contains(mark));
    // These come first: they quote arguments and keys, which may hold any of the other marks.
    let (code, fix, retryable) = if message.starts_with("malformed step ")
        || message.starts_with("malformed compose")
    {
        (
            "InvalidArgument",
            "correct the step the message names, then call again; re_analysis_schema gives each operation's arguments",
            false,
        )
    } else if message.starts_with("malformed case ")
        || message.starts_with("malformed job ")
        || message.starts_with("malformed diff ")
    {
        (
            "InvalidArgument",
            "correct the argument the message names, then call again",
            false,
        )
    } else if message.starts_with("unknown job ") {
        (
            "NotFound",
            "use the job_id re_analysis_start gave; re_analysis_case shows a case's unfinished job",
            false,
        )
    } else if message.starts_with("busy job") {
        (
            "JobBusy",
            "wait for the call that runs it; if that was killed, collect works half a minute later",
            true,
        )
    } else if message.starts_with("corrupt job checkpoint") {
        (
            "CorruptCheckpoint",
            "start a new job with the same steps; stored results stay readable by handle",
            false,
        )
    } else if message.starts_with("changed job target") {
        (
            "TargetChanged",
            "put the original file back and collect again, or start a new job for the new file",
            false,
        )
    } else if message.starts_with("stale case revision") {
        (
            "StaleRevision",
            "call re_analysis_case with action `show`, then make the changes that still apply with the revision it gives",
            false,
        )
    } else if message.starts_with("unknown case evidence ") {
        (
            "NotFound",
            "link a handle or evidence id that re_evidence lists for the path of the case's binary",
            false,
        )
    } else if message.starts_with("unknown case ") {
        (
            "NotFound",
            "re_analysis_case lists the cases of a binary with action `list`, and the items of one with `show`",
            false,
        )
    } else if message.starts_with("reference ") {
        (
            "BadReference",
            "correct the path; the record has the output of each step that succeeded",
            false,
        )
    } else if message.starts_with("foreach takes at most ") {
        (
            "TooManyItems",
            "give the earlier step a lower `limit`, or page or filter its handle with re_evidence_query and run foreach over `rows`",
            false,
        )
    } else if message.starts_with("join found a duplicate right key") {
        (
            "DuplicateKey",
            "set `many` to true in `join` to get every match, or join on a key that is unique",
            false,
        )
    } else if message.starts_with("join is too large") {
        (
            "JoinTooLarge",
            "filter the left rows with `where`, join a saved, filtered right result, or select fewer fields",
            false,
        )
    } else if message.starts_with("diff found a duplicate ") {
        (
            "DuplicateKey",
            "compare on a key that is unique on both sides, or save a filtered side without the repeats and compare that",
            false,
        )
    } else if message.starts_with("diff is too large") {
        (
            "DiffTooLarge",
            "name fewer fields in `compare` and `select`, or save a filtered query of each side and compare those",
            false,
        )
    } else if message.starts_with("binary diff wrong binary") {
        (
            "WrongBinary",
            "give two builds of the same program, format, and architecture, with the hashes re_probe shows for them",
            false,
        )
    } else if message.starts_with("binary diff corrupt target") {
        (
            "CorruptTarget",
            "get a complete copy of the file; re_probe shows its size and hash",
            false,
        )
    } else if message.starts_with("binary diff unsupported target") {
        (
            "UnsupportedTarget",
            "re_binary_diff compares native PE, ELF, and Mach-O files; see what each file is with re_probe",
            false,
        )
    } else if message.starts_with("binary diff ambiguous function") {
        (
            "Ambiguous",
            "view `unmatched` lists the candidates of both builds; read them with re_decompile",
            false,
        )
    } else if message.starts_with("binary diff found no ") {
        (
            "NotFound",
            "find it with re_search kind `procedures` on that build, or set `side`; read an added or removed function with re_decompile",
            false,
        )
    } else if has(&["was cancelled"]) {
        (
            "Cancelled",
            "make no more calls; if the run goes on, make this one again",
            false,
        )
    } else if has(&["timed out", "did not finish in"]) {
        ("Timeout", "try again, or ask for a narrower view", true)
    } else if has(&["is locked"]) {
        (
            "StoreBusy",
            "another process holds the evidence store; try again in a moment",
            true,
        )
    } else if has(&[
        "is not available in the payload",
        "was not found in the payload",
        "console was not found",
        "could not start ",
        "could not run ",
    ]) {
        (
            "AnalyzerUnavailable",
            "go on with what needs no such program: re_inspect, re_search with kind `strings` or `bytes`, and re_decompile with view `assembly`; reinstalling MakingRest restores it",
            false,
        )
    } else if has(&["no evidence store is configured"]) {
        (
            "StoreUnavailable",
            "write the findings in your report instead",
            false,
        )
    } else if has(&["(os error 2)", "(os error 3)"]) {
        (
            "NotFound",
            "check the path; relative ones start in the working directory",
            false,
        )
    } else if cfg!(windows) && has(&["(os error 32)", "(os error 33)"]) {
        (
            "FileBusy",
            "another program has the file open; try again once it lets go",
            true,
        )
    } else if has(&["(os error 5)", "(os error 13)"]) {
        (
            "AccessDenied",
            "copy the file to a place that can be read, and use the copy",
            false,
        )
    } else if message.starts_with("missing ")
        || message.starts_with("malformed ")
        || message.starts_with("unknown view ")
        || message.starts_with("unknown search kind ")
        || message.starts_with("unknown trace mode ")
        || message.starts_with("unknown direction ")
        || has(&[
            "needs `",
            "give dump, or module and rva",
            "is not a hex address",
            "is not a hex byte",
            "empty signature",
            "matches more than one",
        ])
    {
        (
            "InvalidArgument",
            "correct the argument the message names, then call again",
            false,
        )
    } else if message.starts_with("stored result ") {
        (
            "UnsupportedSource",
            "read it by line or with `grep` through re_evidence",
            false,
        )
    } else if has(&[
        "no MZ header",
        "no PE signature",
        "unknown optional header magic",
        "read past the end",
        "is not a readable",
        "is not a .NET assembly",
        "supports x86/x64 PE files",
    ]) {
        (
            "UnsupportedTarget",
            "see what the file is with re_probe, then use a view that fits it",
            false,
        )
    } else if has(&[
        "no function or export named",
        "no .NET method",
        "no stored result",
        "no stored evidence",
        "is unmapped",
        "outside the analysed range",
        "no faulting module",
    ]) {
        (
            "NotFound",
            "follow what the message says, or look for it with re_search",
            false,
        )
    } else {
        (
            "AnalysisFailed",
            "check with re_probe that this is the right file, or use another view",
            false,
        )
    };
    Failure {
        code,
        fix,
        retryable,
    }
}

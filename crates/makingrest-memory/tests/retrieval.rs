//! Memory v2 phase 4: retrieval scoring, the compact line format, the project card, the
//! golden corpus, and the budget property tests. See "Retrieval and the injection
//! budget" and "Metrics and evals" in docs/memory-v2.md.

use makingrest_memory::{
    BRIEFING_HEADER, Briefing, CARD_HEADER, CARD_SECTIONS, CARD_TOKENS, Confidence, FixOutcome,
    ManualClock, Origin, PlatformTag, Query, RecordBody, RecordId, RecordKind, RecordMeta,
    RetrievalTuning, RunBudget, SCORE_FLOOR, Scope, Source, SqliteStore, Topic, estimate_tokens,
    render_compact_line, render_limited, run_cap,
};
use std::sync::Arc;

const DAY: i64 = 86_400_000;
const PROJECT: &str = "p1";

fn fresh() -> SqliteStore {
    SqliteStore::in_memory()
        .unwrap()
        .with_clock(Arc::new(ManualClock::new(1_000 * DAY)))
}

fn project() -> Scope {
    Scope::Project(PROJECT.into())
}

/// A record body with the fields the tests care about.
fn body(scope: Scope, kind: RecordKind, trigger: &str, action: &str) -> RecordBody {
    RecordBody {
        kind,
        source: Source::Runtime,
        scope,
        platforms: vec![],
        fingerprint: None,
        context: trigger.into(),
        error: None,
        note: action.into(),
        attempted_fix: None,
        outcome: FixOutcome::Untried,
        evidence: vec![],
        linked: vec![],
        meta: RecordMeta::new(Origin::Note),
    }
}

fn add(store: &mut SqliteStore, body: RecordBody, confidence: f32) -> RecordId {
    store
        .record_with_confidence(body, Confidence::new(confidence))
        .unwrap()
}

fn query(text: &str) -> Query {
    Query {
        text: text.into(),
        scope: Some(project()),
        platform: Some(PlatformTag::current()),
        max_records: 5,
        max_tokens: 10_000,
        ..Query::default()
    }
}

fn ids(store: &SqliteStore, q: &Query) -> Vec<RecordId> {
    store
        .retrieve(q)
        .unwrap()
        .into_iter()
        .map(|s| s.record.id)
        .collect()
}

#[test]
fn the_compact_line_has_id_kind_confidence_trigger_and_action() {
    let mut store = fresh();
    let id = add(
        &mut store,
        body(
            project(),
            RecordKind::Lesson,
            "cargo test fails with LNK1181 on Windows",
            "run it from the vcvars shell",
        ),
        0.82,
    );
    let record = store.get(id).unwrap();
    assert_eq!(
        render_compact_line(&record),
        format!(
            "m{} lesson .82 when cargo test fails with LNK1181 on Windows, run it from the vcvars shell",
            id.0
        )
    );

    let mut fact = body(project(), RecordKind::Fact, "", "cargo test --workspace");
    fact.meta.slot = Some("cmd.test".into());
    let id = add(&mut store, fact, 0.9);
    let record = store.get(id).unwrap();
    assert_eq!(
        render_compact_line(&record),
        format!("m{} fact .9 cmd.test: cargo test --workspace", id.0)
    );

    // A doubtful record carries `?`, and a record that helped says how often.
    let id = add(
        &mut store,
        body(
            project(),
            RecordKind::Mistake,
            "",
            "the UI polls every 2 seconds",
        ),
        0.3,
    );
    store.note_feedback(id, true, true).unwrap();
    let line = render_compact_line(&store.get(id).unwrap());
    assert_eq!(
        line,
        format!(
            "m{} mistake .3? the UI polls every 2 seconds (helped 1)",
            id.0
        )
    );
    assert!(estimate_tokens(&line) <= 25);
}

#[test]
fn records_below_the_floor_are_not_returned_and_exact_matches_come_first() {
    let mut store = fresh();
    let relevant = add(
        &mut store,
        body(
            project(),
            RecordKind::Lesson,
            "webpack build fails with a sourcemap error",
            "turn off sourcemap minification in webpack",
        ),
        0.8,
    );
    // Shares one common word with the query and has low confidence.
    let weak = add(
        &mut store,
        body(
            project(),
            RecordKind::Lesson,
            "the build is slow",
            "use a faster disk",
        ),
        0.2,
    );
    let mut exact = body(project(), RecordKind::Failure, "deploy", "deploy failed");
    let fp = makingrest_memory::Fingerprint::from_normalized("fp-deploy".to_string());
    exact.fingerprint = Some(fp.clone());
    let exact = add(&mut store, exact, 0.3);

    let mut q = query("webpack sourcemap build error");
    q.fingerprint = Some(fp);
    let found = store.retrieve(&q).unwrap();
    let got: Vec<RecordId> = found.iter().map(|s| s.record.id).collect();
    assert_eq!(got[0], exact, "an exact fingerprint match comes first");
    assert!(got.contains(&relevant));
    assert!(!got.contains(&weak), "{found:?}");
    assert!(
        found
            .iter()
            .filter(|s| !s.exact)
            .all(|s| s.score >= SCORE_FLOOR)
    );
}

#[test]
fn near_duplicates_are_cut_by_the_diversity_rule() {
    let mut store = fresh();
    let a = add(
        &mut store,
        body(
            project(),
            RecordKind::Lesson,
            "pnpm install fails behind the proxy",
            "set the pnpm proxy setting first",
        ),
        0.8,
    );
    let b = add(
        &mut store,
        body(
            project(),
            RecordKind::Lesson,
            "pnpm install fails behind a proxy",
            "set the pnpm proxy setting first",
        ),
        0.7,
    );
    let got = ids(&store, &query("pnpm install proxy"));
    assert!(got.contains(&a));
    assert!(!got.contains(&b), "{got:?}");
}

#[test]
fn path_globs_and_topics_add_relevance_and_global_records_weigh_less() {
    let mut store = fresh();
    let mut ui = body(
        project(),
        RecordKind::Lesson,
        "editing the interface",
        "keep components small",
    );
    ui.meta.paths = vec!["ui/src/**".into()];
    let ui = add(&mut store, ui, 0.9);
    let mut q = query("unrelated words");
    assert!(ids(&store, &q).is_empty());
    q.paths = vec!["ui/src/app/main.ts".into()];
    q.topics = vec![Topic::Convention];
    // A path with no words in common counts half, 0.1 * 0.9, under the floor: the record
    // is probably about something else that happened in that file.
    assert!(ids(&store, &q).is_empty());
    // The first touch of a file asks for what is known about it, and gets the full 0.2.
    q.paths_alone = true;
    assert_eq!(ids(&store, &q), [ui]);

    let mut store = fresh();
    let local = add(
        &mut store,
        body(
            project(),
            RecordKind::Lesson,
            "gradle daemon hangs",
            "stop the gradle daemon",
        ),
        0.8,
    );
    let global = add(
        &mut store,
        body(
            Scope::Global,
            RecordKind::Lesson,
            "gradle daemon hangs",
            "stop the gradle daemon now",
        ),
        0.8,
    );
    let found = store.retrieve(&query("gradle daemon hangs")).unwrap();
    let score = |id| found.iter().find(|s| s.record.id == id).map(|s| s.score);
    // The diversity rule may drop the global copy; if it is there it ranks lower.
    assert_eq!(found[0].record.id, local);
    if let Some(g) = score(global) {
        assert!(g < score(local).unwrap());
    }
}

fn card_record(store: &mut SqliteStore, scope: Scope, topic: Topic, text: &str) -> RecordId {
    let mut b = body(scope, RecordKind::Fact, "", text);
    b.meta.topic = Some(topic);
    add(store, b, 0.7)
}

#[test]
fn the_card_keeps_quotas_puts_pinned_first_and_is_cached_until_inputs_change() {
    let mut store = fresh();
    let platform = PlatformTag::current();
    for i in 0..40 {
        card_record(
            &mut store,
            project(),
            Topic::Command,
            &format!("command number {i} runs the thing with several words of detail"),
        );
        card_record(
            &mut store,
            project(),
            Topic::Layout,
            &format!("folder {i} holds the module with several words of detail"),
        );
    }
    let pinned = card_record(&mut store, project(), Topic::Command, "the pinned command");
    store.set_pinned(pinned, true).unwrap();
    card_record(
        &mut store,
        Scope::Global,
        Topic::Preference,
        "answer in plain words",
    );
    // Failures and records with no topic never go on the card.
    add(
        &mut store,
        body(project(), RecordKind::Failure, "x", "a failure"),
        0.9,
    );

    let card = store.project_card(&project(), platform).unwrap();
    assert!(!card.cached);
    assert!(card.text.starts_with(CARD_HEADER));
    assert!(card.tokens <= CARD_TOKENS, "{}", card.tokens);
    assert!(!card.text.contains("a failure"));
    assert!(card.text.contains("answer in plain words"));
    let first_command = card
        .text
        .lines()
        .skip_while(|l| *l != "commands:")
        .nth(1)
        .unwrap();
    assert!(
        first_command.ends_with("the pinned command"),
        "{first_command}"
    );
    // Every section stays within its quota.
    for (section, lines) in sections(&card.text) {
        let quota = match section.as_str() {
            "commands:" => CARD_SECTIONS[0].1,
            "layout:" => CARD_SECTIONS[1].1,
            "conventions:" => CARD_SECTIONS[2].1,
            "gotchas and decisions:" => CARD_SECTIONS[3].1,
            "preferences:" => CARD_SECTIONS[4].1,
            other => panic!("unknown section {other}"),
        };
        let cost: usize = std::iter::once(section.as_str())
            .chain(lines.iter().map(String::as_str))
            .map(|l| estimate_tokens(&format!("\n{l}")))
            .sum();
        assert!(cost <= quota, "{section} costs {cost} over {quota}");
    }
    assert_eq!(
        card.rows.len(),
        card.text.lines().filter(|l| l.starts_with('m')).count()
    );

    // Same inputs: the cached text, byte for byte.
    let again = store.project_card(&project(), platform).unwrap();
    assert!(again.cached);
    assert_eq!(again.text, card.text);
    // A change to a record on the card rebuilds it.
    store.set_pinned(pinned, false).unwrap();
    let rebuilt = store.project_card(&project(), platform).unwrap();
    assert!(!rebuilt.cached);
}

/// The card's sections: heading, then its lines.
fn sections(text: &str) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for line in text.lines().skip(1) {
        if line.ends_with(':') && !line.starts_with('m') {
            out.push((line.to_string(), Vec::new()));
        } else if let Some(last) = out.last_mut() {
            last.1.push(line.to_string());
        }
    }
    out
}

/// A small deterministic generator, so the property tests need no extra crate.
struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

const WORDS: &[&str] = &[
    "cargo",
    "build",
    "test",
    "linker",
    "proxy",
    "cache",
    "schema",
    "docker",
    "deploy",
    "config",
    "timeout",
    "port",
    "socket",
    "certificate",
    "lockfile",
    "permission",
    "folder",
    "script",
    "server",
    "client",
    "token",
    "retry",
    "flag",
    "release",
];

fn sentence(rng: &mut XorShift, len: u64) -> String {
    (0..len)
        .map(|_| WORDS[rng.below(WORDS.len() as u64) as usize])
        .collect::<Vec<_>>()
        .join(" ")
}

fn random_store(rng: &mut XorShift, n: u64) -> SqliteStore {
    let mut store = fresh();
    let kinds = [
        RecordKind::Lesson,
        RecordKind::Fact,
        RecordKind::Failure,
        RecordKind::Mistake,
        RecordKind::Win,
    ];
    let topics = [
        Topic::Command,
        Topic::Layout,
        Topic::Convention,
        Topic::Gotcha,
        Topic::Decision,
        Topic::Preference,
    ];
    for _ in 0..n {
        let scope = if rng.below(4) == 0 {
            Scope::Global
        } else {
            project()
        };
        let kind = kinds[rng.below(kinds.len() as u64) as usize];
        let trigger_len = rng.below(30);
        let action_len = 2 + rng.below(60);
        let mut b = body(
            scope,
            kind,
            &sentence(rng, trigger_len),
            &sentence(rng, action_len),
        );
        if rng.below(2) == 0 {
            b.meta.topic = Some(topics[rng.below(topics.len() as u64) as usize]);
        }
        if kind == RecordKind::Failure && rng.below(2) == 0 {
            b.attempted_fix = Some(sentence(rng, 5));
            b.outcome = FixOutcome::Failed;
        }
        let confidence = 0.3 + (rng.below(70) as f32) / 100.0;
        let id = add(&mut store, b, confidence);
        if rng.below(10) == 0 {
            store.set_pinned(id, true).unwrap();
        }
    }
    store
}

/// Budget property tests (scenario 7): for random record sets, no injection exceeds its
/// budget or record limit, and ordinary records never take a run past its cap.
#[test]
fn no_injection_exceeds_its_budget_and_the_run_cap_holds() {
    let mut rng = XorShift(0x9E37_79B9_7F4A_7C15);
    for trial in 0..12 {
        let n = 40 + rng.below(80);
        let store = random_store(&mut rng, n);
        let platform = PlatformTag::current();

        let card = store.project_card(&project(), platform).unwrap();
        assert!(
            card.tokens <= CARD_TOKENS,
            "trial {trial}: card {}",
            card.tokens
        );

        let cap = 200 + rng.below(1_500) as usize;
        let mut budget = RunBudget::new(cap);
        let mut ordinary = 0;
        for _ in 0..30 {
            let len = 1 + rng.below(8);
            let mut q = query(&sentence(&mut rng, len));
            q.max_records = 1 + rng.below(10) as usize;
            q.max_tokens = 50 + rng.below(1_500) as usize;
            let briefing = store.briefing(&q).unwrap();
            let max_tokens = rng.below(700) as usize;
            let max_records = rng.below(8) as usize;
            let before = budget.used;
            let rendered = budget.render(&briefing, BRIEFING_HEADER, max_tokens, max_records);
            if rendered.is_empty() {
                assert_eq!(budget.used, before);
                continue;
            }
            assert!(
                rendered.tokens() <= max_tokens,
                "trial {trial}: {} over {max_tokens}",
                rendered.tokens()
            );
            assert!(rendered.rows.len() <= max_records);
            let essential = rendered.rows.iter().all(|(id, _)| {
                briefing.items.iter().any(|item| {
                    item.record.id == *id
                        && (item.exact || item.stance == makingrest_memory::Stance::ForbidsApproach)
                })
            });
            if !essential {
                ordinary += rendered.tokens();
            }
            // While nothing essential was shown, the whole run stays within its cap.
            if ordinary == budget.used {
                assert!(
                    budget.used <= cap,
                    "trial {trial}: {} over cap {cap}",
                    budget.used
                );
            }
        }
        // A query asking for a record budget is honored by retrieval itself.
        let q = Query {
            max_records: 3,
            max_tokens: 120,
            ..query("cargo build test")
        };
        let found = store.retrieve(&q).unwrap();
        assert!(found.len() <= 3);
        let cost: usize = found
            .iter()
            .map(|s| makingrest_memory::line_cost(&s.record))
            .sum();
        assert!(cost <= 120);
    }
}

#[test]
fn the_run_cap_is_the_lower_of_the_fixed_cap_and_the_window_share() {
    assert_eq!(run_cap(None), 12_000);
    assert_eq!(run_cap(Some(1_000_000)), 12_000);
    assert_eq!(run_cap(Some(100_000)), 5_000);
}

#[test]
fn after_the_cap_only_essential_lines_get_through() {
    let mut store = fresh();
    for i in 0..5 {
        add(
            &mut store,
            body(
                project(),
                RecordKind::Lesson,
                &format!("redis connection {i} refused"),
                "start the redis server first",
            ),
            0.8,
        );
    }
    let mut exact = body(project(), RecordKind::Failure, "redis", "redis refused");
    let fp = makingrest_memory::Fingerprint::from_normalized("fp-redis".to_string());
    exact.fingerprint = Some(fp.clone());
    add(&mut store, exact, 0.6);
    let mut q = query("redis connection refused");
    q.fingerprint = Some(fp);
    let briefing = store.briefing(&q).unwrap();
    assert!(briefing.items.len() >= 2);
    let mut budget = RunBudget::new(10);
    budget.used = 10;
    let rendered = budget.render(&briefing, BRIEFING_HEADER, 300, 5);
    assert_eq!(rendered.rows.len(), 1, "{}", rendered.text);
    assert!(rendered.text.contains("redis refused"));
    let empty = render_limited(&Briefing::default(), BRIEFING_HEADER, 300, 5, 300);
    assert!(empty.is_empty());
}

/// Subjects for the golden corpus: a distinctive word and a second word that only this
/// subject uses.
const KEYS: &[&str] = &[
    "vcvars",
    "openssl",
    "sqlite",
    "webpack",
    "vite",
    "pnpm",
    "dockerd",
    "kubectl",
    "terraform",
    "nginx",
    "redis",
    "postgres",
    "mysql",
    "protobuf",
    "grpc",
    "tauri",
    "electron",
    "wasm",
    "llvm",
    "clang",
    "gradle",
    "maven",
    "pytest",
    "jest",
    "eslint",
    "prettier",
    "rustfmt",
    "clippy",
    "bindgen",
    "cmake",
    "ninja",
    "msbuild",
    "nuget",
    "conda",
    "poetry",
    "pipenv",
    "virtualenv",
    "tsconfig",
    "babel",
    "rollup",
    "esbuild",
    "swc",
    "deno",
    "bun",
    "yarn",
    "lerna",
    "nx",
    "turbo",
    "storybook",
    "cypress",
    "playwright",
    "selenium",
    "puppeteer",
    "graphql",
    "prisma",
    "sequelize",
    "alembic",
    "flyway",
    "liquibase",
    "helm",
];
const SECONDS: &[&str] = &[
    "handshake",
    "checksum",
    "lockfile",
    "sandbox",
    "symlink",
    "codepage",
    "proxy",
    "tarball",
    "socket",
    "manifest",
    "keystore",
    "shim",
    "daemon",
    "quota",
    "mutex",
    "inode",
    "registry",
    "hostname",
    "locale",
    "timezone",
    "pagefile",
    "antivirus",
    "firewall",
    "certificate",
    "entitlement",
    "signature",
    "notarize",
    "sourcemap",
    "polyfill",
    "hydration",
    "treeshake",
    "chunking",
    "sharding",
    "replica",
    "vacuum",
    "migration",
    "seeding",
    "fixture",
    "snapshot",
    "golden",
    "flaky",
    "headless",
    "viewport",
    "screenshot",
    "resolver",
    "schema",
    "codegen",
    "pragma",
    "journal",
    "checkpoint",
    "rollback",
    "tombstone",
    "compaction",
    "backpressure",
    "heartbeat",
    "lease",
    "election",
    "quorum",
    "gossip",
    "watermark",
];
const GENERIC_TRIGGERS: &[&str] = &[
    "cargo test fails",
    "the build fails",
    "npm install fails",
    "tests time out",
    "the server will not start",
];
const GENERIC_ACTIONS: &[&str] = &[
    "run it again with verbose output",
    "clean the target folder first",
    "check the logs for the first error",
    "update the dependencies",
    "restart the terminal",
];
const GENERIC_TAILS: &[&str] = &[
    "on Windows",
    "in CI",
    "after a pull",
    "on a fresh clone",
    "at night",
];

/// Recall at 5 must reach this. From docs/memory-v2.md.
const RECALL_TARGET: f64 = 0.8;
/// Precision at 5, counted over what was returned since the floor can return fewer than
/// five. The spec leaves the number to the corpus; this is the target chosen for it.
const PRECISION_TARGET: f64 = 0.6;

/// Subjects no record is about, for the queries that should find little or nothing.
const UNKNOWN: &[&str] = &[
    "zeppelin", "quokka", "marimba", "fjord", "tundra", "origami", "lantern", "walrus", "saffron",
    "glacier", "pelican", "harpoon", "juniper", "kayak", "mosaic", "nebula", "oboe", "parsnip",
    "quill", "rhubarb",
];

/// The golden corpus: about 200 synthetic records with known relevant ids per query.
fn golden_store(tuning: RetrievalTuning) -> (SqliteStore, Vec<Vec<RecordId>>) {
    assert_eq!(KEYS.len(), 60);
    assert_eq!(SECONDS.len(), 60);
    let mut store = fresh().with_tuning(tuning);
    let mut relevant: Vec<Vec<RecordId>> = Vec::new();
    for (i, (key, second)) in KEYS.iter().zip(SECONDS).enumerate() {
        let mut ids = vec![add(
            &mut store,
            body(
                project(),
                RecordKind::Lesson,
                &format!("{key} {second} error during the build"),
                &format!("set the {key} {second} option before running it"),
            ),
            0.6,
        )];
        if i % 2 == 0 {
            ids.push(add(
                &mut store,
                body(
                    project(),
                    RecordKind::Fact,
                    &format!("{key} setup"),
                    &format!("{key} keeps its {second} settings in the project config"),
                ),
                0.7,
            ));
        }
        relevant.push(ids);
    }
    let mut distractors = 0;
    'outer: for tail in GENERIC_TAILS {
        for trigger in GENERIC_TRIGGERS {
            for action in GENERIC_ACTIONS {
                if distractors == 110 {
                    break 'outer;
                }
                add(
                    &mut store,
                    body(
                        project(),
                        RecordKind::Lesson,
                        &format!("{trigger} {tail}"),
                        action,
                    ),
                    0.6,
                );
                distractors += 1;
            }
        }
    }
    (store, relevant)
}

/// What the golden corpus measured for one tuning.
#[derive(Debug, Clone, Copy)]
struct Golden {
    records: usize,
    recall: f64,
    precision: f64,
    /// Mean records returned for a query about a subject no record is about, which
    /// shares one word with exactly one record. Every one of them is noise.
    noise: f64,
    /// Whether a fresh record at confidence 0.45 that matches its query in full is found.
    /// Most records start at 0.5 and lose a little to recency, so a floor that hides this
    /// one hides much of what memory knows.
    weak_found: bool,
    /// Whether a record at confidence 0.8 is found by its path glob alone, as the first
    /// touch of a path asks.
    path_found: bool,
}

fn golden(tuning: RetrievalTuning) -> Golden {
    let (mut store, relevant) = golden_store(tuning);
    let weak = add(
        &mut store,
        body(
            project(),
            RecordKind::Lesson,
            "quasar lockfile drift",
            "regenerate the quasar lockfile",
        ),
        0.45,
    );
    let mut by_path = body(
        project(),
        RecordKind::Lesson,
        "editing the interface",
        "keep components small",
    );
    by_path.meta.paths = vec!["ui/src/**".into()];
    let by_path = add(&mut store, by_path, 0.8);
    let records = store.all(false).unwrap().len() - 2;
    let (mut recall_sum, mut precision_sum, mut precision_n) = (0.0, 0.0, 0);
    for (i, (key, second)) in KEYS.iter().zip(SECONDS).enumerate() {
        // Odd queries name the subject as one identifier, to exercise the splitting.
        let subject = if i % 2 == 0 {
            format!("{key} {second}")
        } else {
            format!("{key}_{second}")
        };
        let text = format!("the {subject} step broke while the build fails and tests time out");
        let got = ids(&store, &query(&text));
        let wanted = &relevant[i];
        let hits = got.iter().filter(|id| wanted.contains(id)).count();
        recall_sum += hits as f64 / wanted.len() as f64;
        if !got.is_empty() {
            precision_sum += hits as f64 / got.len() as f64;
            precision_n += 1;
        }
    }
    let mut noise = 0;
    for (i, unknown) in UNKNOWN.iter().enumerate() {
        // One shared word: the second word of one subject.
        let text = format!("the {unknown} {} broke", SECONDS[i * 3]);
        noise += ids(&store, &query(&text)).len();
    }
    let weak_found = ids(&store, &query("quasar lockfile drift")).contains(&weak);
    let mut path_query = query("unrelated words");
    path_query.paths = vec!["ui/src/app/main.ts".into()];
    path_query.paths_alone = true;
    let path_found = ids(&store, &path_query).contains(&by_path);
    Golden {
        records,
        weak_found,
        path_found,
        recall: recall_sum / KEYS.len() as f64,
        precision: precision_sum / f64::from(precision_n.max(1)),
        noise: noise as f64 / UNKNOWN.len() as f64,
    }
}

/// The golden corpus: about 200 synthetic records and 60 queries with known relevant ids.
#[test]
fn the_golden_corpus_meets_recall_and_precision_targets() {
    let g = golden(RetrievalTuning::default());
    assert!((180..=220).contains(&g.records), "{} records", g.records);
    println!(
        "golden corpus: {} records, recall@5 {:.3}, precision@5 {:.3}, noise {:.2}",
        g.records, g.recall, g.precision, g.noise
    );
    assert!(g.recall >= RECALL_TARGET, "recall@5 {:.3}", g.recall);
    assert!(
        g.precision >= PRECISION_TARGET,
        "precision@5 {:.3}",
        g.precision
    );
    assert!(g.weak_found && g.path_found, "{g:?}");
}

/// The phase 7 tuning sweep: the floor and the diversity cut over the golden corpus. It
/// prints the table docs/memory-v2-results.md records, and checks that no other setting
/// that keeps recall at its target and still finds the weak record and the path only
/// record has better precision than the default.
#[test]
fn the_tuning_sweep_keeps_the_defaults_on_the_frontier() {
    let base = RetrievalTuning::default();
    let default = golden(base);
    assert!(default.weak_found && default.path_found);
    let yes = |b: bool| if b { "yes" } else { "no" };
    println!(
        "| floor | diversity | recall@5 | precision@5 | noise per query | weak record found | path only record found |"
    );
    println!("|---|---|---|---|---|---|---|");
    for floor in [0.10, 0.15, 0.20, 0.25, 0.30] {
        for diversity in [0.6, 0.7, 0.8] {
            let g = golden(RetrievalTuning {
                floor,
                diversity,
                ..base
            });
            println!(
                "| {floor:.2} | {diversity:.1} | {:.3} | {:.3} | {:.2} | {} | {} |",
                g.recall,
                g.precision,
                g.noise,
                yes(g.weak_found),
                yes(g.path_found)
            );
            if g.recall >= RECALL_TARGET && g.weak_found && g.path_found {
                assert!(
                    g.precision <= default.precision + 1e-9,
                    "floor {floor} diversity {diversity} beats the default: {g:?} vs {default:?}"
                );
            }
        }
    }
}

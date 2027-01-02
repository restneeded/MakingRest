//! The registry of imported artifacts, as adapters and the workbench use it.

use makingrest_bindb::registry::*;
use makingrest_bindb::{BinaryDb, BinaryRow};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};

const TABLES: [&str; 7] = [
    "registry_artifacts",
    "registry_dependencies",
    "registry_nodes",
    "registry_transforms",
    "registry_edges",
    "registry_diagnostics",
    "registry_validations",
];

const INVALID: &str = "RegistryArtifactInvalid";

fn some(text: &str) -> Option<String> {
    Some(text.into())
}

fn node(key: &str, class: &str) -> Node {
    Node {
        key: key.into(),
        class: class.into(),
        name: format!("name of {key}"),
        transforms: vec![],
        properties: BTreeMap::new(),
    }
}

fn properties(value: serde_json::Value) -> BTreeMap<String, serde_json::Value> {
    serde_json::from_value(value).unwrap()
}

fn edge(from: &str, kind: &str, to: &str, ordinal: u32) -> Edge {
    Edge {
        from: from.into(),
        kind: kind.into(),
        to: to.into(),
        ordinal,
    }
}

fn transform(name: &str, matrix: [f64; 12]) -> Transform {
    Transform {
        name: name.into(),
        space: Space::World,
        matrix,
    }
}

fn validation(check: Check, outcome: Outcome) -> Validation {
    Validation {
        check,
        outcome,
        tool: "checker".into(),
        tool_version: "2".into(),
        binary_sha256: None,
        evidence_sha256: None,
        detail: None,
        run_id: None,
        session_id: None,
        at: 0,
    }
}

fn diagnostic(number: usize) -> Diagnostic {
    Diagnostic {
        severity: Severity::Warning,
        code: "skipped".into(),
        message: format!("skipped {number}"),
        subject: some("node/9"),
    }
}

/// A root with the children b and a, in that order.
fn sample() -> ArtifactImport {
    ArtifactImport {
        identity: ArtifactIdentity {
            kind: "roblox_place".into(),
            game: "example-game".into(),
            module: some("game.exe"),
            binary_sha256: Some("a".repeat(64)),
            build: some("live/1.2.3"),
            asset: some("maps/one"),
        },
        source: ArtifactSource {
            tool: "file-format".into(),
            version: "1.0".into(),
            commit: some("780262a"),
            sha256: "c".repeat(64),
            name: "one.rbxl".into(),
            bytes: 4096,
        },
        adapter: Adapter {
            name: "roblox".into(),
            version: "1".into(),
        },
        context: ImportContext {
            imported_at: 1_700_000_000_000,
            run_id: some("run-1"),
            session_id: some("session-1"),
        },
        dependencies: vec![],
        nodes: vec![
            node("root", "Model"),
            Node {
                transforms: vec![transform("cframe", [1.0; 12])],
                properties: properties(json!({ "offset": 16, "confidence": 0.5 })),
                ..node("b", "Part")
            },
            node("a", "Part"),
        ],
        edges: vec![
            edge("root", "child", "b", 0),
            edge("root", "child", "a", 1),
            edge("a", "welded_to", "b", 0),
        ],
        diagnostics: vec![diagnostic(1)],
        validations: vec![validation(Check::AssetTopology, Outcome::Passed)],
    }
}

fn changed(change: impl FnOnce(&mut ArtifactImport)) -> ArtifactImport {
    let mut import = sample();
    change(&mut import);
    import
}

fn page(after: u64, limit: usize) -> Page {
    Page { after, limit }
}

fn counts(db: &BinaryDb) -> Vec<i64> {
    TABLES
        .iter()
        .map(|table| {
            db.conn()
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap()
        })
        .collect()
}

fn found(db: &BinaryDb, filter: ArtifactFilter) -> Vec<String> {
    let found = db.registry_status(&filter, Page::default()).unwrap();
    let ids = found.items.into_iter().map(|s| s.artifact.artifact_id);
    ids.collect()
}

#[test]
fn an_import_reads_back_as_it_was_given() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bin.db");
    let mut db = BinaryDb::open(&path).unwrap();
    let import = sample();
    let outcome = db.registry_import(&import).unwrap();
    assert!(outcome.created);
    drop(db);

    for db in [
        BinaryDb::open_read_only(&path).unwrap().unwrap(),
        BinaryDb::open(&path).unwrap(),
    ] {
        let id = &outcome.artifact_id;
        let detail = db.registry_artifact(id).unwrap().unwrap();
        let record = &detail.status.artifact;
        assert_eq!(&record.artifact_id, id);
        assert_eq!(record.graph_id, outcome.graph_id);
        assert_eq!(record.identity, import.identity);
        assert_eq!(record.source, import.source);
        assert_eq!(record.adapter, import.adapter);
        assert_eq!(record.context, import.context);
        assert_eq!(
            (
                record.node_count,
                record.edge_count,
                record.diagnostic_count
            ),
            (3, 3, 1)
        );
        assert_eq!(detail.diagnostics, import.diagnostics);
        assert_eq!(detail.dependencies, []);
        assert!(detail.status.holds(Check::AssetTopology));
        assert!(!detail.status.holds(Check::LiveRoot));

        let nodes = db
            .registry_nodes(id, &NodeFilter::default(), Page::default())
            .unwrap();
        let nodes: Vec<_> = nodes.items.into_iter().map(|n| n.node).collect();
        let [root, b, a] = &import.nodes[..] else {
            unreachable!()
        };
        assert_eq!(nodes, [a.clone(), b.clone(), root.clone()]);
        let edges = db
            .registry_edges(id, &EdgeFilter::default(), Page::default())
            .unwrap();
        let edges: Vec<_> = edges.items.into_iter().map(|e| e.edge).collect();
        assert_eq!(
            edges,
            [
                edge("a", "welded_to", "b", 0),
                edge("root", "child", "b", 0),
                edge("root", "child", "a", 1),
            ]
        );
    }
}

#[test]
fn the_same_import_is_stored_once_with_its_first_context() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let first = db.registry_import(&sample()).unwrap();
    let before = counts(&db);
    assert!(
        !found(
            &db,
            ArtifactFilter {
                run_id: some("run-1"),
                ..Default::default()
            }
        )
        .is_empty()
    );

    // The order of the graph, the context, and the validations are not what is imported.
    let again = changed(|i| {
        i.nodes.reverse();
        i.edges.reverse();
        i.context = ImportContext {
            imported_at: 5,
            run_id: some("run-2"),
            session_id: None,
        };
        i.validations = vec![validation(Check::ImportedCandidate, Outcome::Passed)];
    });
    let second = db.registry_import(&again).unwrap();
    assert!(!second.created);
    assert_eq!(second.artifact_id, first.artifact_id);
    assert_eq!(second.graph_id, first.graph_id);
    assert_eq!(counts(&db), before);
    let detail = db.registry_artifact(&first.artifact_id).unwrap().unwrap();
    assert_eq!(detail.status.artifact.context, sample().context);

    // Another DB gives the same ids.
    let mut other = BinaryDb::open_in_memory().unwrap();
    assert_eq!(other.registry_import(&sample()).unwrap(), first);
}

#[test]
fn every_part_of_an_artifact_changes_its_id() {
    type Change = fn(&mut ArtifactImport);
    let same_graph: &[Change] = &[
        |i| i.identity.kind = "model".into(),
        |i| i.identity.game = "other".into(),
        |i| i.identity.module = None,
        // The same text in another field is another identity.
        |i| (i.identity.build, i.identity.asset) = (some("maps/one"), some("live/1.2.3")),
        |i| i.identity.binary_sha256 = Some("b".repeat(64)),
        |i| i.identity.build = some("live/1.2.4"),
        |i| i.identity.build = None,
        |i| i.identity.asset = None,
        |i| i.source.tool = "other".into(),
        |i| i.source.version = "1.1".into(),
        |i| i.source.commit = None,
        |i| i.source.sha256 = "d".repeat(64),
        |i| i.source.name = "two.rbxl".into(),
        |i| i.source.bytes += 1,
        |i| i.adapter.name = "other".into(),
        |i| i.adapter.version = "2".into(),
        |i| i.diagnostics.clear(),
        |i| i.diagnostics[0].severity = Severity::Error,
        |i| i.diagnostics[0].subject = None,
    ];
    let other_graph: &[Change] = &[
        |i| i.nodes.push(node("c", "Part")),
        |i| i.nodes[0].class = "Folder".into(),
        |i| i.nodes[0].name.clear(),
        |i| i.nodes[1].transforms.clear(),
        |i| i.nodes[1].properties.clear(),
        |i| i.nodes[1].properties = properties(json!({ "offset": 17, "confidence": 0.5 })),
        |i| i.nodes[1].properties = properties(json!({ "offset": "16", "confidence": 0.5 })),
        |i| i.nodes[1].properties = properties(json!({ "offset": 16.0, "confidence": 0.5 })),
        |i| i.nodes[1].properties = properties(json!({ "size": 16, "confidence": 0.5 })),
        // The same properties on another node.
        |i| i.nodes[0].properties = std::mem::take(&mut i.nodes[1].properties),
        |i| i.nodes[1].transforms[0].space = Space::Unknown,
        |i| i.nodes[1].transforms[0].matrix[11] = 2.0,
        |i| i.edges[0].ordinal = 7,
        |i| i.edges[0].kind = "part".into(),
        |i| i.edges[0].to = "root".into(),
        |i| i.edges.clear(),
    ];
    let mut db = BinaryDb::open_in_memory().unwrap();
    let base = db.registry_import(&sample()).unwrap();
    let mut artifacts = HashSet::from([base.artifact_id.clone()]);
    let mut graphs = HashSet::from([base.graph_id.clone()]);
    for (at, change) in same_graph.iter().enumerate() {
        let outcome = db.registry_import(&changed(change)).unwrap();
        assert!(outcome.created, "{at}");
        assert_eq!(outcome.graph_id, base.graph_id, "{at}");
        assert!(artifacts.insert(outcome.artifact_id), "{at}");
    }
    for (at, change) in other_graph.iter().enumerate() {
        let outcome = db.registry_import(&changed(change)).unwrap();
        assert!(graphs.insert(outcome.graph_id), "{at}");
        assert!(artifacts.insert(outcome.artifact_id), "{at}");
    }
}

#[test]
fn dependencies_are_part_of_the_id_and_must_be_stored() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let base = db.registry_import(&sample()).unwrap().artifact_id;
    let depends = |role: &str, id: &str| Dependency {
        role: role.into(),
        artifact_id: id.into(),
    };
    let with = |list: Vec<Dependency>| changed(|i| i.dependencies = list);

    let before = counts(&db);
    let failure = db
        .registry_import(&with(vec![depends("schema", &"e".repeat(64))]))
        .unwrap_err();
    assert_eq!(failure.code, "RegistryDependencyMissing");
    for bad in [
        vec![depends("schema", "short")],
        vec![depends("", &base)],
        vec![depends("schema", &base), depends("schema", &base)],
        vec![depends("schema", &base); MAX_DEPENDENCIES + 1],
    ] {
        assert_eq!(db.registry_import(&with(bad)).unwrap_err().code, INVALID);
    }
    assert_eq!(counts(&db), before);

    let (a, b) = (depends("names", &base), depends("schema", &base));
    let two = db
        .registry_import(&with(vec![b.clone(), a.clone()]))
        .unwrap();
    let one = db.registry_import(&with(vec![a.clone()])).unwrap();
    let ids = HashSet::from([&base, &two.artifact_id, &one.artifact_id]);
    assert_eq!(ids.len(), 3);
    // Their order does not matter.
    let swapped = db.registry_import(&with(vec![a.clone(), b.clone()]));
    assert!(!swapped.unwrap().created);
    let detail = db.registry_artifact(&two.artifact_id).unwrap().unwrap();
    assert_eq!(detail.dependencies, [a, b]);
}

#[test]
fn stored_rows_cannot_be_changed_removed_replaced_or_added_to() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let base = db.registry_import(&sample()).unwrap().artifact_id;
    let dependent = changed(|i| {
        i.dependencies = vec![Dependency {
            role: "schema".into(),
            artifact_id: base.clone(),
        }];
    });
    db.registry_import(&dependent).unwrap();
    let before = counts(&db);
    assert!(before.iter().all(|count| *count > 0));
    for table in TABLES {
        let column = match table {
            "registry_artifacts" | "registry_validations" => "id",
            _ => "artifact",
        };
        for sql in [
            format!("UPDATE {table} SET {column} = {column}"),
            format!("DELETE FROM {table}"),
            format!("INSERT OR REPLACE INTO {table} SELECT * FROM {table}"),
        ] {
            let error = db.conn().execute(&sql, []).unwrap_err().to_string();
            assert!(
                error.contains("append-only") || error.contains("immutable"),
                "{sql}: {error}"
            );
        }
    }
    let late = "INSERT INTO registry_nodes VALUES (1, 99, 'late', 'Part', '', '{}')";
    assert!(db.conn().execute(late, []).is_err());
    let orphan = "INSERT INTO registry_nodes VALUES (99, 1, 'orphan', 'Part', '', '{}')";
    assert!(db.conn().execute(orphan, []).is_err());
    assert_eq!(counts(&db), before);
}

/// Arrays inside each other.
fn nested(depth: usize) -> serde_json::Value {
    (0..depth).fold(json!(1), |inner, _| json!([inner]))
}

/// Properties that take `bytes` as JSON.
fn sized(bytes: usize) -> BTreeMap<String, serde_json::Value> {
    let mut out = BTreeMap::new();
    let mut left = bytes - 1;
    // Each takes its text and 9 more bytes: {"000":"" and then ,"001":"" up to the last brace.
    while left > 0 {
        let take = if left > 1000 { 500 } else { left.min(509) };
        let text = "x".repeat(take - 9);
        out.insert(format!("{:03}", out.len()), json!(text));
        left -= take;
    }
    assert_eq!(serde_json::to_string(&out).unwrap().len(), bytes);
    out
}

#[test]
fn properties_read_back_as_they_were_given() {
    let given = properties(json!({
        "rva": u64::MAX,
        "offset": -8,
        "zero": -0.0,
        "third": 1.0 / 3.0,
        "tiny": 5e-324,
        "large": f64::MAX,
        "whole": 2.0,
        "odd": 0.1 + 0.2,
        "static": false,
        "type": "List<\"\u{e9}\u{0}\n\">",
        "params": [{ "type": "int", "name": "a" }, [], {}, ""],
        "deep": nested(MAX_PROPERTY_DEPTH),
    }));
    let import = changed(|i| {
        i.nodes[0].properties = given.clone();
        i.nodes[2].properties = sized(MAX_PROPERTY_BYTES);
    });
    let mut db = BinaryDb::open_in_memory().unwrap();
    let first = db.registry_import(&import).unwrap();
    let found = db.registry_nodes(&first.artifact_id, &NodeFilter::default(), Page::default());
    let nodes: Vec<_> = found.unwrap().items.into_iter().map(|n| n.node).collect();
    let [a, b, root] = &nodes[..] else {
        panic!("not three nodes")
    };
    assert_eq!(
        [root, b, a],
        [&import.nodes[0], &import.nodes[1], &import.nodes[2]]
    );
    for (name, value) in &given {
        let read = &root.properties[name];
        assert_eq!(read.to_string(), value.to_string(), "{name}");
        assert_eq!(
            read.as_f64().map(f64::to_bits),
            value.as_f64().map(f64::to_bits),
            "{name}"
        );
    }
    // What was read is the same artifact again.
    let again = ArtifactImport { nodes, ..import };
    assert!(!db.registry_import(&again).unwrap().created);
}

#[test]
fn the_properties_of_all_nodes_have_a_limit_together() {
    let full = sized(MAX_PROPERTY_BYTES);
    let mut import = changed(|i| {
        i.edges.clear();
        i.nodes = (0..MAX_ARTIFACT_PROPERTY_BYTES / MAX_PROPERTY_BYTES)
            .map(|n| Node {
                properties: full.clone(),
                ..node(&n.to_string(), "Part")
            })
            .collect();
    });
    let mut db = BinaryDb::open_in_memory().unwrap();
    // Every node is within its own limit, and one more small one is too much.
    import.nodes.push(Node {
        properties: properties(json!({ "offset": 1 })),
        ..node("more", "Part")
    });
    let failure = db.registry_import(&import).unwrap_err();
    assert_eq!(failure.code, INVALID);
    let limit = MAX_ARTIFACT_PROPERTY_BYTES.to_string();
    assert!(failure.message.contains(&limit), "{failure}");
    // The same failure whatever the order of the nodes.
    import.nodes.reverse();
    let reversed = db.registry_import(&import).unwrap_err();
    assert_eq!(reversed.to_string(), failure.to_string());
    assert_eq!(counts(&db), [0; 7]);

    // Exactly the limit is stored.
    import.nodes.remove(0);
    assert!(db.registry_import(&import).unwrap().created);
}

#[test]
fn the_order_of_properties_does_not_change_the_id() {
    let with =
        |text: &str| changed(|i| i.nodes[0].properties = serde_json::from_str(text).unwrap());
    let mut db = BinaryDb::open_in_memory().unwrap();
    let first = db
        .registry_import(&with(r#"{"b": {"y": 1, "x": [1, 2]}, "a": 2}"#))
        .unwrap();
    let second = db
        .registry_import(&with(r#"{"a":2,"b":{"x":[1,2],"y":1}}"#))
        .unwrap();
    assert!(!second.created);
    assert_eq!(second.artifact_id, first.artifact_id);
    let stored: String = db
        .conn()
        .query_row(
            "SELECT properties FROM registry_nodes WHERE node_key = 'root'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored, r#"{"a":2,"b":{"x":[1,2],"y":1}}"#);
    // The order in an array does matter.
    let other = db
        .registry_import(&with(r#"{"a":2,"b":{"x":[2,1],"y":1}}"#))
        .unwrap();
    assert_ne!(other.graph_id, first.graph_id);
}

#[test]
fn an_invalid_import_stores_nothing() {
    type Change = fn(&mut ArtifactImport);
    let changes: &[Change] = &[
        |i| i.edges.push(edge("a", "child", "missing", 0)),
        |i| i.edges.push(edge("missing", "child", "a", 0)),
        |i| i.edges.push(i.edges[0].clone()),
        |i| i.edges[0].kind.clear(),
        |i| i.nodes.push(node("a", "Other")),
        |i| i.nodes[0].key.clear(),
        |i| i.nodes[0].class = " ".into(),
        |i| i.nodes[0].name = "x".repeat(MAX_TEXT_BYTES + 1),
        |i| i.nodes[1].transforms[0].matrix[0] = f64::NAN,
        |i| i.nodes[1].transforms[0].matrix[5] = f64::INFINITY,
        |i| i.nodes[1].transforms[0].matrix[11] = f64::NEG_INFINITY,
        |i| i.nodes[1].transforms[0].name.clear(),
        |i| {
            let twice = i.nodes[1].transforms[0].clone();
            i.nodes[1].transforms.push(twice);
        },
        |i| {
            i.nodes[1].transforms = (0..=MAX_NODE_TRANSFORMS)
                .map(|n| transform(&n.to_string(), [0.0; 12]))
                .collect();
        },
        // `json!` makes a null of a number that is not finite.
        |i| i.nodes[1].properties = properties(json!({ "confidence": f64::NAN })),
        |i| i.nodes[1].properties = properties(json!({ "bounds": [0, { "max": f64::INFINITY }] })),
        |i| i.nodes[1].properties = properties(json!({ "": 1 })),
        |i| i.nodes[1].properties = properties(json!({ "a": { " ": 1 } })),
        |i| i.nodes[1].properties = properties(json!({ "x".repeat(MAX_TEXT_BYTES + 1): 1 })),
        |i| i.nodes[1].properties = properties(json!({ "a": ["x".repeat(MAX_TEXT_BYTES + 1)] })),
        |i| i.nodes[1].properties = properties(json!({ "a": nested(MAX_PROPERTY_DEPTH + 1) })),
        |i| i.nodes[1].properties = sized(MAX_PROPERTY_BYTES + 1),
        |i| i.nodes[1].properties = properties(json!({ "a": vec![0; MAX_PROPERTY_BYTES] })),
        |i| i.identity.kind.clear(),
        |i| i.identity.game.clear(),
        |i| i.identity.module = some(""),
        |i| i.identity.binary_sha256 = Some("A".repeat(64)),
        |i| {
            i.identity.build = None;
            i.identity.asset = None;
            i.identity.binary_sha256 = None;
        },
        |i| i.source.tool.clear(),
        |i| i.source.version.clear(),
        |i| i.source.sha256 = "c".into(),
        |i| i.source.name = "C:\\Users\\somebody\\one.rbxl".into(),
        |i| i.source.name = "/home/somebody/one.rbxl".into(),
        |i| i.source.bytes = u64::MAX,
        |i| i.adapter.version.clear(),
        |i| i.context.imported_at = u64::MAX,
        |i| i.diagnostics[0].message.clear(),
        |i| i.validations.clear(),
        |i| i.validations[0].outcome = Outcome::Pending,
        |i| i.validations[0].tool.clear(),
        // An import is offline, so it cannot have looked at a running game.
        |i| {
            let mut live = validation(Check::LiveRoot, Outcome::Passed);
            live.binary_sha256 = Some("a".repeat(64));
            i.validations.push(live);
        },
    ];
    let mut db = BinaryDb::open_in_memory().unwrap();
    for (at, change) in changes.iter().enumerate() {
        let failure = db.registry_import(&changed(change)).unwrap_err();
        assert_eq!(failure.code, INVALID, "{at}");
        assert!(!failure.to_string().contains("somebody"));
        assert_eq!(counts(&db), [0; 7], "{at}");
    }
}

#[test]
fn a_write_that_fails_halfway_is_rolled_back() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    // The artifact row is the last one, after the whole graph.
    for table in [
        "registry_edges",
        "registry_validations",
        "registry_artifacts",
    ] {
        db.conn()
            .execute_batch(&format!(
                "CREATE TRIGGER fail BEFORE INSERT ON {table}
                 BEGIN SELECT RAISE(ABORT, 'full'); END"
            ))
            .unwrap();
        let failure = db.registry_import(&sample()).unwrap_err();
        assert_eq!(failure.code, "DbError");
        assert_eq!(counts(&db), [0; 7], "{table}");
        db.conn().execute_batch("DROP TRIGGER fail").unwrap();
    }
    assert!(db.registry_import(&sample()).unwrap().created);
}

#[test]
fn a_transform_keeps_every_bit() {
    let matrix = [
        -0.0,
        0.1,
        f64::MIN_POSITIVE,
        f64::from_bits(1),
        f64::MAX,
        f64::MIN,
        1.0 / 3.0,
        -1e-300,
        0.0,
        f64::EPSILON,
        16_777_217.0,
        f64::from(0.1f32),
    ];
    let import = changed(|i| {
        i.nodes[0].transforms = vec![
            Transform {
                space: Space::Parent,
                ..transform("local", matrix)
            },
            transform("bind", [2.0; 12]),
        ];
    });
    let mut db = BinaryDb::open_in_memory().unwrap();
    let id = db.registry_import(&import).unwrap().artifact_id;
    let filter = NodeFilter {
        key: some("root"),
        ..Default::default()
    };
    let found = db.registry_nodes(&id, &filter, page(0, 1)).unwrap();
    let [bind, local] = &found.items[0].node.transforms[..] else {
        panic!("not two transforms")
    };
    assert_eq!(bind, &import.nodes[0].transforms[1]);
    assert_eq!((local.name.as_str(), local.space), ("local", Space::Parent));
    assert_eq!(local.matrix.map(f64::to_bits), matrix.map(f64::to_bits));
}

#[test]
fn the_limits_hold() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let most = changed(|i| i.diagnostics = (0..MAX_DIAGNOSTICS).map(diagnostic).collect());
    let id = db.registry_import(&most).unwrap().artifact_id;
    let detail = db.registry_artifact(&id).unwrap().unwrap();
    assert_eq!(detail.diagnostics, most.diagnostics);
    let before = counts(&db);

    for (import, limit) in [
        (
            changed(|i| i.diagnostics = (0..=MAX_DIAGNOSTICS).map(diagnostic).collect()),
            MAX_DIAGNOSTICS,
        ),
        (
            changed(|i| i.nodes = vec![node("a", "Part"); MAX_NODES + 1]),
            MAX_NODES,
        ),
        (
            changed(|i| i.edges = vec![edge("a", "c", "b", 0); MAX_EDGES + 1]),
            MAX_EDGES,
        ),
    ] {
        let failure = db.registry_import(&import).unwrap_err();
        assert_eq!(failure.code, INVALID);
        assert!(failure.message.contains(&limit.to_string()), "{failure}");
    }
    assert_eq!(counts(&db), before);

    for limit in [0, MAX_INSPECT + 1, usize::MAX] {
        let page = page(0, limit);
        let node = NodeFilter::default();
        let edge = EdgeFilter::default();
        assert!(
            db.registry_status(&ArtifactFilter::default(), page)
                .is_err()
        );
        assert!(db.registry_nodes(&id, &node, page).is_err());
        assert!(db.registry_edges(&id, &edge, page).is_err());
        assert!(db.registry_validations(&id, page).is_err());
    }
}

#[test]
fn pages_cover_a_graph_once() {
    let count = MAX_INSPECT * 2 + 1;
    let import = changed(|i| {
        i.nodes = (0..count)
            .map(|n| node(&format!("{n:04}"), ["Part", "Model"][n % 2]))
            .collect();
        i.edges = (1..count)
            .map(|n| edge("0000", "child", &format!("{n:04}"), n as u32))
            .collect();
    });
    let mut db = BinaryDb::open_in_memory().unwrap();
    let id = db.registry_import(&import).unwrap().artifact_id;

    let (mut after, mut nodes, mut pages) = (0, vec![], 0);
    loop {
        let filter = NodeFilter::default();
        let found = db
            .registry_nodes(&id, &filter, page(after, MAX_INSPECT))
            .unwrap();
        nodes.extend(found.items.into_iter().map(|n| n.node));
        pages += 1;
        match found.next {
            Some(next) => after = next,
            None => break,
        }
    }
    assert_eq!((pages, &nodes), (3, &import.nodes));

    // A page that is exactly full has no next one.
    let (mut after, mut edges, mut pages) = (0, vec![], 0);
    loop {
        let filter = EdgeFilter {
            from: some("0000"),
            kind: some("child"),
            ..Default::default()
        };
        let found = db
            .registry_edges(&id, &filter, page(after, MAX_INSPECT))
            .unwrap();
        edges.extend(found.items.into_iter().map(|e| e.edge));
        pages += 1;
        match found.next {
            Some(next) => after = next,
            None => break,
        }
    }
    assert_eq!((pages, &edges), (2, &import.edges));

    let models = NodeFilter {
        class: some("Model"),
        ..Default::default()
    };
    let found = db
        .registry_nodes(&id, &models, page(0, MAX_INSPECT))
        .unwrap();
    assert_eq!((found.items.len(), found.next), (MAX_INSPECT, None));
    let past = db.registry_nodes(&id, &models, page(u64::MAX, 1)).unwrap();
    assert!(past.items.is_empty());

    let to = |key: &str| {
        let filter = EdgeFilter {
            to: some(key),
            ..Default::default()
        };
        let found = db.registry_edges(&id, &filter, Page::default()).unwrap();
        found.items.into_iter().map(|e| e.edge).collect::<Vec<_>>()
    };
    assert_eq!(to("0007"), [edge("0000", "child", "0007", 7)]);
    assert_eq!(to("missing"), []);
}

#[test]
fn a_graph_has_only_rows_of_its_artifact() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    db.registry_import(&sample()).unwrap();
    let small = changed(|i| {
        i.nodes.truncate(1);
        i.edges.clear();
    });
    let id = db.registry_import(&small).unwrap().artifact_id;
    let nodes = db.registry_nodes(&id, &NodeFilter::default(), Page::default());
    assert_eq!(nodes.unwrap().items.len(), 1);
    let edges = db.registry_edges(&id, &EdgeFilter::default(), Page::default());
    assert!(edges.unwrap().items.is_empty());

    let unknown = "f".repeat(64);
    assert_eq!(db.registry_artifact(&unknown).unwrap(), None);
    let nodes = db.registry_nodes(&unknown, &NodeFilter::default(), Page::default());
    assert!(nodes.unwrap().items.is_empty());
    assert!(db.registry_artifact("F").is_err());
    assert!(
        db.registry_nodes("F", &NodeFilter::default(), Page::default())
            .is_err()
    );
}

#[test]
fn validations_are_appended_and_the_latest_counts() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let id = db.registry_import(&sample()).unwrap().artifact_id;

    let mut passed = Validation {
        binary_sha256: Some("a".repeat(64)),
        evidence_sha256: Some("e".repeat(64)),
        detail: some("followed 3 roots"),
        run_id: some("run-9"),
        session_id: some("session-9"),
        at: 77,
        ..validation(Check::LiveRoot, Outcome::Passed)
    };
    db.registry_validate(&id, &validation(Check::LiveRoot, Outcome::Failed))
        .unwrap();
    let status = db.registry_validate(&id, &passed).unwrap();
    assert!(status.holds(Check::LiveRoot));
    assert!(!status.holds(Check::Transform));

    let status = db
        .registry_validate(&id, &validation(Check::Freshness, Outcome::Failed))
        .unwrap();
    assert!(status.stale);
    assert!(!status.holds(Check::LiveRoot));
    assert_eq!(status.checks[&Check::LiveRoot], Outcome::Passed);
    // Another pass does not make it current again.
    assert!(db.registry_validate(&id, &passed).unwrap().stale);

    let first = db.registry_validations(&id, page(0, 3)).unwrap();
    let rest = db
        .registry_validations(&id, page(first.next.unwrap(), 3))
        .unwrap();
    assert_eq!((first.items.len(), rest.items.len()), (3, 2));
    assert_eq!(rest.next, None);
    assert_eq!(first.items[2].validation, passed);
    assert_eq!(first.items[0].validation.check, Check::AssetTopology);
    assert!(first.items[0].validation.at > 0);

    // A live check belongs to the binary of the artifact.
    passed.binary_sha256 = Some("b".repeat(64));
    assert_eq!(
        db.registry_validate(&id, &passed).unwrap_err().code,
        INVALID
    );
    passed.binary_sha256 = None;
    assert_eq!(
        db.registry_validate(&id, &passed).unwrap_err().code,
        INVALID
    );
    passed.binary_sha256 = Some("a".repeat(64));
    passed.detail = Some("x".repeat(MAX_TEXT_BYTES + 1));
    assert_eq!(
        db.registry_validate(&id, &passed).unwrap_err().code,
        INVALID
    );
    let unknown = db.registry_validate(
        &"f".repeat(64),
        &validation(Check::Freshness, Outcome::Pending),
    );
    assert_eq!(unknown.unwrap_err().code, "RegistryArtifactNotFound");
    let all = db.registry_validations(&id, Page::default()).unwrap();
    assert_eq!(all.items.len(), 5);
}

#[test]
fn status_filters_and_pages() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let a = db.registry_import(&sample()).unwrap().artifact_id;
    let other = changed(|i| {
        i.identity = ArtifactIdentity {
            kind: "usmap".into(),
            game: "other-game".into(),
            build: some("2"),
            ..Default::default()
        };
        i.source.tool = "dumper".into();
        i.source.sha256 = "d".repeat(64);
        i.context.run_id = None;
        i.validations = vec![validation(Check::GeneratedLayout, Outcome::Passed)];
    });
    let b = db.registry_import(&other).unwrap().artifact_id;
    db.registry_validate(&b, &validation(Check::Freshness, Outcome::Failed))
        .unwrap();

    type Change = fn(&mut ArtifactFilter);
    let only_a: &[Change] = &[
        |f| f.kind = some("roblox_place"),
        |f| f.game = some("example-game"),
        |f| f.module = some("game.exe"),
        |f| f.binary_sha256 = Some("a".repeat(64)),
        |f| f.build = some("live/1.2.3"),
        |f| f.asset = some("maps/one"),
        |f| f.source_tool = some("file-format"),
        |f| f.source_sha256 = Some("c".repeat(64)),
        |f| f.run_id = some("run-1"),
        |f| f.check = Some((Check::AssetTopology, Outcome::Passed)),
        |f| f.stale = Some(false),
    ];
    for (at, change) in only_a.iter().enumerate() {
        let mut filter = ArtifactFilter::default();
        change(&mut filter);
        assert_eq!(found(&db, filter.clone()), std::slice::from_ref(&a), "{at}");
        // Together with one that only the other artifact matches.
        if filter.source_tool.is_some() {
            filter.game = some("other-game");
        } else {
            filter.source_tool = some("dumper");
        }
        assert!(found(&db, filter).is_empty(), "{at}");
    }
    let stale = ArtifactFilter {
        stale: Some(true),
        check: Some((Check::GeneratedLayout, Outcome::Passed)),
        ..Default::default()
    };
    assert_eq!(found(&db, stale), std::slice::from_ref(&b));
    assert_eq!(
        found(&db, ArtifactFilter::default()),
        [a.clone(), b.clone()]
    );

    let all = ArtifactFilter::default();
    let first = db.registry_status(&all, page(0, 1)).unwrap();
    assert_eq!(first.items[0].artifact.artifact_id, a);
    let second = db.registry_status(&all, page(first.next.unwrap(), 1));
    let second = second.unwrap();
    assert_eq!(second.items[0].artifact.artifact_id, b);
    assert_eq!(second.next, None);
}

/// A DB from before the registry, at `path`.
fn old_db(path: &std::path::Path) {
    let db = BinaryDb::open(path).unwrap();
    for table in TABLES.iter().rev() {
        db.conn()
            .execute_batch(&format!("DROP TABLE {table}"))
            .unwrap();
    }
}

#[test]
fn an_old_db_reads_as_empty_and_gets_the_registry_when_opened_to_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bin.db");
    old_db(&path);
    let bytes = std::fs::read(&path).unwrap();

    let mut db = BinaryDb::open_read_only(&path).unwrap().unwrap();
    let id = "a".repeat(64);
    let limit = Page::default();
    assert!(found(&db, ArtifactFilter::default()).is_empty());
    assert_eq!(db.registry_artifact(&id).unwrap(), None);
    let nodes = db.registry_nodes(&id, &NodeFilter::default(), limit);
    assert!(nodes.unwrap().items.is_empty());
    let edges = db.registry_edges(&id, &EdgeFilter::default(), limit);
    assert!(edges.unwrap().items.is_empty());
    assert!(
        db.registry_validations(&id, limit)
            .unwrap()
            .items
            .is_empty()
    );
    assert!(db.registry_import(&sample()).is_err());
    drop(db);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);

    let mut db = BinaryDb::open(&path).unwrap();
    assert!(db.registry_import(&sample()).unwrap().created);
    assert!(db.conn().execute("DELETE FROM registry_nodes", []).is_err());
}

#[test]
fn deleting_a_binary_keeps_its_artifacts() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "a".repeat(64);
    // The binary need not be known for an import.
    let id = db.registry_import(&sample()).unwrap().artifact_id;
    db.upsert_binary(&BinaryRow {
        binary_id: binary.clone(),
        path: "game.exe".into(),
        size: 1,
        arch: None,
        image_base: None,
        pe_timestamp: None,
        engine: None,
        anti_cheat: None,
        first_seen: 0,
        updated_at: 0,
    })
    .unwrap();
    let before = (counts(&db), db.registry_artifact(&id).unwrap());
    db.delete_binary(&binary).unwrap();
    assert!(db.binaries().unwrap().is_empty());
    assert_eq!((counts(&db), db.registry_artifact(&id).unwrap()), before);
}

#[test]
fn an_import_is_plain_json() {
    let import = sample();
    let text = serde_json::to_string(&import).unwrap();
    assert!(text.contains("\"asset_topology\""));
    assert_eq!(
        serde_json::from_str::<ArtifactImport>(&text).unwrap(),
        import
    );
    for check in Check::ALL {
        let json = serde_json::to_value(check).unwrap();
        assert_eq!(json, check.as_str());
        assert_eq!(check.as_str().parse::<Check>().unwrap(), *check);
    }
    assert!("live_root_validated".parse::<Check>().is_err());
}

/// Run by hand: `cargo test -p makingrest-bindb --test registry -- --ignored --nocapture`.
#[test]
#[ignore = "slow in a debug build"]
fn the_largest_graph_can_be_stored() {
    let import = changed(|i| {
        i.nodes = (0..MAX_NODES)
            .map(|n| node(&n.to_string(), "Part"))
            .collect();
        i.edges = (0..MAX_EDGES)
            .map(|n| {
                let from = (n % MAX_NODES).to_string();
                let to = (n * 7 % MAX_NODES).to_string();
                edge(&from, "ref", &to, (n / MAX_NODES) as u32)
            })
            .collect();
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bin.db");
    let mut db = BinaryDb::open(&path).unwrap();
    let start = std::time::Instant::now();
    let id = db.registry_import(&import).unwrap().artifact_id;
    let stored = start.elapsed();
    let filter = EdgeFilter {
        to: some("7"),
        ..Default::default()
    };
    let start = std::time::Instant::now();
    let found = db.registry_edges(&id, &filter, Page::default()).unwrap();
    assert!(!found.items.is_empty());
    println!("stored in {stored:?}, read in {:?}", start.elapsed());
}

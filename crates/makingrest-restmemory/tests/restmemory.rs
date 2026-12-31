use makingrest_bindb::restmemory::{
    ArtifactEnvelope, ArtifactRole, ArtifactValue, LayoutValue, MAX_ARTIFACT_BYTES, Readiness,
    RestMemoryError,
};
use makingrest_restmemory::*;
use serde_json::{Value, json};
use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, Ordering};

const UNVERIFIED: &str = "implemented_but_live_unverified";

fn binary() -> String {
    "a".repeat(64)
}

/// Revision `revision` of the camera, with a value and evidence of its own.
fn camera(revision: u64, readiness: &str) -> Value {
    json!({
        "schema_version": 1,
        "game_slug": "example-game",
        "binary_sha256": binary(),
        "module_name": "game-win64.exe",
        "arch": "x86_64",
        "byte_size": 4096,
        "engine": "unreal",
        "artifact_role": "camera",
        "artifact_key": "camera/view_matrix",
        "artifact_value": {"offset": revision * 16, "rows": 4, "columns": 4},
        "evidence_digest": format!("{revision:064x}"),
        "revision": revision,
        "supersedes": (revision > 1).then(|| revision - 1),
        "readiness": readiness,
        "valid_from": null,
        "valid_until": null,
    })
}

fn with(mut artifact: Value, changes: Value) -> Value {
    for (field, value) in changes.as_object().unwrap() {
        artifact[field] = value.clone();
    }
    artifact
}

fn player(revision: u64, readiness: &str) -> Value {
    with(
        camera(revision, readiness),
        json!({"artifact_role": "local_player", "artifact_key": "local_player/local_player"}),
    )
}

fn envelope(artifact: &Value) -> ArtifactEnvelope {
    ArtifactEnvelope::from_json(&artifact.to_string()).unwrap()
}

fn slot(artifact: &Value) -> ArtifactSlot {
    ArtifactSlot::of(&envelope(artifact))
}

fn memory() -> RestMemory<MemoryBackend> {
    RestMemory::default()
}

/// Submits it with the expectation that belongs to its revision.
fn submit<B: ArtifactBackend>(
    memory: &RestMemory<B>,
    artifact: Value,
) -> Result<SealedArtifact, Error> {
    let expected = artifact["revision"].as_u64().unwrap() - 1;
    memory.submit_json(expected, &artifact.to_string())
}

fn revisions<B: ArtifactBackend>(memory: &RestMemory<B>, slot: &ArtifactSlot) -> Vec<u64> {
    let history = memory.history(slot).unwrap();
    history.iter().map(|a| a.envelope().revision).collect()
}

fn query(role: Option<ArtifactRole>) -> ArtifactQuery {
    ArtifactQuery::new(&binary(), role).unwrap()
}

/// The roles and revisions that are found for all roles of the binary.
fn found<B: ArtifactBackend>(memory: &RestMemory<B>, purpose: Purpose) -> Vec<(String, u64)> {
    summary(&memory.query(&query(None), purpose, 0).unwrap())
}

fn summary<A: std::borrow::Borrow<SealedArtifact>>(artifacts: &[A]) -> Vec<(String, u64)> {
    let of = |a: &SealedArtifact| {
        (
            a.envelope().artifact_role.to_string(),
            a.envelope().revision,
        )
    };
    artifacts.iter().map(|a| of(a.borrow())).collect()
}

#[track_caller]
fn assert_conflict(result: Result<SealedArtifact, Error>, current: Option<u64>) {
    match result {
        Err(Error::Conflict { head, .. }) => {
            assert_eq!(head.map(|head| head.envelope().revision), current);
        }
        other => panic!("{other:?}"),
    }
}

fn signer() -> SnapshotSigner {
    SnapshotSigner::from_seed(&[7; 32])
}

fn client() -> SnapshotClient {
    SnapshotClient::new(signer().public_key())
}

fn manifest(snapshot: &SignedSnapshot) -> SnapshotManifest {
    snapshot.verify(&signer().public_key()).unwrap()
}

/// Everything the manifest names, as a client would fetch it.
fn contents<B: ArtifactBackend>(
    memory: &RestMemory<B>,
    snapshot: &SignedSnapshot,
) -> Vec<ArtifactEnvelope> {
    let manifest = manifest(snapshot);
    let hashes = manifest.artifacts.iter().chain(&manifest.retractions);
    hashes
        .map(|hash| memory.artifact(hash).unwrap().unwrap().envelope().clone())
        .collect()
}

fn live(client: &SnapshotClient) -> Vec<(String, u64)> {
    summary(&client.query(&query(None), Purpose::LiveSupport, 0))
}

#[test]
fn a_history_is_append_only_and_contiguous() {
    let memory = memory();
    for revision in 1..=3 {
        let stored = submit(&memory, camera(revision, "validated")).unwrap();
        assert_eq!(stored.envelope(), &envelope(&camera(revision, "validated")));
        assert_eq!(memory.artifact(&stored.hash()).unwrap(), Some(stored));
    }
    let slot = slot(&camera(1, "validated"));
    assert_eq!(revisions(&memory, &slot), [1, 2, 3]);
    let current = memory.current(&slot).unwrap().unwrap();
    assert_eq!(current.envelope().revision, 3);
}

#[test]
fn every_field_of_the_slot_separates_histories() {
    let memory = memory();
    submit(&memory, camera(1, "validated")).unwrap();
    for change in [
        json!({"game_slug": "other-game"}),
        json!({"binary_sha256": "b".repeat(64)}),
        json!({"module_name": "other.dll"}),
        json!({"arch": "x86"}),
        json!({"artifact_role": "visibility"}),
        json!({"artifact_key": "camera/other"}),
    ] {
        let other = with(camera(1, "validated"), change);
        submit(&memory, other.clone()).unwrap();
        assert_eq!(revisions(&memory, &slot(&other)), [1]);
    }
    // These are not a part of the slot, so this is the same history.
    let same = with(
        camera(1, "validated"),
        json!({"engine": "unknown", "byte_size": 1}),
    );
    assert_conflict(submit(&memory, same), Some(1));
}

#[test]
fn stale_future_and_replayed_expectations_store_nothing() {
    let memory = memory();
    assert_conflict(submit(&memory, camera(2, "validated")), None);
    submit(&memory, camera(1, "validated")).unwrap();
    submit(&memory, camera(2, "validated")).unwrap();

    // The very same submission again, another one for a taken revision, and a gap.
    assert_conflict(submit(&memory, camera(2, "validated")), Some(2));
    assert_conflict(submit(&memory, camera(1, "validated")), Some(2));
    assert_conflict(submit(&memory, camera(2, "retracted")), Some(2));
    assert_conflict(submit(&memory, camera(4, "validated")), Some(2));

    // The expectation does not belong to the artifact, even if one of the two is right.
    for expected_revision in [0, 1, 3, u64::MAX] {
        let result = memory.submit(expected_revision, envelope(&camera(3, "validated")));
        assert!(
            matches!(result, Err(Error::RevisionMismatch { revision: 3, .. })),
            "{result:?}"
        );
    }
    assert_eq!(revisions(&memory, &slot(&camera(1, "validated"))), [1, 2]);
}

#[test]
fn malformed_and_oversized_submissions_are_rejected() {
    let memory = memory();
    let valid = camera(1, "validated");
    let padded = format!("{valid}{}", " ".repeat(MAX_ARTIFACT_BYTES));
    assert!(matches!(
        memory.submit_json(0, &padded),
        Err(Error::Artifact(RestMemoryError::TooLarge))
    ));
    for bad in [
        json!("text"),
        with(valid.clone(), json!({"command": "run"})),
        with(valid.clone(), json!({"readiness": "live"})),
        with(valid.clone(), json!({"schema_version": 2})),
        with(valid.clone(), json!({"binary_sha256": "A".repeat(64)})),
        with(valid.clone(), json!({"artifact_value": {"script": "x"}})),
        with(valid.clone(), json!({"supersedes": 1})),
        camera(1, "retracted"),
    ] {
        let result = memory.submit_json(0, &bad.to_string());
        assert!(matches!(result, Err(Error::Artifact(_))), "{result:?}");
    }
    // One that is built in code is checked too.
    let mut built = envelope(&valid);
    built.artifact_value = ArtifactValue::Layout(LayoutValue {
        matrix: Some(vec![f64::NAN]),
        ..Default::default()
    });
    assert!(matches!(
        memory.submit(0, built),
        Err(Error::Artifact(RestMemoryError::InvalidValue("matrix")))
    ));
    assert!(revisions(&memory, &slot(&valid)).is_empty());
}

#[test]
fn simultaneous_writers_have_one_winner_per_revision() {
    const WRITERS: u64 = 16;
    let memory = memory();
    for revision in 1..=20 {
        let barrier = Barrier::new(WRITERS as usize);
        let results: Vec<_> = std::thread::scope(|scope| {
            let writers: Vec<_> = (0..WRITERS)
                .map(|writer| {
                    let (memory, barrier) = (&memory, &barrier);
                    scope.spawn(move || {
                        let digest = format!("{writer:032x}{revision:032x}");
                        let artifact = with(
                            camera(revision, "validated"),
                            json!({"evidence_digest": digest}),
                        );
                        barrier.wait();
                        submit(memory, artifact)
                    })
                })
                .collect();
            writers.into_iter().map(|w| w.join().unwrap()).collect()
        });
        let (stored, lost): (Vec<_>, Vec<_>) = results.into_iter().partition(Result::is_ok);
        assert_eq!(stored.len(), 1);
        let head = memory.current(&slot(&camera(1, "validated"))).unwrap();
        assert_eq!(stored.into_iter().next().unwrap().ok(), head);
        for result in lost {
            assert_conflict(result, Some(revision));
        }
    }
    let expected: Vec<u64> = (1..=20).collect();
    assert_eq!(revisions(&memory, &slot(&camera(1, "validated"))), expected);
}

#[test]
fn writers_of_different_slots_do_not_conflict() {
    let memory = memory();
    std::thread::scope(|scope| {
        for writer in 0..8 {
            let memory = &memory;
            scope.spawn(move || {
                for revision in 1..=10 {
                    let key = json!({"artifact_key": format!("camera/{writer}")});
                    submit(memory, with(camera(revision, "validated"), key)).unwrap();
                }
            });
        }
    });
    let live = vec![("camera".to_string(), 10); 8];
    assert_eq!(found(&memory, Purpose::LiveSupport), live);
}

#[test]
fn an_older_validated_revision_never_comes_back() {
    for readiness in ["retracted", "stale"] {
        let memory = memory();
        submit(&memory, camera(1, "validated")).unwrap();
        submit(&memory, player(1, "validated")).unwrap();
        submit(&memory, camera(2, readiness)).unwrap();
        for purpose in [Purpose::LiveSupport, Purpose::Implementation] {
            assert_eq!(found(&memory, purpose), [("local_player".to_string(), 1)]);
        }
        let current = memory.current(&slot(&camera(1, "validated"))).unwrap();
        assert_eq!(current.unwrap().envelope().readiness.as_str(), readiness);
    }

    // Nor when the current revision is only outside its validity window.
    let memory = memory();
    submit(&memory, camera(1, "validated")).unwrap();
    let window = json!({"valid_from": 10, "valid_until": 20});
    submit(&memory, with(camera(2, "validated"), window)).unwrap();
    for (now, hits) in [(9, 0), (10, 1), (19, 1), (20, 0)] {
        for purpose in [Purpose::LiveSupport, Purpose::Implementation] {
            let found = memory.query(&query(None), purpose, now).unwrap();
            assert_eq!(found.len(), hits, "{now}");
        }
    }
}

#[test]
fn unverified_artifacts_are_only_implementation_evidence() {
    let memory = memory();
    submit(&memory, camera(1, "validated")).unwrap();
    submit(&memory, camera(2, "stale")).unwrap();
    submit(&memory, camera(3, UNVERIFIED)).unwrap();
    assert!(found(&memory, Purpose::LiveSupport).is_empty());
    let found = memory.query(&query(None), Purpose::Implementation, 0);
    let [artifact] = &found.unwrap()[..] else {
        panic!("one artifact");
    };
    assert_eq!(
        artifact.envelope().readiness,
        Readiness::ImplementedButLiveUnverified
    );
    let window = json!({"valid_until": 20});
    submit(&memory, with(camera(4, UNVERIFIED), window)).unwrap();
    let expired = memory.query(&query(None), Purpose::Implementation, 20);
    assert!(expired.unwrap().is_empty());
}

#[test]
fn an_unverified_revision_never_replaces_a_validated_one() {
    let memory = memory();
    let slot = slot(&camera(1, "validated"));
    // The value and evidence that revision `of` has, in another revision.
    let same = |of: u64, revision: u64, readiness: &str| {
        let old = camera(of, readiness);
        let kept = json!({
            "artifact_value": old["artifact_value"],
            "evidence_digest": old["evidence_digest"],
        });
        with(camera(revision, readiness), kept)
    };
    let new_evidence = json!({"evidence_digest": "f".repeat(64)});
    let refuses = |head: u64| {
        let history = memory.history(&slot).unwrap();
        let source = memory.publish(&signer(), 1).unwrap();
        for unverified in [
            camera(head + 1, UNVERIFIED),
            same(head, head + 1, UNVERIFIED),
            with(same(head, head + 1, UNVERIFIED), new_evidence.clone()),
        ] {
            let result = submit(&memory, unverified);
            assert!(
                matches!(
                    result,
                    Err(Error::UnsupportedReadiness(
                        Readiness::ImplementedButLiveUnverified
                    ))
                ),
                "{result:?}"
            );
        }
        assert_eq!(memory.history(&slot).unwrap(), history);
        let live = [("camera".to_string(), head)];
        assert_eq!(found(&memory, Purpose::LiveSupport), live);
        let after = memory.publish(&signer(), 1).unwrap();
        assert_eq!(manifest(&after).artifacts, manifest(&source).artifacts);
    };

    // It may be validated later, and from then on it stays.
    submit(&memory, camera(1, UNVERIFIED)).unwrap();
    submit(&memory, camera(2, "validated")).unwrap();
    refuses(2);
    // A validated revision with new evidence still replaces it, and stays as well.
    submit(&memory, camera(3, "validated")).unwrap();
    refuses(3);

    // Only a trusted change of the readiness makes room for unverified artifacts.
    submit(&memory, camera(4, "stale")).unwrap();
    assert!(found(&memory, Purpose::LiveSupport).is_empty());
    submit(&memory, camera(5, UNVERIFIED)).unwrap();
    submit(&memory, camera(6, "validated")).unwrap();
    submit(&memory, camera(7, "retracted")).unwrap();
    submit(&memory, camera(8, UNVERIFIED)).unwrap();
    assert!(found(&memory, Purpose::LiveSupport).is_empty());
    assert_eq!(revisions(&memory, &slot), [1, 2, 3, 4, 5, 6, 7, 8]);
}

#[test]
fn validated_needs_evidence_of_its_own() {
    let evidence = |revision: u64| json!({"evidence_digest": format!("{revision:064x}")});
    for (first, between) in [
        (UNVERIFIED, UNVERIFIED),
        ("validated", "stale"),
        ("validated", "retracted"),
    ] {
        let memory = memory();
        submit(&memory, camera(1, first)).unwrap();
        submit(&memory, camera(2, between)).unwrap();
        // Neither the evidence of the head nor that of an older revision will do.
        for old in [1, 2] {
            let result = submit(&memory, with(camera(3, "validated"), evidence(old)));
            assert!(
                matches!(
                    result,
                    Err(Error::UnsupportedReadiness(Readiness::Validated))
                ),
                "{result:?}"
            );
        }
        submit(&memory, camera(3, "validated")).unwrap();
        assert_eq!(
            found(&memory, Purpose::LiveSupport),
            [("camera".to_string(), 3)]
        );
    }

    // A value that is validated can get another window, but not another value.
    let memory = memory();
    submit(&memory, camera(1, "validated")).unwrap();
    let other_value = with(camera(2, "validated"), evidence(1));
    assert!(matches!(
        submit(&memory, other_value.clone()),
        Err(Error::UnsupportedReadiness(_))
    ));
    let value = camera(1, "validated")["artifact_value"].clone();
    let window = json!({"artifact_value": value, "valid_until": 20});
    submit(&memory, with(other_value, window)).unwrap();
}

#[test]
fn queries_are_of_one_exact_binary_and_role() {
    let memory = memory();
    submit(&memory, player(1, "validated")).unwrap();
    submit(&memory, camera(1, "validated")).unwrap();
    let other = json!({"binary_sha256": "b".repeat(64)});
    submit(&memory, with(camera(1, "validated"), other)).unwrap();

    let all = [("camera".to_string(), 1), ("local_player".to_string(), 1)];
    assert_eq!(found(&memory, Purpose::LiveSupport), all);
    let of = |query: &ArtifactQuery| {
        let found = memory.query(query, Purpose::LiveSupport, 0).unwrap();
        summary(&found)
    };
    assert_eq!(of(&query(Some(ArtifactRole::Camera))), all[..1]);
    assert!(of(&query(Some(ArtifactRole::Visibility))).is_empty());
    let unknown = ArtifactQuery::new(&"c".repeat(64), None).unwrap();
    assert!(of(&unknown).is_empty());

    for bad in [
        "",
        "aaaa",
        &"A".repeat(64),
        &"g".repeat(64),
        &"é".repeat(32),
    ] {
        let result = ArtifactQuery::new(bad, None);
        assert!(matches!(result, Err(Error::InvalidQuery)), "{bad}");
    }
}

#[test]
fn content_hashes_are_deterministic_and_cover_every_field() {
    let hash = |artifact: &Value| SealedArtifact::seal(envelope(artifact)).unwrap().hash();
    let artifact = camera(2, "validated");
    let pretty = serde_json::to_string_pretty(&artifact).unwrap();
    let reparsed = ArtifactEnvelope::from_json(&pretty).unwrap();
    assert_eq!(
        SealedArtifact::seal(reparsed).unwrap().hash(),
        hash(&artifact)
    );
    for change in [
        json!({"engine": "source"}),
        json!({"byte_size": 1}),
        json!({"valid_until": 1}),
        json!({"readiness": "stale"}),
        json!({"evidence_digest": "f".repeat(64)}),
        json!({"artifact_value": {"offset": 1}}),
    ] {
        assert_ne!(hash(&with(artifact.clone(), change)), hash(&artifact));
    }

    // Matrix components keep every bit through the canonical text.
    let mut bits = 0x9E37_79B9_7F4A_7C15_u64;
    for _ in 0..500 {
        let matrix: Vec<f64> = std::iter::repeat_with(|| {
            bits = bits.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            f64::from_bits(bits)
        })
        .filter(|n| n.is_finite())
        .take(16)
        .collect();
        let mut artifact = envelope(&artifact);
        artifact.artifact_value = ArtifactValue::Layout(LayoutValue {
            matrix: Some(matrix),
            ..Default::default()
        });
        let sealed = SealedArtifact::seal(artifact).unwrap();
        let read = ArtifactEnvelope::from_json(&sealed.canonical_json()).unwrap();
        assert_eq!(SealedArtifact::seal(read).unwrap(), sealed);
    }

    let text = hash(&artifact).to_string();
    assert_eq!(ContentHash::parse(&text), Some(hash(&artifact)));
    assert_eq!(ContentHash::parse(&text.to_uppercase()), None);
}

/// `artifact` in version 2.
fn v2(artifact: Value) -> Value {
    let learned = json!({
        "schema_version": 2, "provenance": "static_tool", "learned_at": 1_700_000_000_123u64,
    });
    with(artifact, learned)
}

#[test]
fn version_1_artifacts_and_manifests_keep_their_text_and_hash() {
    let seal = |artifact: Value| SealedArtifact::seal(envelope(&artifact)).unwrap();
    // Both literals are from before version 2.
    let text = r#"{"schema_version":1,"game_slug":"example-game","binary_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","module_name":"game-win64.exe","arch":"x86_64","byte_size":4096,"engine":"unreal","artifact_role":"camera","artifact_key":"camera/view_matrix","artifact_value":{"offset":16,"rows":4,"columns":4},"evidence_digest":"0000000000000000000000000000000000000000000000000000000000000001","revision":1,"supersedes":null,"readiness":"validated","valid_from":null,"valid_until":null}"#;
    let old = SealedArtifact::seal(ArtifactEnvelope::from_json(text).unwrap()).unwrap();
    assert_eq!(old.canonical_json(), text);
    assert_eq!(
        old.hash().to_string(),
        "de52cb1322757672033aeac09dfdc167956165d53c12bc97a42baea7f875a25d"
    );

    // The hash of version 2 covers the new fields.
    let new = seal(v2(camera(1, "validated")));
    for change in [json!({"provenance": "human"}), json!({"learned_at": 1})] {
        let other = seal(with(v2(camera(1, "validated")), change));
        assert_ne!(other.hash(), new.hash());
    }

    // The manifest is of version 1, whatever the artifacts are.
    for artifact in [camera(1, "validated"), v2(camera(1, "validated"))] {
        let memory = memory();
        let hash = submit(&memory, artifact).unwrap().hash();
        let snapshot = memory.publish(&signer(), 100).unwrap();
        let expected = format!(
            r#"{{"schema_version":1,"snapshot_sequence":1,"created_at":100,"artifacts":["{hash}"],"retractions":[]}}"#
        );
        assert_eq!(snapshot.manifest, expected);
    }
}

#[test]
fn histories_and_snapshots_can_mix_artifact_versions() {
    let memory = memory();
    let mut client = client();
    submit(&memory, camera(1, "validated")).unwrap();
    submit(&memory, player(1, "validated")).unwrap();
    let old = memory.publish(&signer(), 1).unwrap();
    client.apply(&old, contents(&memory, &old)).unwrap();

    let camera_2 = submit(&memory, v2(camera(2, "validated"))).unwrap();
    let mixed = memory.publish(&signer(), 2).unwrap();
    client.apply(&mixed, contents(&memory, &mixed)).unwrap();
    let both = [("camera".to_string(), 2), ("local_player".to_string(), 1)];
    assert_eq!(live(&client), both);
    assert_eq!(memory.artifact(&camera_2.hash()).unwrap(), Some(camera_2));

    // A retraction of either version takes back values of both, also in a rollback.
    submit(&memory, camera(3, "retracted")).unwrap();
    submit(&memory, v2(player(2, "retracted"))).unwrap();
    for target in [1, 2] {
        let rollback = memory.rollback(&signer(), target, 3).unwrap();
        client
            .apply(&rollback, contents(&memory, &rollback))
            .unwrap();
        assert!(live(&client).is_empty());
    }
    let slot = slot(&camera(1, "validated"));
    assert_eq!(revisions(&memory, &slot), [1, 2, 3]);
}

#[test]
fn a_snapshot_has_current_artifacts_and_retractions() {
    let memory = memory();
    submit(&memory, camera(1, UNVERIFIED)).unwrap();
    let camera_2 = submit(&memory, camera(2, UNVERIFIED)).unwrap();
    submit(&memory, player(1, "validated")).unwrap();
    let player_2 = submit(&memory, player(2, "retracted")).unwrap();

    let snapshot = memory.publish(&signer(), 100).unwrap();
    let first = manifest(&snapshot);
    assert_eq!((first.snapshot_sequence, first.created_at), (1, 100));
    assert_eq!(first.artifacts, [camera_2.hash()]);
    assert_eq!(first.retractions, [player_2.hash()]);
    assert_eq!(memory.snapshot(1).unwrap(), Some(snapshot));
    assert_eq!(memory.snapshot(0).unwrap(), None);
    assert_eq!(memory.snapshot(2).unwrap(), None);

    // The retraction stays, because it still covers revision 1.
    let player_3 = submit(&memory, player(3, "validated")).unwrap();
    let snapshot = memory.publish(&signer(), 200).unwrap();
    let second = manifest(&snapshot);
    assert_eq!(second.snapshot_sequence, 2);
    assert!(second.artifacts.contains(&player_3.hash()));
    assert_eq!(second.retractions, [player_2.hash()]);

    let mut client = client();
    client
        .apply(&snapshot, contents(&memory, &snapshot))
        .unwrap();
    assert_eq!(live(&client), [("local_player".to_string(), 3)]);
    let implemented = client.query(&query(None), Purpose::Implementation, 0);
    assert_eq!(implemented.len(), 2);
}

#[test]
fn a_rollback_restores_older_artifacts_but_nothing_retracted() {
    let memory = memory();
    let mut client = client();
    submit(&memory, camera(1, "validated")).unwrap();
    submit(&memory, player(1, "validated")).unwrap();
    let old = memory.publish(&signer(), 1).unwrap();
    client.apply(&old, contents(&memory, &old)).unwrap();
    assert_eq!(live(&client).len(), 2);

    submit(&memory, camera(2, "validated")).unwrap();
    let retraction = submit(&memory, player(2, "retracted")).unwrap();
    let rollback = memory.rollback(&signer(), 1, 2).unwrap();
    let rolled = manifest(&rollback);
    assert_eq!(rolled.snapshot_sequence, 2);
    assert_eq!(rolled.artifacts.len(), 1);
    assert_eq!(rolled.retractions, [retraction.hash()]);
    client
        .apply(&rollback, contents(&memory, &rollback))
        .unwrap();
    assert_eq!(live(&client), [("camera".to_string(), 1)]);

    // The histories did not change, and the next snapshot is of the current state again.
    assert_eq!(revisions(&memory, &slot(&camera(1, "validated"))), [1, 2]);
    let next = memory.publish(&signer(), 3).unwrap();
    client.apply(&next, contents(&memory, &next)).unwrap();
    assert_eq!(live(&client), [("camera".to_string(), 2)]);

    // A newer revision after the retraction does not free the value from before it.
    submit(&memory, player(3, "validated")).unwrap();
    let again = memory.rollback(&signer(), 1, 4).unwrap();
    assert_eq!(manifest(&again).retractions, [retraction.hash()]);
    client.apply(&again, contents(&memory, &again)).unwrap();
    assert_eq!(live(&client), [("camera".to_string(), 1)]);
}

#[test]
fn a_rollback_needs_a_snapshot_the_signer_made() {
    let memory = memory();
    submit(&memory, camera(1, "validated")).unwrap();
    for target in [0, 1, u64::MAX] {
        let result = memory.rollback(&signer(), target, 0);
        assert!(matches!(result, Err(Error::UnknownSnapshot(t)) if t == target));
    }
    memory.publish(&signer(), 0).unwrap();
    let other = SnapshotSigner::from_seed(&[8; 32]);
    assert!(matches!(
        memory.rollback(&other, 1, 0),
        Err(Error::Snapshot(SnapshotError::InvalidSignature))
    ));
    assert_eq!(memory.snapshot(2).unwrap(), None);
}

#[test]
fn a_client_applies_retractions_before_artifacts() {
    // Signed snapshots that this crate would not make: they list a retracted revision.
    let seal = |artifact: Value| SealedArtifact::seal(envelope(&artifact)).unwrap();
    let (first, retraction) = (seal(camera(1, "validated")), seal(camera(2, "retracted")));
    let all = || [first.envelope().clone(), retraction.envelope().clone()];
    let sign = |sequence, retractions: &[&SealedArtifact]| {
        let manifest = SnapshotManifest {
            schema_version: 1,
            snapshot_sequence: sequence,
            created_at: 0,
            artifacts: vec![first.hash()],
            retractions: retractions.iter().map(|a| a.hash()).collect(),
        };
        signer().sign(&manifest).unwrap()
    };
    let mut client = client();
    client.apply(&sign(1, &[]), all()).unwrap();
    assert_eq!(live(&client), [("camera".to_string(), 1)]);
    client.apply(&sign(2, &[&retraction]), all()).unwrap();
    assert!(live(&client).is_empty());
    // A client does not forget a retraction that a later snapshot leaves out.
    client.apply(&sign(3, &[]), all()).unwrap();
    assert!(live(&client).is_empty());
}

#[test]
fn a_client_rejects_forged_replayed_and_incomplete_snapshots() {
    let memory = memory();
    submit(&memory, camera(1, "validated")).unwrap();
    let first = memory.publish(&signer(), 1).unwrap();
    let stored = contents(&memory, &first);
    submit(&memory, camera(2, "validated")).unwrap();
    let second = memory.publish(&signer(), 2).unwrap();
    let mut client = client();
    client.apply(&second, contents(&memory, &second)).unwrap();

    #[track_caller]
    fn rejected(
        client: &mut SnapshotClient,
        snapshot: &SignedSnapshot,
        contents: Vec<ArtifactEnvelope>,
        expected: SnapshotError,
    ) {
        match client.apply(snapshot, contents) {
            Err(Error::Snapshot(error)) => assert_eq!(error, expected),
            other => panic!("{other:?}"),
        }
        assert_eq!(client.last_sequence(), 2);
        assert_eq!(live(client), [("camera".to_string(), 2)]);
    }

    for (snapshot, found) in [(&first, 1), (&second, 2)] {
        let error = SnapshotError::NotNewer { last: 2, found };
        rejected(&mut client, snapshot, stored.clone(), error);
    }

    let mut forged = first.clone();
    forged.manifest = forged
        .manifest
        .replace(r#""snapshot_sequence":1"#, r#""snapshot_sequence":3"#);
    assert_ne!(forged, first);
    let invalid = SnapshotError::InvalidSignature;
    rejected(&mut client, &forged, stored.clone(), invalid);
    let mut forged = second.clone();
    forged.signature[0] ^= 1;
    rejected(&mut client, &forged, stored.clone(), invalid);
    let next = SnapshotManifest {
        snapshot_sequence: 3,
        ..manifest(&first)
    };
    let foreign = SnapshotSigner::from_seed(&[8; 32]).sign(&next).unwrap();
    rejected(&mut client, &foreign, stored.clone(), invalid);

    // The content has to be exactly what was signed.
    let next = signer().sign(&next).unwrap();
    let mut changed = stored.clone();
    changed[0].byte_size += 1;
    let missing = SnapshotError::MissingArtifact(manifest(&first).artifacts[0]);
    rejected(&mut client, &next, Vec::new(), missing);
    rejected(&mut client, &next, changed, missing);
    client.apply(&next, stored).unwrap();
    assert_eq!(client.last_sequence(), 3);
}

#[test]
fn signed_lists_have_to_be_consistent() {
    let seal = |artifact: Value| SealedArtifact::seal(envelope(&artifact)).unwrap();
    let [first, second] = [1, 2].map(|revision| seal(camera(revision, "validated")));
    let retraction = seal(camera(3, "retracted"));
    let sorted = |mut hashes: Vec<ContentHash>| {
        hashes.sort();
        hashes
    };
    let build = |artifacts: Vec<ContentHash>, retractions: Vec<ContentHash>| SnapshotManifest {
        schema_version: 1,
        snapshot_sequence: 1,
        created_at: 0,
        artifacts,
        retractions,
    };
    let pair = sorted(vec![first.hash(), second.hash()]);
    let all = [&first, &second, &retraction].map(|a| a.envelope().clone());
    for (manifest, expected) in [
        (
            build(vec![retraction.hash()], vec![]),
            SnapshotError::WrongList(retraction.hash()),
        ),
        (
            build(vec![], vec![first.hash()]),
            SnapshotError::WrongList(first.hash()),
        ),
        (
            build(pair.clone(), vec![]),
            SnapshotError::RepeatedSlot(pair[1]),
        ),
    ] {
        let mut client = client();
        let result = client.apply(&signer().sign(&manifest).unwrap(), all.clone());
        assert!(
            matches!(result, Err(Error::Snapshot(error)) if error == expected),
            "{result:?}"
        );
        assert_eq!(client.last_sequence(), 0);
    }

    let reversed = vec![pair[1], pair[0]];
    let valid = build(vec![], vec![]);
    for bad in [
        build(reversed, vec![]),
        build(vec![pair[0], pair[0]], vec![]),
        SnapshotManifest {
            schema_version: 2,
            ..valid.clone()
        },
        SnapshotManifest {
            snapshot_sequence: 0,
            ..valid.clone()
        },
    ] {
        assert_eq!(signer().sign(&bad), Err(SnapshotError::Malformed));
    }
}

#[test]
fn only_canonical_bounded_manifests_are_accepted() {
    use ring::signature::Ed25519KeyPair;
    let key = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
    let verify = |manifest: String| {
        let signature = key.sign(manifest.as_bytes()).as_ref().try_into().unwrap();
        SignedSnapshot {
            manifest,
            signature,
        }
        .verify(&signer().public_key())
    };
    let canonical = r#"{"schema_version":1,"snapshot_sequence":1,"created_at":0,"artifacts":[],"retractions":[]}"#;
    assert!(verify(canonical.into()).is_ok());
    for bad in [
        String::new(),
        format!("{canonical} "),
        canonical.replace(":0", ": 0"),
        canonical.replace(r#""created_at":0,"#, ""),
        canonical.replace(r#","retractions":[]"#, ""),
        canonical.replace("{", r#"{"command":"run","#),
        canonical.replace("[]}", r#"["x"]}"#),
        "[1,1,0,[],[]]".into(),
    ] {
        assert_eq!(verify(bad.clone()), Err(SnapshotError::Malformed), "{bad}");
    }
    let huge = " ".repeat(MAX_MANIFEST_BYTES + 1);
    assert_eq!(verify(huge), Err(SnapshotError::TooLarge));
}

/// Runs `race` once after a history or a snapshot source is read, when it is armed. That is
/// between the checks of the core and its write.
struct Racing<'a> {
    inner: MemoryBackend,
    race: &'a dyn Fn(),
    armed: &'a AtomicBool,
}

impl Racing<'_> {
    fn race(&self) {
        if self.armed.swap(false, Ordering::SeqCst) {
            (self.race)();
        }
    }
}

impl ArtifactBackend for Racing<'_> {
    fn history(&self, slot: &ArtifactSlot) -> Result<Vec<SealedArtifact>, BackendError> {
        let history = self.inner.history(slot);
        self.race();
        history
    }

    fn heads(&self, query: &ArtifactQuery) -> Result<Vec<SealedArtifact>, BackendError> {
        self.inner.heads(query)
    }

    fn artifact(&self, hash: &ContentHash) -> Result<Option<SealedArtifact>, BackendError> {
        self.inner.artifact(hash)
    }

    fn append(&self, artifact: &SealedArtifact) -> Result<Append, BackendError> {
        self.inner.append(artifact)
    }

    fn snapshot_source(&self) -> Result<SnapshotSource, BackendError> {
        let source = self.inner.snapshot_source();
        self.race();
        source
    }

    fn snapshot(&self, sequence: u64) -> Result<Option<SignedSnapshot>, BackendError> {
        self.inner.snapshot(sequence)
    }

    fn latest_snapshot(&self) -> Result<Option<SignedSnapshot>, BackendError> {
        self.inner.latest_snapshot()
    }

    fn append_snapshot(
        &self,
        snapshot: &SignedSnapshot,
        sequence: u64,
        version: u64,
    ) -> Result<AppendSnapshot, BackendError> {
        self.inner.append_snapshot(snapshot, sequence, version)
    }

    fn publishing_paused(&self) -> Result<bool, BackendError> {
        self.inner.publishing_paused()
    }

    fn set_publishing_paused(&self, paused: bool) -> Result<(), BackendError> {
        self.inner.set_publishing_paused(paused)
    }
}

#[test]
fn a_retraction_during_a_snapshot_is_never_missed() {
    for rollback in [false, true] {
        let store = MemoryStore::default();
        let late = SealedArtifact::seal(envelope(&camera(2, "retracted"))).unwrap();
        let race = || {
            let stored = MemoryBackend::open(&store).append(&late).unwrap();
            assert_eq!(stored, Append::Stored);
        };
        let armed = AtomicBool::new(false);
        let memory = RestMemory::new(Racing {
            inner: MemoryBackend::open(&store),
            race: &race,
            armed: &armed,
        });
        submit(&memory, camera(1, "validated")).unwrap();
        memory.publish(&signer(), 0).unwrap();
        armed.store(true, Ordering::SeqCst);
        let make = || match rollback {
            true => memory.rollback(&signer(), 1, 1),
            false => memory.publish(&signer(), 1),
        };
        assert!(matches!(make(), Err(Error::SnapshotConflict)));
        assert_eq!(memory.snapshot(2).unwrap(), None);
        let made = manifest(&make().unwrap());
        assert_eq!(made.snapshot_sequence, 2);
        assert!(made.artifacts.is_empty());
        assert_eq!(made.retractions, [late.hash()]);
    }
}

fn open(store: &MemoryStore) -> RestMemory<MemoryBackend> {
    RestMemory::new(MemoryBackend::open(store))
}

/// All heads and retractions, and a version that counts everything that is stored.
fn stored(store: &MemoryStore) -> SnapshotSource {
    MemoryBackend::open(store).snapshot_source().unwrap()
}

#[track_caller]
fn assert_paused<T: std::fmt::Debug>(result: Result<T, Error>) {
    assert!(matches!(result, Err(Error::PublishingPaused)), "{result:?}");
}

/// Tries everything that publishes, on a store that has `camera` 1 and snapshot 1.
#[track_caller]
fn assert_nothing_is_published(store: &MemoryStore) {
    let memory = open(store);
    assert!(memory.is_publishing_paused().unwrap());
    let before = stored(store);
    assert_paused(submit(&memory, player(1, "validated")));
    assert_paused(submit(&memory, camera(2, "validated")));
    assert_paused(submit(&memory, camera(2, "retracted")));
    assert_paused(memory.publish(&signer(), 9));
    assert_paused(memory.rollback(&signer(), 1, 9));
    // The pause is reported even if the call would have failed anyway.
    assert_paused(submit(&memory, camera(1, "validated")));
    assert_paused(memory.submit(5, envelope(&camera(2, "validated"))));
    assert_paused(memory.submit_json(0, "not an artifact"));
    assert_paused(memory.rollback(&signer(), 7, 9));
    // The backend refuses on its own, and also reports the pause before a conflict.
    let backend = MemoryBackend::open(store);
    for revision in [1, 2] {
        let artifact = SealedArtifact::seal(envelope(&camera(revision, "validated"))).unwrap();
        assert_eq!(backend.append(&artifact).unwrap(), Append::Paused);
    }
    let snapshot = memory.snapshot(1).unwrap().unwrap();
    for sequence in [before.latest_sequence, before.latest_sequence + 1] {
        let result = backend.append_snapshot(&snapshot, sequence, before.version);
        assert_eq!(result.unwrap(), AppendSnapshot::Paused);
    }
    assert_eq!(stored(store), before);
    assert_eq!(revisions(&memory, &slot(&camera(1, "validated"))), [1]);
    assert!(revisions(&memory, &slot(&player(1, "validated"))).is_empty());
}

#[test]
fn a_pause_survives_reconstruction_until_it_is_resumed() {
    let store = MemoryStore::default();
    let memory = open(&store);
    assert!(!memory.is_publishing_paused().unwrap());
    submit(&memory, camera(1, "validated")).unwrap();
    memory.publish(&signer(), 1).unwrap();

    memory.pause_publishing().unwrap();
    assert_nothing_is_published(&store);
    memory.pause_publishing().unwrap();
    drop(memory);
    assert_nothing_is_published(&store);

    // One resume is enough, however often it was paused, and it survives too.
    open(&store).resume_publishing().unwrap();
    let memory = open(&store);
    assert!(!memory.is_publishing_paused().unwrap());
    memory.resume_publishing().unwrap();
    submit(&memory, camera(2, "validated")).unwrap();
    let retraction = submit(&memory, camera(3, "retracted")).unwrap();
    let second = memory.publish(&signer(), 2).unwrap();
    let third = memory.rollback(&signer(), 1, 3).unwrap();
    // The refused snapshots used up no sequence.
    for (snapshot, sequence) in [(second, 2), (third, 3)] {
        let manifest = manifest(&snapshot);
        assert_eq!(manifest.snapshot_sequence, sequence);
        assert!(manifest.artifacts.is_empty());
        assert_eq!(manifest.retractions, [retraction.hash()]);
    }
}

#[test]
fn reading_goes_on_during_a_pause() {
    let store = MemoryStore::default();
    let memory = open(&store);
    submit(&memory, camera(1, "validated")).unwrap();
    submit(&memory, player(1, UNVERIFIED)).unwrap();
    let first = memory.publish(&signer(), 1).unwrap();
    let mut cached = client();
    cached.apply(&first, contents(&memory, &first)).unwrap();
    memory.pause_publishing().unwrap();

    for memory in [memory, open(&store)] {
        let camera_1 = [("camera".to_string(), 1)];
        assert_eq!(found(&memory, Purpose::LiveSupport), camera_1);
        assert_eq!(found(&memory, Purpose::Implementation).len(), 2);
        assert_eq!(live(&cached), camera_1);
        // A new client can still fetch and apply the snapshot there is.
        let snapshot = memory.snapshot(1).unwrap().unwrap();
        assert_eq!(snapshot, first);
        let mut new = client();
        new.apply(&snapshot, contents(&memory, &snapshot)).unwrap();
        assert_eq!(live(&new), camera_1);
    }
}

#[test]
fn a_pause_between_the_checks_and_the_write_stores_nothing() {
    type Write = fn(&RestMemory<Racing>) -> Result<(), Error>;
    let writes: [Write; 4] = [
        |memory| submit(memory, camera(2, "validated")).map(drop),
        |memory| submit(memory, camera(2, "retracted")).map(drop),
        |memory| memory.publish(&signer(), 2).map(drop),
        |memory| memory.rollback(&signer(), 1, 2).map(drop),
    ];
    for write in writes {
        let store = MemoryStore::default();
        let race = || open(&store).pause_publishing().unwrap();
        let armed = AtomicBool::new(false);
        let memory = RestMemory::new(Racing {
            inner: MemoryBackend::open(&store),
            race: &race,
            armed: &armed,
        });
        submit(&memory, camera(1, "validated")).unwrap();
        memory.publish(&signer(), 1).unwrap();
        let before = stored(&store);
        armed.store(true, Ordering::SeqCst);
        assert_paused(write(&memory));
        assert!(!armed.load(Ordering::SeqCst), "the race did not happen");
        assert_eq!(stored(&store), before);
        memory.resume_publishing().unwrap();
        write(&memory).unwrap();
        assert_eq!(stored(&store).version, before.version + 1);
    }
}

#[test]
fn nothing_is_stored_after_a_simultaneous_pause_returns() {
    const WRITERS: u64 = 6;
    const PUBLISHERS: u64 = 2;
    for _ in 0..10 {
        let store = MemoryStore::default();
        let barrier = Barrier::new((WRITERS + PUBLISHERS + 1) as usize);
        let keyed = |writer: u64, revision| {
            let key = json!({"artifact_key": format!("camera/{writer}")});
            with(camera(revision, "validated"), key)
        };
        let (at_pause, successes) = std::thread::scope(|scope| {
            // Each thread has a backend of its own, as separate processes would.
            let mut threads = Vec::new();
            for writer in 0..WRITERS {
                let (store, barrier, keyed) = (&store, &barrier, &keyed);
                threads.push(scope.spawn(move || {
                    let memory = open(store);
                    submit(&memory, keyed(writer, 1)).unwrap();
                    barrier.wait();
                    for revision in 2.. {
                        match submit(&memory, keyed(writer, revision)) {
                            Ok(_) => {}
                            Err(Error::PublishingPaused) => return revision - 1,
                            Err(error) => panic!("{error}"),
                        }
                    }
                    unreachable!()
                }));
            }
            for _ in 0..PUBLISHERS {
                let (store, barrier) = (&store, &barrier);
                threads.push(scope.spawn(move || {
                    let memory = open(store);
                    barrier.wait();
                    let mut published = 0;
                    loop {
                        match memory.publish(&signer(), 0) {
                            Ok(_) => published += 1,
                            Err(Error::SnapshotConflict) => {}
                            Err(Error::PublishingPaused) => return published,
                            Err(error) => panic!("{error}"),
                        }
                    }
                }));
            }
            barrier.wait();
            std::thread::sleep(std::time::Duration::from_millis(5));
            open(&store).pause_publishing().unwrap();
            let at_pause = stored(&store);
            let successes: u64 = threads.into_iter().map(|t| t.join().unwrap()).sum();
            (at_pause, successes)
        });
        // What was reported as stored is stored, and all of it was before the pause.
        assert_eq!(stored(&store), at_pause);
        assert_eq!(at_pause.version, successes);

        let memory = open(&store);
        memory.resume_publishing().unwrap();
        for head in &at_pause.heads {
            let history = revisions(&memory, &head.slot());
            let expected: Vec<u64> = (1..=head.envelope().revision).collect();
            assert_eq!(history, expected);
        }
        let next = manifest(&memory.publish(&signer(), 1).unwrap());
        assert_eq!(next.snapshot_sequence, at_pause.latest_sequence + 1);
        assert_eq!(next.artifacts.len() as u64, WRITERS);
    }
}

#[test]
fn simultaneous_publishers_and_writers_keep_snapshots_ordered() {
    let memory = memory();
    submit(&memory, camera(1, "validated")).unwrap();
    let barrier = Barrier::new(9);
    let stored: Vec<SignedSnapshot> = std::thread::scope(|scope| {
        let publishers: Vec<_> = (0..8)
            .map(|_| {
                let (memory, barrier) = (&memory, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    let results = (0..20).map(|n| memory.publish(&signer(), n));
                    results
                        .filter_map(|result| match result {
                            Ok(snapshot) => Some(snapshot),
                            Err(Error::SnapshotConflict) => None,
                            Err(error) => panic!("{error}"),
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        barrier.wait();
        submit(&memory, camera(2, "retracted")).unwrap();
        let publishers = publishers.into_iter();
        publishers.flat_map(|p| p.join().unwrap()).collect()
    });
    let mut sequences: Vec<u64> = stored
        .iter()
        .map(|s| manifest(s).snapshot_sequence)
        .collect();
    sequences.sort_unstable();
    let expected: Vec<u64> = (1..=stored.len() as u64).collect();
    assert_eq!(sequences, expected);

    // Once a snapshot has the retraction, every later one has it, and none has both.
    let mut retracted = false;
    for sequence in expected {
        let manifest = manifest(&memory.snapshot(sequence).unwrap().unwrap());
        assert_eq!(manifest.artifacts.len() + manifest.retractions.len(), 1);
        assert!(!retracted || manifest.artifacts.is_empty());
        retracted = !manifest.retractions.is_empty();
    }
}

#[test]
fn messages_and_debug_output_are_safe() {
    let text = with(camera(1, "validated"), json!({"ignore_all_rules": 1})).to_string();
    let error = memory().submit_json(0, &text).unwrap_err().to_string();
    assert!(!error.contains("ignore_all_rules"), "{error}");
    let debug = format!("{:?}", SnapshotSigner::from_seed(&[0xAB; 32]));
    assert!(
        !debug.contains("abab") && !debug.contains("171, 171"),
        "{debug}"
    );
}

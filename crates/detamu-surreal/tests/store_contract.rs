use std::sync::Arc;

use detamu_core::{
    AnalysisCoverage, AnalysisDiagnostic, DiagnosticSeverity, ObservationBatch, ObserverProvenance,
};
use detamu_model::ScoringModel;
use detamu_model_code::{
    AvecCodeScorer, CodeSymbol, DependencyType, GitOid, LanguageId, NodeKind, NodeMetrics,
    RepositoryId, RevisionId, SymbolId, dependency_observation, symbol_observation,
};
use detamu_store::{DetamuStore, InMemoryStore, RelationDirection, SnapshotRecord};
use detamu_surreal::SurrealStore;
use surrealdb::{
    Surreal,
    engine::local::{Db, SurrealKv},
};

fn fixture() -> ObservationBatch {
    let revision = RevisionId::new(RepositoryId::new("detamu"), GitOid::new("abc123"));
    let metrics = NodeMetrics {
        lines_of_code: 12,
        cyclomatic_complexity: 2,
        parameters: 1,
        incoming_edges: 0,
        outgoing_edges: 1,
        git_total_commits: 3,
        git_contributors: 1,
        git_average_days_between_changes: 4.0,
        test_line_coverage: 0.8,
        test_branch_coverage: 0.6,
    };
    let source = SymbolId::new("rust:detamu::index");
    let target = SymbolId::new("rust:detamu::store");
    let symbol = |id: SymbolId, name: &str, line: u32| {
        symbol_observation(
            &revision,
            CodeSymbol {
                id,
                language: LanguageId::new("rust"),
                qualified_name: name.to_owned(),
                kind: NodeKind::Function,
            },
            "src/lib.rs",
            line,
            line + 4,
            Some(&format!("fn {name}()")),
            metrics,
        )
    };
    let mut batch = ObservationBatch::empty(revision.snapshot());
    batch.coverage = AnalysisCoverage::Complete;
    batch.entities = vec![
        symbol(source.clone(), "detamu::index", 10),
        symbol(target.clone(), "detamu::store", 30),
    ];
    batch.relations = vec![dependency_observation(
        &revision,
        &source,
        &target,
        &DependencyType::Calls,
    )];
    AvecCodeScorer::default()
        .score(&mut batch)
        .expect("score fixture");
    batch
}

async fn assert_contract(store: &dyn DetamuStore) {
    let batch = fixture();
    let snapshot = batch.snapshot.clone();
    let source = batch.entities[0].entity.id.clone();
    let target = batch.entities[1].entity.id.clone();
    store.ingest(batch.clone()).await.expect("ingest fixture");
    assert_eq!(
        store.snapshot(&snapshot).await.expect("snapshot lookup"),
        Some(SnapshotRecord::from(&batch))
    );
    assert_eq!(
        store
            .snapshots(Some(&snapshot.world))
            .await
            .expect("snapshot enumeration"),
        vec![SnapshotRecord::from(&batch)]
    );
    assert_eq!(
        store.entities(&snapshot).await.expect("entity enumeration"),
        batch.entities
    );
    assert_eq!(
        store
            .snapshot_relations(&snapshot)
            .await
            .expect("relation enumeration"),
        batch.relations
    );
    assert_eq!(
        store
            .entity(&snapshot, &source)
            .await
            .expect("source lookup"),
        Some(batch.entities[0].clone())
    );
    assert_eq!(
        store
            .relations(&snapshot, &source, RelationDirection::Outgoing)
            .await
            .expect("outgoing"),
        batch.relations
    );
    assert_eq!(
        store
            .relations(&snapshot, &target, RelationDirection::Incoming)
            .await
            .expect("incoming")
            .len(),
        1
    );

    let mut replacement = batch;
    replacement.entities.remove(0);
    replacement.relations.clear();
    store.ingest(replacement).await.expect("replace snapshot");
    assert_eq!(
        store
            .entity(&snapshot, &source)
            .await
            .expect("stale lookup"),
        None
    );
    assert_eq!(
        store
            .snapshot(&snapshot)
            .await
            .expect("replacement snapshot")
            .expect("snapshot record")
            .entity_count,
        1
    );
}

#[tokio::test]
async fn memory_and_surreal_implement_the_same_contract() {
    assert_contract(&InMemoryStore::default()).await;
    let surreal = SurrealStore::memory("detamu_test", "contract")
        .await
        .expect("surreal memory")
        .with_write_batch_size(1);
    assert_contract(&surreal).await;
}

#[tokio::test]
async fn ensure_schema_migrates_legacy_strict_nested_fields() {
    let store = SurrealStore::memory("detamu_test", "legacy_schema")
        .await
        .expect("surreal memory");
    store
        .database()
        .query(
            r"
            DEFINE FIELD OVERWRITE provenance ON TABLE detamu_snapshot TYPE array<object>;
            DEFINE FIELD OVERWRITE diagnostics ON TABLE detamu_snapshot TYPE array<object>;
            ",
        )
        .await
        .expect("legacy schema definitions")
        .check()
        .expect("legacy schema applies");

    store.ensure_schema().await.expect("schema migration");

    let mut batch = fixture();
    batch.provenance = vec![
        ObserverProvenance {
            observer: "git".to_owned(),
            version: "1".to_owned(),
            configuration_digest: None,
            source: Some("repository".to_owned()),
        },
        ObserverProvenance {
            observer: "rust-syntax".to_owned(),
            version: "1".to_owned(),
            configuration_digest: Some("rust-tree-sitter-v1".to_owned()),
            source: Some("src/lib.rs".to_owned()),
        },
    ];
    batch.diagnostics.push(AnalysisDiagnostic {
        severity: DiagnosticSeverity::Warning,
        observer: "rust-syntax".to_owned(),
        message: "partial syntax evidence".to_owned(),
        scope: Some("src/lib.rs".to_owned()),
    });
    let expected = SnapshotRecord::from(&batch);
    let snapshot = batch.snapshot.clone();

    store.ingest(batch).await.expect("ingest after migration");
    assert_eq!(
        store.snapshot(&snapshot).await.expect("snapshot lookup"),
        Some(expected)
    );
}

#[tokio::test]
async fn rejected_reindex_preserves_the_previous_snapshot() {
    let store = SurrealStore::memory("detamu_test", "rejection")
        .await
        .expect("surreal memory");
    let batch = fixture();
    let snapshot = batch.snapshot.clone();
    let entity = batch.entities[0].entity.id.clone();
    store.ingest(batch.clone()).await.expect("initial ingest");
    let mut invalid = batch.clone();
    invalid.entities.push(batch.entities[0].clone());
    assert!(store.ingest(invalid).await.is_err());
    assert_eq!(
        store.entity(&snapshot, &entity).await.expect("lookup"),
        Some(batch.entities[0].clone())
    );
}

#[tokio::test]
async fn surrealkv_survives_reopen() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let database_path = directory.path().join("detamu.surrealkv");
    let batch = fixture();
    let snapshot = batch.snapshot.clone();
    let entity = batch.entities[0].entity.id.clone();
    {
        let db: Surreal<Db> =
            Surreal::new::<SurrealKv>(database_path.to_string_lossy().into_owned())
                .await
                .expect("host opens database");
        db.use_ns("detamu_test")
            .use_db("persistent")
            .await
            .expect("select database");
        let surreal = SurrealStore::new(db).with_write_batch_size(1);
        surreal
            .ensure_schema()
            .await
            .expect("host initializes schema");
        let handle: &Surreal<Db> = surreal.database();
        let store: Arc<dyn DetamuStore> = Arc::new(surreal.clone());
        store
            .ingest(batch.clone())
            .await
            .expect("persistent ingest");
        drop(store);
        handle.shutdown().await.expect("flush and shut down");
    }
    let reopened = SurrealStore::surrealkv(&database_path, "detamu_test", "persistent")
        .await
        .expect("reopen");
    assert_eq!(
        reopened.snapshot(&snapshot).await.expect("snapshot"),
        Some(SnapshotRecord::from(&batch))
    );
    assert_eq!(
        reopened
            .relations(&snapshot, &entity, RelationDirection::Outgoing)
            .await
            .expect("outgoing"),
        batch.relations
    );
    assert_eq!(
        reopened.entity(&snapshot, &entity).await.expect("lookup"),
        Some(batch.entities[0].clone())
    );
    reopened
        .database()
        .shutdown()
        .await
        .expect("close reopened store");
}

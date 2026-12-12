//! Native `SurrealDB` storage for Detamu's world-model substrate.

mod schema;

use std::path::Path;

use async_trait::async_trait;
use detamu_core::{
    AnalysisCoverage, CommitMode, EntityId, EntityObservation, ObservationBatch,
    RelationObservation, SnapshotId, SnapshotVersion, WorldId,
};
use detamu_store::{DetamuStore, RelationDirection, SnapshotRecord, StoreError, validate_batch};
use serde_json::{Value, json};
use surrealdb::{
    Connection, Surreal,
    engine::local::{Db, Mem, SurrealKv},
};
use thiserror::Error;

const DEFAULT_WRITE_BATCH_SIZE: usize = 1_000;

#[derive(Debug, Error)]
pub enum SurrealStoreError {
    #[error(transparent)]
    Database(#[from] surrealdb::Error),
    #[error("observation serialization failed: {0}")]
    Serialization(#[from] serde_json::Error),
}

pub struct SurrealStore<C: Connection> {
    db: Surreal<C>,
    write_batch_size: usize,
}

impl<C: Connection> Clone for SurrealStore<C> {
    fn clone(&self) -> Self {
        Self {
            db: self.db.clone(),
            write_batch_size: self.write_batch_size,
        }
    }
}

impl<C: Connection> SurrealStore<C> {
    pub fn new(db: Surreal<C>) -> Self {
        Self {
            db,
            write_batch_size: DEFAULT_WRITE_BATCH_SIZE,
        }
    }

    #[must_use]
    pub fn with_write_batch_size(mut self, size: usize) -> Self {
        self.write_batch_size = size.max(1);
        self
    }

    pub fn database(&self) -> &Surreal<C> {
        &self.db
    }

    /// Defines the generic Detamu schema idempotently.
    ///
    /// # Errors
    ///
    /// Returns an error when the schema cannot be applied.
    pub async fn ensure_schema(&self) -> Result<(), SurrealStoreError> {
        self.db.query(schema::SCHEMA).await?.check()?;
        Ok(())
    }

    async fn ingest_transaction(
        &self,
        mut batch: ObservationBatch,
    ) -> Result<(), SurrealStoreError> {
        let world_id = batch.snapshot.world.as_str().to_owned();
        let snapshot_version = batch.snapshot.version.as_str().to_owned();
        let snapshot = snapshot_row(&batch)?;
        let write_batch_size = self.write_batch_size;
        let transaction = self.db.clone().begin().await?;
        let result = async {
            transaction.query("DELETE detamu_relation_observation WHERE world_id = $world_id AND snapshot_version = $snapshot_version").bind(("world_id", world_id.clone())).bind(("snapshot_version", snapshot_version.clone())).await?.check()?;
            transaction.query("DELETE detamu_entity_observation WHERE world_id = $world_id AND snapshot_version = $snapshot_version").bind(("world_id", world_id.clone())).bind(("snapshot_version", snapshot_version.clone())).await?.check()?;
            transaction.query("DELETE detamu_snapshot WHERE world_id = $world_id AND snapshot_version = $snapshot_version").bind(("world_id", world_id)).bind(("snapshot_version", snapshot_version)).await?.check()?;
            while !batch.entities.is_empty() {
                let count = write_batch_size.min(batch.entities.len());
                let rows = batch
                    .entities
                    .drain(..count)
                    .map(|observation| entity_row(&observation))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(WriteError::Serialization)?;
                transaction
                    .query("INSERT INTO detamu_entity_observation $rows")
                    .bind(("rows", rows))
                    .await?
                    .check()?;
            }
            while !batch.relations.is_empty() {
                let count = write_batch_size.min(batch.relations.len());
                let rows = batch
                    .relations
                    .drain(..count)
                    .map(|observation| relation_row(&observation))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(WriteError::Serialization)?;
                transaction
                    .query("INSERT INTO detamu_relation_observation $rows")
                    .bind(("rows", rows))
                    .await?
                    .check()?;
            }
            transaction
                .query("INSERT INTO detamu_snapshot $row")
                .bind(("row", snapshot))
                .await?
                .check()?;
            Ok::<(), WriteError>(())
        }
        .await;
        match result {
            Ok(()) => {
                transaction.commit().await?;
                Ok(())
            }
            Err(error) => {
                let _ = transaction.cancel().await;
                Err(error.into())
            }
        }
    }
}

enum WriteError {
    Database(surrealdb::Error),
    Serialization(serde_json::Error),
}

impl From<surrealdb::Error> for WriteError {
    fn from(error: surrealdb::Error) -> Self {
        Self::Database(error)
    }
}

impl From<WriteError> for SurrealStoreError {
    fn from(error: WriteError) -> Self {
        match error {
            WriteError::Database(error) => Self::Database(error),
            WriteError::Serialization(error) => Self::Serialization(error),
        }
    }
}

impl SurrealStore<Db> {
    /// Creates an isolated in-memory store with the Detamu schema.
    ///
    /// # Errors
    ///
    /// Returns an error when the embedded database cannot start or initialize.
    pub async fn memory(namespace: &str, database: &str) -> Result<Self, SurrealStoreError> {
        let db = Surreal::new::<Mem>(()).await?;
        db.use_ns(namespace).use_db(database).await?;
        let store = Self::new(db);
        store.ensure_schema().await?;
        Ok(store)
    }

    /// Opens a persistent embedded `SurrealKV` store with the Detamu schema.
    ///
    /// # Errors
    ///
    /// Returns an error when the database cannot open or initialize.
    pub async fn surrealkv(
        path: impl AsRef<Path>,
        namespace: &str,
        database: &str,
    ) -> Result<Self, SurrealStoreError> {
        // String endpoints interpret `?` as datastore options in SurrealDB 4.
        let db = Surreal::new::<SurrealKv>(path.as_ref()).await?;
        db.use_ns(namespace).use_db(database).await?;
        let store = Self::new(db);
        store.ensure_schema().await?;
        Ok(store)
    }
}

#[async_trait]
impl<C> DetamuStore for SurrealStore<C>
where
    C: Connection + Send + Sync + 'static,
{
    async fn ingest(&self, batch: ObservationBatch) -> Result<(), StoreError> {
        validate_batch(&batch)?;
        self.ingest_transaction(batch)
            .await
            .map_err(|error| StoreError::Backend(error.to_string()))
    }

    async fn entity(
        &self,
        snapshot: &SnapshotId,
        entity: &EntityId,
    ) -> Result<Option<EntityObservation>, StoreError> {
        let mut response = self.db.query("SELECT payload FROM detamu_entity_observation WHERE world_id = $world_id AND snapshot_version = $snapshot_version AND entity_id = $entity_id LIMIT 1")
            .bind(("world_id", snapshot.world.as_str().to_owned())).bind(("snapshot_version", snapshot.version.as_str().to_owned())).bind(("entity_id", entity.as_str().to_owned())).await.map_err(backend)?;
        let rows: Vec<Value> = response.take(0).map_err(backend)?;
        rows.into_iter()
            .next()
            .and_then(|row| row.get("payload").cloned())
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| StoreError::Backend(error.to_string()))
    }

    async fn relations(
        &self,
        snapshot: &SnapshotId,
        entity: &EntityId,
        direction: RelationDirection,
    ) -> Result<Vec<RelationObservation>, StoreError> {
        let endpoint_filter = match direction {
            RelationDirection::Incoming => "to_entity_id = $entity_id",
            RelationDirection::Outgoing => "from_entity_id = $entity_id",
            RelationDirection::Both => "(from_entity_id = $entity_id OR to_entity_id = $entity_id)",
        };
        let query = format!(
            "SELECT payload FROM detamu_relation_observation WHERE world_id = $world_id AND snapshot_version = $snapshot_version AND {endpoint_filter}"
        );
        let mut response = self
            .db
            .query(query)
            .bind(("world_id", snapshot.world.as_str().to_owned()))
            .bind(("snapshot_version", snapshot.version.as_str().to_owned()))
            .bind(("entity_id", entity.as_str().to_owned()))
            .await
            .map_err(backend)?;
        let rows: Vec<Value> = response.take(0).map_err(backend)?;
        rows.into_iter()
            .filter_map(|row| row.get("payload").cloned())
            .map(|payload| {
                serde_json::from_value(payload)
                    .map_err(|error| StoreError::Backend(error.to_string()))
            })
            .collect()
    }

    async fn snapshot(&self, snapshot: &SnapshotId) -> Result<Option<SnapshotRecord>, StoreError> {
        let mut response = self.db.query("SELECT * OMIT id, committed_at FROM detamu_snapshot WHERE world_id = $world_id AND snapshot_version = $snapshot_version LIMIT 1")
            .bind(("world_id", snapshot.world.as_str().to_owned()))
            .bind(("snapshot_version", snapshot.version.as_str().to_owned()))
            .await
            .map_err(backend)?;
        let rows: Vec<Value> = response.take(0).map_err(backend)?;
        rows.first().map(snapshot_record).transpose()
    }

    async fn snapshots(&self, world: Option<&WorldId>) -> Result<Vec<SnapshotRecord>, StoreError> {
        let mut response = if let Some(world) = world {
            self.db
                .query("SELECT * OMIT id, committed_at FROM detamu_snapshot WHERE world_id = $world_id")
                .bind(("world_id", world.as_str().to_owned()))
                .await
        } else {
            self.db
                .query("SELECT * OMIT id, committed_at FROM detamu_snapshot")
                .await
        }
        .map_err(backend)?;
        let rows: Vec<Value> = response.take(0).map_err(backend)?;
        let mut snapshots = rows
            .iter()
            .map(snapshot_record)
            .collect::<Result<Vec<_>, _>>()?;
        snapshots.sort_by(|left, right| {
            left.snapshot
                .world
                .as_str()
                .cmp(right.snapshot.world.as_str())
                .then_with(|| {
                    left.snapshot
                        .version
                        .as_str()
                        .cmp(right.snapshot.version.as_str())
                })
        });
        Ok(snapshots)
    }

    async fn entities(&self, snapshot: &SnapshotId) -> Result<Vec<EntityObservation>, StoreError> {
        let mut response = self
            .db
            .query("SELECT payload FROM detamu_entity_observation WHERE world_id = $world_id AND snapshot_version = $snapshot_version")
            .bind(("world_id", snapshot.world.as_str().to_owned()))
            .bind(("snapshot_version", snapshot.version.as_str().to_owned()))
            .await
            .map_err(backend)?;
        let rows: Vec<Value> = response.take(0).map_err(backend)?;
        let mut entities = payloads(rows)?;
        entities.sort_by(|left: &EntityObservation, right| {
            left.entity.id.as_str().cmp(right.entity.id.as_str())
        });
        Ok(entities)
    }

    async fn snapshot_relations(
        &self,
        snapshot: &SnapshotId,
    ) -> Result<Vec<RelationObservation>, StoreError> {
        let mut response = self
            .db
            .query("SELECT payload FROM detamu_relation_observation WHERE world_id = $world_id AND snapshot_version = $snapshot_version")
            .bind(("world_id", snapshot.world.as_str().to_owned()))
            .bind(("snapshot_version", snapshot.version.as_str().to_owned()))
            .await
            .map_err(backend)?;
        let rows: Vec<Value> = response.take(0).map_err(backend)?;
        let mut relations = payloads(rows)?;
        relations.sort_by(|left: &RelationObservation, right| {
            left.relation.id.as_str().cmp(right.relation.id.as_str())
        });
        Ok(relations)
    }
}

#[allow(clippy::needless_pass_by_value)]
fn backend(error: surrealdb::Error) -> StoreError {
    StoreError::Backend(error.to_string())
}

fn payloads<T: serde::de::DeserializeOwned>(rows: Vec<Value>) -> Result<Vec<T>, StoreError> {
    rows.into_iter()
        .filter_map(|row| row.get("payload").cloned())
        .map(|payload| {
            serde_json::from_value(payload).map_err(|error| StoreError::Backend(error.to_string()))
        })
        .collect()
}

fn snapshot_record(row: &Value) -> Result<SnapshotRecord, StoreError> {
    let field = |name: &str| {
        row.get(name)
            .ok_or_else(|| StoreError::Backend(format!("snapshot row lacks {name}")))
    };
    let string = |name: &str| {
        field(name)?
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| StoreError::Backend(format!("snapshot {name} is not a string")))
    };
    let commit_mode = match string("commit_mode")?.as_str() {
        "replace_snapshot" => CommitMode::ReplaceSnapshot,
        value => {
            return Err(StoreError::Backend(format!(
                "unknown snapshot commit mode: {value}"
            )));
        }
    };
    let coverage = match string("coverage")?.as_str() {
        "complete" => AnalysisCoverage::Complete,
        "partial" => AnalysisCoverage::Partial,
        "unavailable" => AnalysisCoverage::Unavailable,
        value => {
            return Err(StoreError::Backend(format!(
                "unknown snapshot coverage: {value}"
            )));
        }
    };
    let count = |name: &str| {
        field(name)?
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| StoreError::Backend(format!("snapshot {name} is not a count")))
    };
    Ok(SnapshotRecord {
        snapshot: SnapshotId::new(
            WorldId::new(string("world_id")?),
            SnapshotVersion::new(string("snapshot_version")?),
        ),
        commit_mode,
        coverage,
        provenance: serde_json::from_value(field("provenance")?.clone())
            .map_err(|error| StoreError::Backend(error.to_string()))?,
        diagnostics: serde_json::from_value(field("diagnostics")?.clone())
            .map_err(|error| StoreError::Backend(error.to_string()))?,
        entity_count: count("entity_count")?,
        relation_count: count("relation_count")?,
    })
}

fn entity_row(observation: &EntityObservation) -> Result<Value, serde_json::Error> {
    Ok(json!({
        "world_id": observation.snapshot.world.as_str(), "snapshot_version": observation.snapshot.version.as_str(),
        "entity_id": observation.entity.id.as_str(), "model_id": observation.entity.model.as_str(),
        "entity_kind": observation.entity.kind, "label": observation.entity.label,
        "payload": serde_json::to_value(observation)?,
    }))
}

fn relation_row(observation: &RelationObservation) -> Result<Value, serde_json::Error> {
    Ok(json!({
        "world_id": observation.snapshot.world.as_str(), "snapshot_version": observation.snapshot.version.as_str(),
        "relation_id": observation.relation.id.as_str(), "model_id": observation.relation.model.as_str(),
        "relation_kind": observation.relation.kind, "from_entity_id": observation.relation.from.as_str(),
        "to_entity_id": observation.relation.to.as_str(), "weight": observation.weight,
        "payload": serde_json::to_value(observation)?,
    }))
}

fn snapshot_row(batch: &ObservationBatch) -> Result<Value, serde_json::Error> {
    Ok(json!({
        "world_id": batch.snapshot.world.as_str(), "snapshot_version": batch.snapshot.version.as_str(),
        "commit_mode": commit_mode(batch.commit_mode), "coverage": coverage(batch.coverage),
        "provenance": serde_json::to_value(&batch.provenance)?, "diagnostics": serde_json::to_value(&batch.diagnostics)?,
        "entity_count": batch.entities.len(), "relation_count": batch.relations.len(),
    }))
}

fn commit_mode(mode: CommitMode) -> &'static str {
    match mode {
        CommitMode::ReplaceSnapshot => "replace_snapshot",
    }
}
fn coverage(value: AnalysisCoverage) -> &'static str {
    match value {
        AnalysisCoverage::Complete => "complete",
        AnalysisCoverage::Partial => "partial",
        AnalysisCoverage::Unavailable => "unavailable",
    }
}

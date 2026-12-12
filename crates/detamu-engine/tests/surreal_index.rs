use std::{fs, process::Command, sync::Arc};

use detamu_language::LanguagePack;
use detamu_language_rust::RustLanguagePack;
use detamu_model::SourceRequest;
use detamu_model_code::AvecCodeScorer;
use detamu_query_code::{CodeEntityFilter, CodeQuery};
use detamu_sdk::Detamu;
use detamu_source_git::{GitRepositoryAnalyzer, GitRepositorySource};
use detamu_store::DetamuStore;
use detamu_surreal::SurrealStore;

#[tokio::test]
async fn rust_index_is_queryable_in_memory_and_after_reopen()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    fs::create_dir(&repo)?;
    fs::write(repo.join("lib.rs"), "pub fn probe() -> usize { 41 }\n")?;
    for args in [
        &["init", "-q"][..],
        &["add", "lib.rs"],
        &["commit", "--no-gpg-sign", "-qm", "fixture"],
    ] {
        let status = Command::new("git")
            .current_dir(&repo)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .status()?;
        assert!(status.success(), "git {args:?}");
    }
    let request = SourceRequest {
        locator: repo.to_string_lossy().into_owned(),
        version: None,
    };
    // On Unix a question mark is a valid filename character, not an SDK option.
    let path = temp
        .path()
        .join(if cfg!(unix) { "db?literal" } else { "db" });
    for persistent in [false, true] {
        let mut store = if persistent {
            SurrealStore::surrealkv(&path, "test", "index").await?
        } else {
            SurrealStore::memory("test", "index").await?
        };
        let rust = RustLanguagePack::new(Arc::new(GitRepositorySource));
        let report = Detamu::builder(Arc::new(store.clone()))
            .analyzer(Arc::new(GitRepositoryAnalyzer))
            .analyzers(rust.analyzers())
            .scoring_model(Arc::new(AvecCodeScorer::default()))
            .build()
            .index_source(&GitRepositorySource, &request)
            .await?;
        if persistent {
            store.database().shutdown().await?;
            drop(store);
            assert!(path.is_dir());
            store = SurrealStore::surrealkv(&path, "test", "index").await?;
        }
        let shared: Arc<dyn DetamuStore> = Arc::new(store.clone());
        let hits = CodeQuery::new(shared)
            .find(
                &report.snapshot,
                &CodeEntityFilter {
                    kind: Some("function".into()),
                    name_contains: Some("probe".into()),
                    language: Some("rust".into()),
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(hits.len(), 1);
        store.database().shutdown().await?;
    }
    Ok(())
}

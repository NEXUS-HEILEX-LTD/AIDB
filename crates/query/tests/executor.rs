//! End-to-end tests of the query executor over a real memory store

use std::sync::Arc;

use async_trait::async_trait;
use tempfile::TempDir;

use aidb_core::{
    Agent, AgentId, CapabilityToken, Edge, MemoryId, MemoryObject, OrgId, ScopeId, TeamId, Vector,
};
use aidb_memory::{MemoryLayer, MemoryStoreConfig};
use aidb_query::{ExecutionPlan, MemoryScanPlan, QueryExecutor, TextEmbedder, VectorSearchPlan};

async fn layer(dir: &TempDir) -> Arc<MemoryLayer> {
    let config = MemoryStoreConfig::new(dir.path()).with_dimensions(4);
    Arc::new(MemoryLayer::with_config(config).await.unwrap())
}

/// 20 global memories with metadata n = 0..19, kind odd/even, one second apart
async fn numbered(memory: &MemoryLayer) -> chrono::DateTime<chrono::Utc> {
    let base = chrono::Utc::now() - chrono::Duration::hours(1);
    for n in 0..20 {
        let kind = if n % 2 == 1 { "odd" } else { "even" };
        let mut object =
            MemoryObject::text(ScopeId::global(), AgentId::new(), format!("number {}", n))
                .with_metadata(serde_json::json!({"n": n, "kind": kind}));
        object.created_at = base + chrono::Duration::seconds(n);
        memory.remember(object).await.unwrap();
    }
    base
}

fn numbers(results: &[MemoryObject]) -> Vec<i64> {
    results
        .iter()
        .map(|m| m.metadata["n"].as_i64().unwrap())
        .collect()
}

#[tokio::test]
async fn test_filters_and_order_apply_before_limit() {
    let dir = TempDir::new().unwrap();
    let memory = layer(&dir).await;
    numbered(&memory).await;
    let executor = QueryExecutor::new(Arc::clone(&memory));
    let root = CapabilityToken::root();

    let results = executor
        .execute(
            "SELECT * FROM memories WHERE kind = 'odd' ORDER BY created_at DESC LIMIT 3",
            &root,
        )
        .await
        .unwrap();
    assert_eq!(numbers(&results), vec![19, 17, 15]);

    let results = executor
        .execute(
            "SELECT * FROM memories WHERE kind = 'even' ORDER BY created_at LIMIT 2 OFFSET 3",
            &root,
        )
        .await
        .unwrap();
    assert_eq!(numbers(&results), vec![6, 8]);
}

#[tokio::test]
async fn test_in_or_not_and_parentheses() {
    let dir = TempDir::new().unwrap();
    let memory = layer(&dir).await;
    numbered(&memory).await;
    let executor = QueryExecutor::new(Arc::clone(&memory));
    let root = CapabilityToken::root();
    let run = |query: &'static str| {
        let executor = &executor;
        let root = &root;
        async move {
            let mut found = numbers(&executor.execute(query, root).await.unwrap());
            found.sort();
            found
        }
    };

    assert_eq!(
        run("SELECT * FROM memories WHERE n IN (1, 2, 3)").await,
        vec![1, 2, 3]
    );
    assert_eq!(
        run("SELECT * FROM memories WHERE n = 1 OR n = 5").await,
        vec![1, 5]
    );
    assert_eq!(
        run("SELECT * FROM memories WHERE NOT kind = 'odd' AND n < 6").await,
        vec![0, 2, 4]
    );
    assert_eq!(
        run("SELECT * FROM memories WHERE (n = 1 OR n = 2) AND kind = 'odd'").await,
        vec![1]
    );
    assert_eq!(
        run("SELECT * FROM memories WHERE n NOT IN (0, 1, 2) AND n <= 4").await,
        vec![3, 4]
    );
    assert_eq!(
        run("SELECT * FROM memories WHERE CONTAINS(content, 'number 1') AND n < 12").await,
        vec![1, 10, 11]
    );
}

#[tokio::test]
async fn test_timestamp_comparisons() {
    let dir = TempDir::new().unwrap();
    let memory = layer(&dir).await;
    let base = numbered(&memory).await;
    let executor = QueryExecutor::new(Arc::clone(&memory));
    let root = CapabilityToken::root();

    let since = (base + chrono::Duration::seconds(15)).to_rfc3339();
    let query = format!("SELECT * FROM memories WHERE created_at >= '{}'", since);
    assert_eq!(executor.execute(&query, &root).await.unwrap().len(), 5);

    // Unix seconds work too
    let before = (base + chrono::Duration::seconds(3)).timestamp();
    let query = format!("SELECT * FROM memories WHERE created_at < {}", before);
    assert_eq!(executor.execute(&query, &root).await.unwrap().len(), 3);
}

#[tokio::test]
async fn test_named_scopes_follow_the_callers_chain() {
    let dir = TempDir::new().unwrap();
    let memory = layer(&dir).await;
    let (private, team, org, other) = (
        ScopeId::new(),
        ScopeId::new(),
        ScopeId::new(),
        ScopeId::new(),
    );
    for (scope, text) in [
        (private, "mine"),
        (team, "team note"),
        (org, "org note"),
        (ScopeId::global(), "global note"),
        (other, "someone else's"),
    ] {
        memory
            .remember(MemoryObject::text(scope, AgentId::new(), text))
            .await
            .unwrap();
    }
    let agent = Agent::new(OrgId::new(), TeamId::new(), "member", private);
    let token = CapabilityToken::new(&agent, team, org);
    let executor = QueryExecutor::new(Arc::clone(&memory));
    let texts = |results: Vec<MemoryObject>| {
        let mut texts: Vec<String> = results
            .iter()
            .map(|m| m.as_text().unwrap().to_string())
            .collect();
        texts.sort();
        texts
    };

    let run = |query: &'static str| executor.execute(query, &token);
    assert_eq!(
        texts(
            run("SELECT * FROM memories WHERE scope = 'private'")
                .await
                .unwrap()
        ),
        vec!["mine"]
    );
    assert_eq!(
        texts(
            run("SELECT * FROM memories WHERE scope IN ('team', 'org')")
                .await
                .unwrap()
        ),
        vec!["org note", "team note"]
    );
    assert_eq!(
        texts(
            run("SELECT * FROM memories WHERE scope = 'global'")
                .await
                .unwrap()
        ),
        vec!["global note"]
    );
    assert_eq!(
        texts(
            run("SELECT * FROM memories WHERE scope = 'team' OR scope = 'private'")
                .await
                .unwrap()
        ),
        vec!["mine", "team note"]
    );
    // Without a scope condition: everything the chain can read, nothing else
    assert_eq!(texts(run("SELECT * FROM memories").await.unwrap()).len(), 4);
    // Naming a scope outside the chain is refused, not answered
    let query = format!("SELECT * FROM memories WHERE scope = '{}'", other);
    let err = executor.execute(&query, &token).await.unwrap_err();
    assert!(err.to_string().contains("ccess"), "{}", err);
    // An unknown scope name is a syntax error
    assert!(run("SELECT * FROM memories WHERE scope = 'nowhere'")
        .await
        .is_err());

    // An agent outside any team has no "team"
    let loner = Agent::new(OrgId::new(), TeamId::new(), "loner", ScopeId::new());
    let loner_token = CapabilityToken {
        scope_chain: aidb_core::ScopeChain::new(Some(loner.private_scope_id), None, None),
        ..CapabilityToken::new(&loner, team, org)
    };
    assert!(executor
        .execute("SELECT * FROM memories WHERE scope = 'team'", &loner_token)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn test_follow_respects_direction_and_depth() {
    let dir = TempDir::new().unwrap();
    let memory = layer(&dir).await;
    let store = |text: &'static str, targets: Vec<MemoryId>| {
        let memory = Arc::clone(&memory);
        async move {
            let mut object = MemoryObject::text(ScopeId::global(), AgentId::new(), text);
            object.relations = targets.into_iter().map(|t| Edge::new("next", t)).collect();
            memory.remember(object).await.unwrap()
        }
    };
    // a -> b -> c, and a -other-> d
    let c = store("c", vec![]).await;
    let b = store("b", vec![c]).await;
    let d = store("d", vec![]).await;
    let a = {
        let mut object = MemoryObject::text(ScopeId::global(), AgentId::new(), "a");
        object.relations = vec![Edge::new("next", b), Edge::new("other", d)];
        memory.remember(object).await.unwrap()
    };
    let executor = QueryExecutor::new(Arc::clone(&memory));
    let root = CapabilityToken::root();
    let follow = |from: MemoryId, rest: &str| format!("FOLLOW 'next' FROM {} {}", from, rest);
    let texts = |results: Vec<MemoryObject>| {
        let mut texts: Vec<String> = results
            .iter()
            .map(|m| m.as_text().unwrap().to_string())
            .collect();
        texts.sort();
        texts
    };

    let out = executor
        .execute(&follow(b, "DIRECTION OUTGOING"), &root)
        .await
        .unwrap();
    assert_eq!(texts(out), vec!["c"]);
    let incoming = executor
        .execute(&follow(b, "DIRECTION INCOMING"), &root)
        .await
        .unwrap();
    assert_eq!(texts(incoming), vec!["a"]);
    let both = executor
        .execute(&follow(b, "DIRECTION BOTH"), &root)
        .await
        .unwrap();
    assert_eq!(texts(both), vec!["a", "c"]);
    let deep = executor
        .execute(&follow(a, "DEPTH 2"), &root)
        .await
        .unwrap();
    assert_eq!(texts(deep), vec!["b", "c"], "only 'next' edges");
    let shallow = executor
        .execute(&follow(a, "DEPTH 1"), &root)
        .await
        .unwrap();
    assert_eq!(texts(shallow), vec!["b"]);
    let filtered = executor
        .execute(&follow(a, "DEPTH 2 WHERE content = 'c'"), &root)
        .await
        .unwrap();
    assert_eq!(texts(filtered), vec!["c"]);
}

/// Embeds text that mentions "budget" along one axis and anything else along another
struct KeywordEmbedder;

#[async_trait]
impl TextEmbedder for KeywordEmbedder {
    async fn embed(&self, text: &str) -> Result<Vec<f32>, String> {
        Ok(if text.contains("budget") {
            vec![1.0, 0.0, 0.0, 0.0]
        } else {
            vec![0.0, 1.0, 0.0, 0.0]
        })
    }
}

#[tokio::test]
async fn test_similar_to_uses_the_embedder() {
    let dir = TempDir::new().unwrap();
    let memory = layer(&dir).await;
    for (text, vector) in [
        ("Q3 budget review", vec![0.99, 0.1, 0.0, 0.0]),
        ("Lunch menu", vec![0.0, 1.0, 0.0, 0.0]),
    ] {
        let mut object = MemoryObject::text(ScopeId::global(), AgentId::new(), text);
        object.embeddings = vec![Vector::new(vector)];
        memory.remember(object).await.unwrap();
    }
    let root = CapabilityToken::root();
    let query = "SELECT * FROM memories WHERE SIMILAR_TO(content, 'budget plans', threshold=0.9)";

    // Without an embedder this is an error, not a silent keyword search
    let plain = QueryExecutor::new(Arc::clone(&memory));
    let err = plain.execute(query, &root).await.unwrap_err();
    assert!(err.to_string().contains("embedding provider"), "{}", err);

    let executor = QueryExecutor::with_embedder(Arc::clone(&memory), Arc::new(KeywordEmbedder));
    let results = executor.execute(query, &root).await.unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].as_text(), Some("Q3 budget review"));
}

#[tokio::test]
async fn test_huge_hand_built_limits_do_not_overflow() {
    let dir = TempDir::new().unwrap();
    let memory = layer(&dir).await;
    numbered(&memory).await;
    for (text, vector) in [
        ("Q3 budget review", vec![0.99, 0.1, 0.0, 0.0]),
        ("Lunch menu", vec![0.0, 1.0, 0.0, 0.0]),
    ] {
        let mut object = MemoryObject::text(ScopeId::global(), AgentId::new(), text);
        object.embeddings = vec![Vector::new(vector)];
        memory.remember(object).await.unwrap();
    }
    let executor = QueryExecutor::with_embedder(Arc::clone(&memory), Arc::new(KeywordEmbedder));
    let root = CapabilityToken::root();

    // Plans built in code bypass the parser's LIMIT and OFFSET caps
    let everything = ExecutionPlan::MemoryScan(MemoryScanPlan {
        limit: usize::MAX,
        ..Default::default()
    });
    let results = executor.execute_plan(&everything, &root).await.unwrap();
    assert_eq!(results.len(), 22);

    let past_the_end = ExecutionPlan::MemoryScan(MemoryScanPlan {
        limit: usize::MAX,
        offset: usize::MAX,
        ..Default::default()
    });
    let results = executor.execute_plan(&past_the_end, &root).await.unwrap();
    assert!(results.is_empty());

    let mut search = VectorSearchPlan::new("budget plans", 0.9);
    search.limit = usize::MAX;
    let results = executor
        .execute_plan(&ExecutionPlan::VectorSearch(search), &root)
        .await
        .unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].as_text(), Some("Q3 budget review"));
}

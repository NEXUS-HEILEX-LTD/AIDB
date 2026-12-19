# Developer guide

How to use AIDB's Rust crates in your own program. To work on AIDB itself, start with
[CONTRIBUTING.md](../CONTRIBUTING.md); [ARCHITECTURE.md](ARCHITECTURE.md) explains how the
parts fit together.

The examples on this page are compiled and run by the test suite.

## Setup

The crates aren't on crates.io yet, so depend on the repository:

```toml
[dependencies]
aidb-core = { git = "https://github.com/NEXUS-HEILEX-LTD/AIDB" }
aidb-memory = { git = "https://github.com/NEXUS-HEILEX-LTD/AIDB" }
aidb-embedding = { git = "https://github.com/NEXUS-HEILEX-LTD/AIDB" }  # search by meaning
aidb-query = { git = "https://github.com/NEXUS-HEILEX-LTD/AIDB" }      # MemQL
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

The examples also use `chrono`, `serde_json`, `uuid` and `tempfile`. RocksDB is compiled from
source, so you need the C++ toolchain and clang listed in
[CONTRIBUTING.md](../CONTRIBUTING.md#development-setup).

## Storing and finding memories

```rust
use aidb_core::{CapabilityToken, MemoryBuilder, MemoryContent, ScopeId};
use aidb_memory::{MemoryLayer, MemoryQuery};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // A throwaway store. MemoryLayer::with_data_dir("./data") keeps the data.
    let layer = MemoryLayer::new().await?;
    let token = CapabilityToken::root(); // holds every capability

    let memory = MemoryBuilder::new(ScopeId::global(), token.agent_id)
        .text("The user prefers dark mode")
        .metadata(serde_json::json!({"source": "settings"}))
        .ttl(chrono::Duration::days(30)) // optional: expires after 30 days
        .build();
    let id = layer.remember_as(&token, memory).await?;

    // Keyword search
    let found = layer.recall(&token, MemoryQuery::text("dark mode")).await?;
    assert_eq!(found[0].id, id);

    // Update: the new version must be one higher than the stored one
    let mut memory = layer.get(&token, id).await?.expect("stored above");
    memory.content = MemoryContent::Text("The user prefers light mode".to_string());
    memory.version += 1;
    layer.update(&token, memory).await?;

    // Delete: the memory disappears from searches now and is purged after 30 days
    layer.forget(&token, id).await?;
    let found = layer.recall(&token, MemoryQuery::text("light mode")).await?;
    assert!(found.is_empty());
    Ok(())
}
```

## Scopes and agents

An agent reads its own scope and the ones above it, and nothing else:

```rust
use aidb_core::{Agent, Capability, CapabilityToken, MemoryBuilder, OrgId, Scope, TeamId};
use aidb_memory::{MemoryLayer, MemoryQuery};
use uuid::Uuid;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let layer = MemoryLayer::new().await?;

    // An organization with one team
    let org = Scope::new_org(Uuid::new_v4(), "Acme");
    let team = Scope::new_team(&org, Uuid::new_v4(), "Support");
    layer.scope_manager().register_scope(org.clone()).await?;
    layer.scope_manager().register_scope(team.clone()).await?;

    // Two agents in the team, each with a private scope
    let mut tokens = Vec::new();
    for name in ["alice", "bob"] {
        let private = Scope::new_agent(&team, Uuid::new_v4());
        layer.scope_manager().register_scope(private.clone()).await?;
        let agent = Agent::new(OrgId::new(), TeamId::new(), name, private.id);
        let mut token = CapabilityToken::new(&agent, team.id, org.id); // read and write
        token.capabilities.push(Capability::Promote);
        tokens.push((token, private.id));
    }
    let (alice, alice_scope) = &tokens[0];
    let (bob, _) = &tokens[1];

    // Bob can't see Alice's private memory...
    let memory = MemoryBuilder::new(*alice_scope, alice.agent_id)
        .text("Customer 42 prefers email")
        .build();
    let id = layer.remember_as(alice, memory).await?;
    let found = layer.recall(bob, MemoryQuery::text("customer 42")).await?;
    assert!(found.is_empty());

    // ...until she promotes it to the team
    layer.promote(alice, id, team.id).await?;
    let found = layer.recall(bob, MemoryQuery::text("customer 42")).await?;
    assert_eq!(found.len(), 1);
    Ok(())
}
```

## Searching by meaning

Vector search needs an embedding for each memory and for each query:

```rust
use aidb_core::{CapabilityToken, MemoryBuilder, ScopeId};
use aidb_embedding::{EmbeddingConfig, EmbeddingService};
use aidb_memory::{MemoryLayer, MemoryQuery, MemoryStoreConfig};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The mock needs no API key, but its vectors carry no meaning. For real ones, use
    // EmbeddingConfig::try_unified("openai/text-embedding-3-small", &api_key)?
    let embedder = EmbeddingService::new(EmbeddingConfig::mock(384))?;

    // The store must have the same number of dimensions as the model
    let dir = tempfile::tempdir()?;
    let config = MemoryStoreConfig::new(dir.path()).with_dimensions(embedder.dimensions());
    let layer = MemoryLayer::with_config(config).await?;
    let token = CapabilityToken::root();

    let text = "Refunds over $500 need a manager";
    let memory = MemoryBuilder::new(ScopeId::global(), token.agent_id)
        .text(text)
        .embedding(embedder.embed_to_vector(text).await?)
        .build();
    let id = layer.remember_as(&token, memory).await?;

    let query = MemoryQuery::vector(embedder.embed_to_vector(text).await?).with_limit(5);
    let found = layer.recall(&token, query).await?;
    assert_eq!(found[0].id, id);
    Ok(())
}
```

## Running MemQL

```rust
use std::sync::Arc;

use aidb_core::{CapabilityToken, MemoryBuilder, ScopeId};
use aidb_memory::MemoryLayer;
use aidb_query::QueryExecutor;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let layer = Arc::new(MemoryLayer::new().await?);
    let token = CapabilityToken::root();
    let memory = MemoryBuilder::new(ScopeId::global(), token.agent_id)
        .text("The Q3 budget is approved")
        .metadata(serde_json::json!({"topic": "finance"}))
        .build();
    layer.remember_as(&token, memory).await?;

    let executor = QueryExecutor::new(Arc::clone(&layer));
    let found = executor
        .execute(
            "SELECT * FROM memories WHERE topic = 'finance' AND CONTAINS(content, 'budget')",
            &token,
        )
        .await?;
    assert_eq!(found.len(), 1);
    Ok(())
}
```

The [API reference](API_REFERENCE.md#query) describes the language. `SIMILAR_TO` needs an
executor built with `QueryExecutor::with_embedder`.

## Things to know

- **Use `remember_as`, not `remember`, for agents.** `remember` skips the access check. It is
  meant for trusted code such as imports.
- **A `CapabilityToken` is not a credential.** Any code that can build one gets the access it
  describes, so build tokens only after you have authenticated the caller. The REST API does
  this for you.
- **Keyword search matches whole words.** A search for "preference" doesn't find "prefers".
- **Results are limited.** Text and vector queries return 10 results unless you call
  `with_limit`. Vector queries also leave out results below a similarity of 0.7 unless you call
  `with_min_score`.
- **One process per data directory.** A second process that opens it gets an error.

The errors you are most likely to handle are `MemoryError::AccessDenied`, `NotFound`,
`MemoryExists` (the id is taken) and `VersionConflict` (someone else updated the memory first:
read it again and retry).

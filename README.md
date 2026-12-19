# AIDB

[![CI](https://github.com/NEXUS-HEILEX-LTD/AIDB/actions/workflows/ci.yml/badge.svg)](https://github.com/NEXUS-HEILEX-LTD/AIDB/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

AIDB is a database that gives AI agents a long-term memory. Agents store what they learn,
keep it private or share it with their team, and find it again later by keyword or by
meaning. It is written in Rust and runs as a single server with a REST API.

> **Status: early development.** AIDB is pre-1.0, so APIs and on-disk formats can still
> change between versions. [TODO.md](TODO.md) lists the open work.

## Why AIDB?

A language model remembers nothing once a conversation ends. You can save notes to a file or
add a vector index, but then you have to build the rest yourself: who may read which memory,
what to forget, who changed what, and how to recover after a crash. AIDB handles that part,
so several agents can safely work from the same memory.

For example, say a company runs two support agents and one sales agent:

1. A support agent privately notes that customer 42 prefers email. Neither of the others can
   read it.
2. It saves "Refunds over $500 need a manager" for the Support team. The other support agent
   can find it right away. The sales agent can't.
3. It promotes the note about customer 42 to the team, and now both support agents can find
   it.
4. An administrator saves "The fiscal year starts in April" for the whole organization, and
   all three agents can find it.

The server checks each step against what the agent is allowed to do, and records changes and
refused requests in an audit log.

### When to use it

- **Several agents that share knowledge**: [run the server](#run-the-server) and give each
  agent its own token for the REST API.
- **An assistant that remembers between sessions**: connect the [MCP server](#mcp-server) to
  Claude Desktop, Claude Code or another MCP client.
- **Memory inside a Rust program**: use AIDB [as a library](#using-aidb-as-a-library).

AIDB stores agent memories and isn't meant to replace a general-purpose SQL database. It runs
on a single machine: replication is planned but not built yet.

## Features

- **Agent memory model**: hierarchical scopes (Global → Org → Team → Agent). Agents read up
  their own chain and write only where their capabilities allow. Memories can be given an
  expiry time.
- **Access control**: bearer tokens stored as hashes, per-agent capabilities, token expiry
  and rotation, stored allow/deny policies, and an audit log.
- **Search**: keyword search, the MemQL query language, and HNSW vector search by meaning
  once you configure an OpenAI, Cohere or Voyage embedding model.
- **Durability**: RocksDB storage, a checksummed write-ahead log with crash recovery,
  consistent backups and point-in-time restore.
- **Interfaces**: a REST API with an admin web UI, the `aidb` command-line tool, and
  `aidb-mcp`, an MCP server that gives an AI assistant a persistent knowledge graph.

## Architecture

```text
┌────────────────────────────────┬────────────────────────────────┐
│ aidb: REST API, admin UI, CLI  │ aidb-mcp: MCP over stdio       │
│ (aidb-server, aidb-api)        │ (aidb-mcp)                     │
├───────────────┬────────────────┼────────────────────────────────┤
│ MemQL queries │ Access policies│ Embedding providers            │
│ (aidb-query)  │ (aidb-policy)  │ (aidb-embedding)               │
├───────────────┴────────────────┴────────────────────────────────┤
│ Memory layer: scopes, access checks, indexes, expiry, decay     │
│ (aidb-memory)                                                   │
├────────────────────────────────┬────────────────────────────────┤
│ RocksDB, write-ahead log,      │ HNSW vector index              │
│ backups (aidb-storage)         │ (aidb-vector)                  │
└────────────────────────────────┴────────────────────────────────┘
```

[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains each part.

## Quick start

### Prerequisites

- Rust stable, from [rustup](https://rustup.rs)
- A C++ toolchain and clang: RocksDB is compiled from source on the first build, which
  takes a few minutes
- Node.js 24 and npm, only to build the admin UI

### Run the server

```bash
git clone https://github.com/NEXUS-HEILEX-LTD/AIDB.git
cd AIDB
cargo build --release
./target/release/aidb start
```

On its first start the server creates its database in `~/.aidb/server` and prints an admin
token **once**. Save it, or set `AIDB_ADMIN_TOKEN` before the first start to choose your own.
`--data-dir` or `AIDB_DATA_DIR` selects another location. `aidb --help` lists the other
commands: `status`, `stats`, `query`, `export`, `import`, `backup`, `restore`, `restore-pitr`,
`repair` and more.

### Store and find a memory

```bash
ADMIN_TOKEN=...   # printed by the first `aidb start`

# Create an agent. The response holds its token (shown once) and its private scope.
curl -s http://127.0.0.1:8080/api/v1/agents \
  -H "Authorization: Bearer $ADMIN_TOKEN" -H 'Content-Type: application/json' \
  -d '{"name": "assistant", "capabilities": ["read", "write"], "token_ttl_days": 90}'

AGENT_TOKEN=...   # "token" from the response
AGENT_SCOPE=...   # "scope_id" from the response

# Remember something in the agent's private scope
curl -s http://127.0.0.1:8080/api/v1/memories \
  -H "Authorization: Bearer $AGENT_TOKEN" -H 'Content-Type: application/json' \
  -d "{\"scope_id\": \"$AGENT_SCOPE\", \"content\": \"The user prefers dark mode\"}"

# Find it again with MemQL
curl -s http://127.0.0.1:8080/api/v1/query \
  -H "Authorization: Bearer $AGENT_TOKEN" -H 'Content-Type: application/json' \
  -d "{\"query\": \"SELECT * FROM memories WHERE CONTAINS(content, 'dark mode') LIMIT 10\"}"
```

### Admin UI

```bash
(cd frontend && npm ci && npm run build)
./target/release/aidb start --ui-dir frontend/dist
```

Open <http://127.0.0.1:8080> and enter the admin token under Settings.

### MCP server

`aidb-mcp` gives an assistant such as Claude Desktop or Claude Code a knowledge graph that
lasts between sessions. Build it, then add it to your client's `mcpServers`:

```bash
cargo build --release -p aidb-mcp
```

```json
{
  "mcpServers": {
    "memory": {
      "command": "/path/to/AIDB/target/release/aidb-mcp",
      "env": { "AGENT_ID": "my-assistant" }
    }
  }
}
```

An agent without a trust level can store almost nothing, so give yours one in
`~/.aidb/config.toml`:

```toml
[agents.my-assistant]
trust = 2
scopes = ["global"]
```

The MCP server keeps its own database, separate from the REST server's, and only one client can
use it at a time. [docs/MCP_SERVER.md](docs/MCP_SERVER.md) covers the tools, trust levels,
search by meaning, and importing an existing graph.

## Using AIDB as a library

```toml
[dependencies]
aidb-core = { git = "https://github.com/NEXUS-HEILEX-LTD/AIDB" }
aidb-memory = { git = "https://github.com/NEXUS-HEILEX-LTD/AIDB" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

```rust,no_run
use aidb_core::{CapabilityToken, MemoryBuilder, ScopeId};
use aidb_memory::{MemoryLayer, MemoryQuery};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let layer = MemoryLayer::with_data_dir("./data").await?;
    let token = CapabilityToken::root(); // holds every capability

    // remember_as checks that the token may write to the scope
    let memory = MemoryBuilder::new(ScopeId::global(), token.agent_id)
        .text("The user prefers dark mode")
        .build();
    layer.remember_as(&token, memory).await?;

    for memory in layer.recall(&token, MemoryQuery::text("dark mode")).await? {
        println!("{:?}", memory.as_text());
    }
    Ok(())
}
```

The [developer guide](docs/DEVELOPER_GUIDE.md) has more examples.

## Crates

| Crate | Description |
|-------|-------------|
| `aidb-core` | Core types: memories, scopes, agents, capability tokens |
| `aidb-storage` | RocksDB wrapper, write-ahead log, backups and blob tiers |
| `aidb-vector` | HNSW vector index |
| `aidb-memory` | Memory store, scope routing, agent, scope, policy and audit stores, decay |
| `aidb-embedding` | Embedding providers and caching |
| `aidb-query` | MemQL parser, planner and executor |
| `aidb-policy` | Rule engine for stored access policies |
| `aidb-api` | REST API: authentication, handlers, policy enforcement, audit log |
| `aidb-server` | The `aidb` binary: the server and the admin commands |
| `aidb-mcp` | The `aidb-mcp` MCP server and the `migrate` import tool |
| `aidb-graph`, `aidb-consensus` | Prototypes of a graph index and of Raft. Nothing uses them yet. |

## REST API

Every `/api/v1` route needs `Authorization: Bearer <token>`. The
[API reference](docs/API_REFERENCE.md) documents the request and response formats.

| Method | Path | Purpose |
|--------|------|---------|
| POST | `/api/v1/memories` | Create a memory |
| GET, PUT, DELETE | `/api/v1/memories/:id` | Read, update or delete a memory |
| POST | `/api/v1/memories/list` | List and filter memories |
| POST | `/api/v1/memories/recall` | The most relevant memories across the caller's scopes |
| POST | `/api/v1/memories/search` | Vector similarity search (needs an embedding model) |
| GET, POST | `/api/v1/memories/:id/relations` | List or add a memory's relations |
| DELETE | `/api/v1/memories/:id/relations/:target_id` | Remove a relation |
| POST | `/api/v1/memories/:id/promote` | Copy a memory up the scope hierarchy |
| PUT | `/api/v1/memories/:id/ttl` | Set or clear when a memory expires |
| POST | `/api/v1/query` | Run a MemQL query |
| GET | `/api/v1/whoami` | Describe the agent behind the token |
| GET, POST, PUT, DELETE | `/api/v1/agents`, `/api/v1/agents/:id` | Manage agents |
| POST | `/api/v1/agents/:id/token` | Rotate an agent's token |
| GET, POST, PUT, DELETE | `/api/v1/scopes[/:id]`, `/api/v1/policies[/:id]` | Manage scopes and policies |
| GET | `/api/v1/audit` | Read the audit log |
| GET | `/api/health`, `/api/ready`, `/api/metrics` | Health, readiness and Prometheus metrics (no token needed) |

## Security model

- **Authentication**: bearer tokens, of which only SHA-256 hashes are stored. The admin token
  is printed once at first start (or set with `AIDB_ADMIN_TOKEN`). Agent tokens can expire
  and be rotated, which revokes the old token immediately.
- **Authorization**: agents read up their scope chain (private → team → org → global) and
  never sideways. Writing needs the `write` capability and a scope the agent may write.
  `manage_agents`, `manage_team` and `manage_org` are admin capabilities: any one of them opens
  the admin routes and every scope. Nobody can grant a capability they don't hold.
- **Policies and audit**: stored allow/deny policies apply to memory operations. Changes and
  denied requests are recorded in the audit log, which is pruned after 90 days by default.
- **Network and browser**: the server binds to `127.0.0.1` by default and supports TLS.
  Cross-origin calls are refused unless allowed with `--cors-origin`. Every response carries
  security headers, and requests are bounded by timeouts and a concurrency limit.
- **Data integrity**: the write-ahead log checksums every entry's data and recovers from torn
  writes. Backups are consistent RocksDB checkpoints, and restores never delete existing data.
  Nothing is encrypted on disk.

To report a vulnerability or harden a deployment, see [SECURITY.md](SECURITY.md).

## Scope hierarchy

```text
GLOBAL (shared knowledge)
└── ORG (organization-wide)
    └── TEAM (team-shared)
        └── AGENT (private)
```

## Project status

AIDB is at version 0.1.0 and early in development. What to know before you rely on it:

- It runs on one machine, and only one process can open a database at a time.
- `backup`, `restore` and `restore-pitr` need the server to be stopped. Point-in-time restore
  replays memories only: agents, scopes and policies come from the backup.
- The REST API stores text and JSON, not images, audio or video.
- There is no rate limiting per client, so put a reverse proxy in front of a public server.
- The admin UI has no automated browser tests, and the OpenAI, Cohere and Voyage integrations
  haven't been tested against the real services.

Replication, a gRPC API, client SDKs, prebuilt binaries and local embedding models are planned.
[TODO.md](TODO.md) has the full list.

## Documentation

- [Architecture](docs/ARCHITECTURE.md)
- [API reference](docs/API_REFERENCE.md)
- [Developer guide](docs/DEVELOPER_GUIDE.md)
- [MCP server](docs/MCP_SERVER.md)

## Contributing

Contributions are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) explains how to build, test
and submit changes. Everyone taking part is expected to follow the
[Code of Conduct](CODE_OF_CONDUCT.md).

## License

AIDB is licensed under the [Apache License, Version 2.0](LICENSE). See [NOTICE](NOTICE) for
the copyright notice.

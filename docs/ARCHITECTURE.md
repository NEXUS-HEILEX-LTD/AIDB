# AIDB architecture

This document describes how AIDB works today. [TODO.md](../TODO.md) lists what is planned.

AIDB comes as two programs that share the same memory and storage layers:

- **`aidb`**: a server with a REST API and an admin web UI, plus command-line tools for
  backups, restores, imports, exports and inspection.
- **`aidb-mcp`**: an MCP server that keeps one assistant's knowledge graph. See
  [MCP_SERVER.md](MCP_SERVER.md).

Each keeps its own database, and a database can be open in only one process at a time.

## Layers

```text
┌────────────────────────────────┬────────────────────────────────┐
│ aidb: REST API, admin UI, CLI  │ aidb-mcp: MCP over stdio       │
│ (aidb-server, aidb-api)        │ (aidb-mcp)                     │
├───────────────┬────────────────┼────────────────────────────────┤
│ MemQL queries │ Access policies│ Embedding providers            │
│ (aidb-query)  │ (aidb-policy)  │ (aidb-embedding)               │
├───────────────┴────────────────┴────────────────────────────────┤
│ Memory layer: scopes, access checks, indexes, expiry, decay     │
│ (aidb-memory, on the types in aidb-core)                        │
├────────────────────────────────┬────────────────────────────────┤
│ RocksDB, write-ahead log,      │ HNSW vector index              │
│ backups (aidb-storage)         │ (aidb-vector)                  │
└────────────────────────────────┴────────────────────────────────┘
```

The server uses everything in the middle row. The MCP server uses only the embedding
providers, and has its own access rules based on trust levels.

`aidb-graph` and `aidb-consensus` are prototypes that nothing uses yet.

## Data model

**Memory.** A memory has an id, a scope, content, metadata (any JSON), embeddings, relations
to other memories, the agent that created it, timestamps, a version, an optional expiry time
and a decay score. The REST API stores text and JSON content. The core types also define
image, audio and video content, but no interface stores them yet.

**Scope.** Scopes form a tree: `global`, then organizations, teams and agents. A scope's
parent can be any scope higher up, so a team can sit directly under `global`. Every agent has
a private scope of its own.

**Agent and capabilities.** An agent signs in with a token and holds a set of capabilities:
`read`, `write`, `promote`, `delete`, `audit`, `manage_agents`, `manage_team` and
`manage_org`. The last three are admin capabilities.

## Access control in the REST API

A request to `/api/v1` passes these steps:

1. **Authentication.** The bearer token is hashed with SHA-256 and looked up. The agent must be
   active and the token not expired.
2. **Scope chain.** The agent's private scope and its ancestors are loaded. The agent can read
   all of them and write all but `global`. An admin capability reaches every scope.
3. **Policies.** The default rules apply first, then the stored policies. A policy can narrow
   what the default rules allow, never widen it. Policies cover memory operations, not the
   admin routes, so a bad policy can't lock administrators out.
4. **Memory layer.** It checks scopes and capabilities again, so a mistake in a handler doesn't
   expose data.
5. **Audit.** Every change, and every request refused with `401` or `403`, is written to the
   audit log.

## Writing a memory

1. The write takes a lock for that memory, so writes to the same memory happen one at a time.
2. The entry is appended to the write-ahead log and flushed to disk.
3. The memory is written to RocksDB, also flushed to disk.
4. The in-memory indexes are updated: scope, keyword and vector.

A crash between steps 2 and 3 loses nothing: on the next start, log entries newer than the last
checkpoint are replayed. Updates carry the version they were based on, and a stale one is
refused. Deleting marks a memory as deleted, and it is purged after 30 days.

## Finding memories

- **Keyword search** uses an in-memory index of words. It matches whole words, without stemming
  or synonyms.
- **Vector search** uses the HNSW index and needs an embedding provider.
- **MemQL** scans the memories the caller may read and applies the query's conditions, or uses
  the vector index for `SIMILAR_TO`.

Deleted and expired memories are left out, and results are limited to the caller's scopes. The
indexes live in memory and are rebuilt from RocksDB at startup, so startup time and memory use
grow with the number of memories.

## Storage

A data directory holds:

| Path | Contents |
|------|----------|
| `kv/` | RocksDB: memories, scopes, agents, policies, the audit log and indexes, each in its own column family |
| `wal/` | The write-ahead log, in segments of 64 MiB |
| `relations/` | MCP server only: a second RocksDB with relations and entity embeddings |

**Write-ahead log.** Each entry has a 32-byte header (magic number, format version, type,
sequence number, timestamp, length and a CRC32 of the payload) followed by the payload. A torn
entry at the end of a segment is moved to a `.corrupt-<offset>` file beside it. Unreadable
entries elsewhere are skipped with a warning, so they can't stop the server from starting.

**Checkpoints.** The server writes a checkpoint every hour and deletes log segments older than
24 hours. Both intervals are options of `aidb start`.

**Backups.** `aidb backup` copies RocksDB through its checkpoint feature, along with the log,
into one archive. `aidb restore` verifies the archive before it replaces anything, and moves
the old data aside instead of deleting it. `aidb restore-pitr` restores a backup and then
replays the log up to a point in time. All of them need the server to be stopped.

## Vector index

HNSW is implemented in `aidb-vector`, with M = 16, M0 = 32, ef_construction = 200 and
ef_search = 50, and cosine distance. The number of dimensions comes from the embedding model.

## Embeddings

Providers: OpenAI, Cohere, Voyage, and a mock for tests. Results are cached in memory. Without a
provider, vector search is off and everything else works. If a provider fails while a memory is
being stored, the memory is stored without an embedding.

## Background work

| Task | Interval | Where |
|------|----------|-------|
| Purge expired and deleted memories, and refresh decay scores | hourly | both programs |
| Checkpoint the log and delete old segments | hourly | server |
| Delete audit entries older than 90 days | hourly | server |

## Expiry and decay

A memory can have an expiry time. Once it passes, searches, lists and queries leave the memory
out at once. Reading it by id still works until the next cleanup purges it.

The decay score runs from 1 to 0 and halves with time since the last use, 30 days by default.
The MCP server counts reads as use, so entities that are read often fade more slowly. The REST
API doesn't count reads yet, so there the score follows age.

Among keyword results with the same share of matching words, newer and higher-scoring memories
come first.

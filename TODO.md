# AIDB: open work

Updated 2026-12-19. This file lists what is still open. Contributions are welcome; for the
larger items, open an issue first so the approach can be agreed.

## Verify

- [ ] The admin UI in a real browser. It is checked by lint, type-checking and build, through
  the server API, and by serving the built pages; no browser-driven test runs yet.
  `scripts/ui_smoke_test.py` is a starting point.
- [ ] Real embedding providers end to end. Tests use mock embeddings.

## Performance and quality

- [ ] HNSW insert takes about 10 ms against a 5 ms target, and recall@10 is about 0.33, with 10k
  random 768-dimension vectors on a laptop (`cargo bench -p aidb-vector`). Random vectors are a
  hard case, so re-measure with real embeddings, then tune M and ef. Search takes about 3 ms,
  within its 10 ms target.
- [ ] HNSW keeps each node's nearest neighbours without the diversity heuristic from the HNSW
  paper, so a far outlier can end up with no incoming edges and be hard to find.
- [ ] Per-client rate limiting. Requests are bounded by timeouts and a concurrency limit, and
  the audit log is pruned after 90 days, but every rejected request is still audited until
  then. Until this exists, rate-limit at a reverse proxy.
- [ ] Audit log queries scan the whole log. Retention bounds it; an index by time would make
  large logs cheap to page through.
- [ ] Reads over the REST API don't count as use: `access_count` stays 0, and decay scores follow
  a memory's age. Counting them means a write for every read, as the MCP server already does.
- [ ] `aidb-mcp` never checkpoints its write-ahead log, so the log keeps growing and is replayed
  at every start. Until it does, `aidb --data-dir ~/.aidb/mcp wal-checkpoint` does it by hand.
- [ ] Restore and PITR keep the replaced data in `<data-dir>.pre-restore-<timestamp>` and never
  remove it. Consider a command that lists and removes old copies.

## Features not built yet

- [ ] PITR replays memories only. Agents, scopes and policies come from the base backup.
- [ ] Release packaging with prebuilt binaries, and a Claude Desktop setup guide.
- [ ] Contradiction detection, hybrid ranking, cold-tier archiving and summarization.
- [ ] Raft replication, partitioning, multi-region, an S3 cold tier, gRPC, SDKs and local
  embedding models. `aidb-consensus` and `aidb-graph` are prototypes nothing uses yet.
- [ ] Several MCP clients on one knowledge graph at once. RocksDB lets only one process open a
  store, so a second `aidb-mcp` on the same data directory exits. It could talk to a running
  server instead.
- [ ] MCP entity names are global, so trying to create a name that exists tells an agent the
  entity exists even when it cannot see it. Names scoped per scope would close this.

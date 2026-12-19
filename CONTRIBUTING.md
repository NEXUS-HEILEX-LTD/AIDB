# Contributing to AIDB

Thanks for your interest in improving AIDB. This guide covers building the project, running
the checks CI runs, and getting a change merged.

## Ways to contribute

- Report a bug or suggest a feature in [GitHub issues](https://github.com/NEXUS-HEILEX-LTD/AIDB/issues).
  Search the existing issues first.
- Fix a bug or pick up an open issue. For larger changes (new APIs, storage format changes,
  new crates), open an issue first so the design can be agreed before you invest time.
- Improve the documentation in `docs/`.

Security problems are the exception: never report them in public. Follow
[SECURITY.md](SECURITY.md) instead.

## Development setup

You need:

- Rust stable from [rustup](https://rustup.rs), with the `rustfmt` and `clippy` components.
- A C++ toolchain and clang. `librocksdb-sys` builds RocksDB from source, which takes a few
  minutes the first time.
  - macOS: `xcode-select --install`
  - Debian or Ubuntu: `sudo apt install build-essential clang libclang-dev`
- Node.js 24 and npm for the admin UI in `frontend/`.

Build and test everything:

```bash
cargo build --workspace
cargo test --workspace
```

### Running locally

```bash
# API on http://127.0.0.1:8080, data in a throwaway directory
cargo run -p aidb-server -- --data-dir /tmp/aidb-dev start

# Admin UI with hot reload on http://localhost:5173 (requests to /api go to port 8080)
cd frontend && npm ci && npm run dev
```

The first `aidb start` on a data directory prints an admin token once. Paste it into the
UI's Settings page, or send it as `Authorization: Bearer <token>`. Without `--data-dir`,
data goes to `~/.aidb/server` (or `$AIDB_DATA_DIR`).

`aidb-mcp` keeps its data in `~/.aidb/mcp`. When you run it by hand, point `HOME` or
`AIDB_DATA_DIR` at a scratch directory so you don't touch your real memory store.

### Project layout

| Path | Contents |
|------|----------|
| `crates/core` | Shared types: memories, scopes, agents, capability tokens |
| `crates/storage` | RocksDB key-value store, write-ahead log, backups and blob tiers |
| `crates/vector` | HNSW vector index |
| `crates/embedding` | Embedding providers (OpenAI, Cohere, Voyage, mock) and their cache |
| `crates/memory` | Memory store, scope routing, agent, scope, policy and audit stores, decay |
| `crates/query` | MemQL parser, planner and executor |
| `crates/policy` | Rule engine for stored access policies |
| `crates/api` | REST API (Axum): authentication, handlers, policy enforcement, audit log |
| `crates/server` | The `aidb` binary: the server and the admin commands |
| `crates/mcp` | `aidb-mcp`, the MCP server, and the `migrate` import tool |
| `crates/graph`, `crates/consensus` | Prototypes that nothing uses yet |
| `frontend/` | Admin UI (React, TypeScript, Vite) |
| `docs/` | Architecture, API reference, developer guide and MCP server guide |

## Before you open a pull request

CI runs these on every pull request and every push to `main`. Run them locally first:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
(cd frontend && npm ci && npm run lint && npm run build)
```

Guidelines:

- Keep each pull request to one change, and keep refactoring separate from behaviour changes.
- Add or update tests with every fix and feature. A bug fix should come with a test that
  fails without it.
- Changes to on-disk formats (RocksDB keys, WAL entries, backup archives) must keep reading
  data written by earlier versions, or come with a migration and a note in the pull request.
- Security-sensitive code (authentication, capability checks, scope resolution, MCP
  permissions) needs tests for the denied cases, not only the allowed ones.
- Update the docs (`README.md`, `docs/API_REFERENCE.md` and others) when behaviour,
  configuration or the API changes. The Rust examples in the README and the developer guide
  run as tests.
- Never commit secrets, tokens, real memory data or personal paths, in code, tests or fixtures.
- Write commit subjects in the imperative mood ("Fix WAL replay after a torn write"), and use
  the body to explain why when it isn't obvious.

## Licensing

AIDB is licensed under the [Apache License 2.0](LICENSE). Unless you state otherwise, any
contribution you intentionally submit for inclusion in AIDB is licensed under the same terms,
as section 5 of the license describes, without additional terms or conditions.

## Code of Conduct

Everyone taking part in this project is expected to follow the
[Code of Conduct](CODE_OF_CONDUCT.md).

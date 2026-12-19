# AIDB API Reference

The REST API is served by `aidb start` (default `http://127.0.0.1:8080`). Every route lives
under `/api`. Request and response bodies are JSON.

## Authentication

Every `/api/v1` route needs an agent's token:

```
Authorization: Bearer tok_…
```

- Tokens are issued once, when an agent is created (`POST /api/v1/agents`). Only their SHA-256
  hash is stored.
- **Admin token.** On its first start, a server with no active admin creates the built-in
  `admin` agent and prints its token once. Set `AIDB_ADMIN_TOKEN` (16+ characters) to choose
  the token instead; it is applied at every start. The admin UI takes the token in Settings.
- **Lifetime.** A token can be given a lifetime when it is issued (`token_ttl_days` on
  create, `ttl_days` on rotation; 1 to 3650 days). Without one it does not expire. The admin
  token never expires.
- **Rotation.** `POST /api/v1/agents/:id/token` issues a new token and revokes the old one in
  the same write; see [Agents](#agents-admin). Rotate a token that may have leaked, and before
  it expires.
- Missing, unknown, revoked and expired tokens answer `401`. Suspended or archived agents, and
  agents lacking a capability a route needs, answer `403`.
- The agent, scope and policy routes need an admin capability (`manage_agents`,
  `manage_team` or `manage_org`). The audit log also accepts the `audit` capability. Any agent
  may rotate its own token.
- **Delegation is bounded.** A caller may grant only capabilities it holds itself, and may
  change, delete or rotate the token of only agents whose capabilities it holds. So an admin
  with `manage_agents` alone cannot create an agent with `manage_org` or `audit`, nor touch the
  built-in admin.

Open routes (no token): `GET /api/health`, `GET /api/ready`, `GET /api/metrics`, and the same
three at the root (`/health`, `/ready`, `/metrics`).

**CORS.** Without configuration the server sends no CORS headers, so only pages on its own
origin (such as the bundled admin UI) can call it from a browser. Allow other origins with
`AIDB_CORS_ORIGINS=http://localhost:5173,https://admin.example` or `--cors-origin` (repeatable;
`*` allows any).

## Access rules

Every agent has a private scope, created with the agent under a team, an org or `global`.
Its *scope chain* is that private scope plus the team and org scopes above it, plus `global`.

| Action | Allowed scopes |
|--------|----------------|
| read, query | the agent's chain: its own scopes and their ancestors, including `global` |
| write (create), update, delete | the agent's own scopes (private, team, org), never `global` |
| anything | every scope, for agents with an admin capability |

Capabilities also apply: `read`, `write`; deleting another agent's memory needs `delete`;
promoting needs `promote`.

Stored **policies** (`/api/v1/policies`) are then evaluated by the built-in rule engine,
highest priority first; the first enabled policy whose conditions all match decides. Policies
can only narrow the rules above, never widen them; an `allow` policy can override a
lower-priority `deny` policy.

Every change made through `/api/v1`, and every `401` or `403`, is recorded in the audit log.

## Errors

Errors are JSON in one shape:

```json
{"error": "Not found: Memory 7b1e… not found", "code": "NOT_FOUND"}
```

| Status | `code` | When |
|--------|--------|------|
| 400 | `BAD_REQUEST`, `QUERY_ERROR` | Invalid input or query syntax |
| 401 | `UNAUTHORIZED` | Missing, malformed, unknown, revoked or expired token |
| 403 | `FORBIDDEN` | Not allowed: scope rules, a policy, a missing capability, a suspended agent |
| 404 | `NOT_FOUND` | No such memory, scope, agent or policy |
| 408 | (empty body) | The request, its body included, took longer than 30 seconds |
| 409 | `CONFLICT` | Version conflict (see `version` on update), an id that already exists, or a delete that would strand other data |
| 500 | `MEMORY_ERROR`, `INTERNAL_ERROR` | Storage or server failure |
| 503 | (body of `/api/ready`) | The store cannot serve requests |

A request the server can't parse is answered in plain text instead: `400` for invalid JSON or a
malformed id in the path, `415` without `Content-Type: application/json`, and `422` for a
missing field or a value of the wrong type.

A `500` answers only `{"error": "Internal server error", "code": …}`: the detail, which can
name files and storage internals, goes to the server log.

## Limits and response headers

- **Timeouts.** A client has 30 seconds to send a request's headers (on a new or a kept-alive
  connection) and 10 seconds to complete a TLS handshake; the server then closes the
  connection. A whole request, reading its body included, must finish within 30 seconds, or it
  answers `408`.
- **Concurrency.** At most 256 requests are handled at once; more wait for a free slot.
- **Sizes.** Request bodies up to 2 MB (larger ones answer `413`); `GET /api/v1/audit` pages
  up to 500 entries; agent names up to 256 characters.
- **Rate limits.** There are none per client. Put the server behind a reverse proxy that
  limits request rates when untrusted clients can reach it; every `401` and `403` is written
  to the audit log.
- **Shutdown.** On `SIGINT` or `SIGTERM` the server stops accepting connections and gives
  requests in flight up to 10 seconds to finish.

Every response carries these headers:

| Header | Value |
|--------|-------|
| `Content-Security-Policy` | `default-src 'self'`; scripts from the server only; fonts from Google Fonts; no framing (`frame-ancestors 'none'`) |
| `X-Frame-Options` | `DENY` |
| `X-Content-Type-Options` | `nosniff` |
| `Referrer-Policy` | `no-referrer` |

## Health and metrics

### `GET /api/health`

`{"status": "healthy", "version": "0.1.0"}` while the process runs.

### `GET /api/ready`

Checks that the store answers a read and that its WAL directory exists. `200` when ready,
`503` otherwise, with the same body:

```json
{"status": "ready", "version": "0.1.0", "storage": "ok", "wal": "ok", "wal_sequence": 42}
```

`wal` is `"ok"`, `"disabled"` or the reason the WAL is unusable.

### `GET /api/metrics` (also `/metrics`)

Prometheus text format: `aidb_memory_objects_total` (live memories), `aidb_queries_total`,
`aidb_requests_total`, `aidb_uptime_seconds`, `aidb_info{version}`.

### `GET /api/v1/whoami`

The calling agent: `{"id", "name", "capabilities", "is_admin", "token_expires_at"}`.
`token_expires_at` is RFC 3339, or `null` for a token that does not expire.

## Memories

### `POST /api/v1/memories` — create

```json
{"scope_id": "global", "content": "User prefers dark mode", "metadata": {"source": "chat"},
 "ttl_seconds": 86400}
```

- `scope_id`: `"global"` or a scope id from `/api/v1/scopes`. Unknown scopes answer `404`;
  scopes the caller may not write answer `403`.
- `modality`: `"text"` (default) or `"structured"`, whose `content` must be a JSON document
  (answered back as a JSON string). Other modalities answer `400`.
- `ttl_seconds` (optional): the memory expires then, and the expiry cleanup purges it.
- The memory is stored as the calling agent. Answers the [memory](#memory).

### `GET /api/v1/memories/:id` — read

Answers the memory, `404` if there is none, `403` if its scope is outside the caller's chain.
A deleted or expired memory is still answered here until the cleanup purges it, though lists,
searches and queries already leave it out.

### `PUT /api/v1/memories/:id` — update

`{"content": "…", "metadata": {…}, "version": n}`, all optional. Needs write access to the
memory's scope. Answers the updated memory with its version incremented.

`version` is the version the client last read. With it, an update made in the meantime by
someone else is not overwritten: the request answers `409` and the client reads again. Without
it, the update applies to the current version.

### `DELETE /api/v1/memories/:id` — soft delete

Marks the memory deleted; it is purged after 30 days by the expiry cleanup.
Answers `{"deleted": true, "id": "…"}`.

### `POST /api/v1/memories/list` — list and search

```json
{"scope_id": "global", "text": "dark mode", "limit": 50, "offset": 0}
```

All fields are optional. `text` searches memory text; `scope_id` limits the list to one
scope. `limit` defaults to 100, `offset` to 0. Answers
`{"memories": [memory, …], "total": 123}`, where `total` counts every match across pages.
Only memories the caller may read appear.

### `POST /api/v1/memories/search` — vector similarity search

```json
{"query": "money planning", "k": 10, "threshold": 0.8, "scope_id": "team"}
```

Embeds `query` with the server's embedding provider and answers the nearest memories the
caller may read, like recall in vector mode: `{"mode": "vector", "results": [memory +
"score"]}`. Without a provider it answers `400`.

**Embeddings.** Start the server with `--embedding-model provider/model` (or
`AIDB_EMBEDDING_MODEL`): `openai/text-embedding-3-small`, `cohere/embed-english-v3.0`,
`voyage/voyage-3`, or `mock/<dimensions>` for tests. The key comes from
`AIDB_EMBEDDING_API_KEY`, else `OPENAI_API_KEY`, `COHERE_API_KEY` or `VOYAGE_API_KEY`. An
invalid model or missing key stops the server instead of falling back to the mock provider.
New and changed text memories are then embedded (`"embedded": true` in the memory); if the
provider fails, the memory is stored without one (`"embedded": false`).

### `POST /api/v1/memories/recall` — most relevant memories

```json
{"query": "dark mode", "scopes": ["private", "team"], "limit": 10, "mode": "auto"}
```

Searches the caller's scopes (or the named ones: `private`, `team`, `org`, `global`, or
scope ids) and answers `{"mode": "text" | "vector", "results": [memory + "score"]}`, best
first. `mode` `auto` uses vector search when the server has an embedding provider, else
keyword search; `text` and `vector` force one (`vector` without a provider answers `400`).
`min_score` (0 to 1) filters vector results. Scores are cosine similarity (vector) or the
share of query words found (text).

### Relations

| Method | Path | Body / answer |
|--------|------|---------------|
| GET | `/api/v1/memories/:id/relations` | `{"id", "outgoing": [{"relation_type", "target_id", "weight", "metadata"}], "incoming": [{"relation_type", "source_id"}]}` |
| POST | `/api/v1/memories/:id/relations` | `{"relation_type", "target_id", "weight"?, "metadata"?}` → `201`, the relations |
| DELETE | `/api/v1/memories/:id/relations/:target_id[?relation_type=…]` | the relations; `404` if none matched |

A relation is stored on its source memory: adding or removing one needs update access to
the source and read access to the target. `FOLLOW` queries traverse them; `incoming` lists
relations from memories the caller can read.

### `POST /api/v1/memories/:id/promote`

`{"target_scope_id": "<team, org or global>"}` copies the memory to an ancestor of its
scope, with a `promoted_from` relation to the original, and answers `201` with the copy.
Needs the `promote` capability (or an admin one) and write access to the target, so only
admins promote to `global`. A target that is not above the memory's scope answers `400`.

### `PUT /api/v1/memories/:id/ttl`

`{"ttl_seconds": 3600}` makes the memory expire that many seconds from now;
`{"ttl_seconds": null}` removes the expiry. Needs update access. Answers the memory.

### Memory

```json
{
  "id": "7b1e…",
  "scope_id": "00000000-0000-0000-0000-000000000001",
  "agent_id": "2c9f…",
  "modality": "Text",
  "content": "User prefers dark mode",
  "metadata": {"source": "chat"},
  "version": 1,
  "deleted": false,
  "created_at": 1767225600,
  "updated_at": 1767225600,
  "expires_at": null,
  "access_count": 0,
  "decay_score": 1.0,
  "embedded": false
}
```

`decay_score` starts at 1 and halves every 30 days. Reads over REST don't count as use yet, so
`access_count` stays 0 and the score follows the memory's age.

Timestamps are Unix seconds. The global scope's id is
`00000000-0000-0000-0000-000000000001`; requests may use `"global"` instead.

## Query

### `POST /api/v1/query`

```json
{"query": "SELECT * FROM memories WHERE CONTAINS(content, 'budget') LIMIT 10"}
```

`query` is a query-language string:

```sql
SELECT * FROM memories
WHERE scope IN ('private', 'team') AND (topic = 'a' OR NOT priority < 3)
  AND created_at >= '2026-01-01' AND tag NOT IN ('draft')
ORDER BY created_at DESC LIMIT 10 OFFSET 0

SELECT * FROM memories WHERE SIMILAR_TO(content, 'budget', threshold=0.8) LIMIT 5

FOLLOW 'related_to' FROM <memory id> DEPTH 2 DIRECTION BOTH WHERE modality = 'text'
```

- Conditions: `=`, `!=`, `<`, `<=`, `>`, `>=`, `LIKE` (`%`, `_`), `IN (…)`, `NOT IN`,
  `NOT LIKE`, `CONTAINS(field, 'text')` (case-insensitive substring), combined with `AND`,
  `OR`, `NOT` and parentheses. Fields: `id`, `scope`, `agent_id`, `modality`, `content`,
  `deleted`, `version`, `access_count`, `decay_score`, `created_at`, `updated_at`,
  `expires_at` (timestamps compare with RFC 3339, `YYYY-MM-DD` or Unix seconds), and any
  metadata key.
- `scope` takes `private`, `team`, `org`, `global` or a scope id.
- Filters and `ORDER BY` (`created_at`, `updated_at`, `version`, `id`, `decay_score`,
  `access_count`) apply before `OFFSET` and `LIMIT`; without `ORDER BY`, results are by
  relevance.
- `SIMILAR_TO` needs an embedding provider; it must be a top-level condition.
- `FOLLOW` walks relations (see Relations) `OUTGOING` (default), `INCOMING` or `BOTH`.
- Anything left after a complete query is a syntax error.

Answers
`{"results": [{"id", "scope_id", "agent_id", "modality", "content", "metadata", "score"}], "count": n}`.
Syntax errors answer `400` with code `QUERY_ERROR`. Results are limited to what the caller
may read.

## Agents (admin)

| Method | Path | Body / answer |
|--------|------|---------------|
| GET | `/api/v1/agents` | `{"agents": [agent]}` |
| POST | `/api/v1/agents` | `{"name", "scope_id"?, "capabilities"?, "token_ttl_days"?}` → `201 {"id", "name", "scope_id", "token", "token_expires_at"}` |
| GET | `/api/v1/agents/:id` | agent |
| PUT | `/api/v1/agents/:id` | `{"name"?, "status"?, "capabilities"?}` → agent |
| DELETE | `/api/v1/agents/:id` | `204` |
| POST | `/api/v1/agents/:id/token` | `{"ttl_days"?}` or no body → `{"id", "token", "token_expires_at"}` |

- `scope_id` on create: the team, org or `"global"` (default) to place the agent in. A new
  private scope of type `agent` is created under it; the answer's `scope_id` is that private
  scope.
- `capabilities`: `read`, `write`, `promote`, `delete`, `manage_agents`, `manage_team`,
  `manage_org`, `audit` (case-insensitive; default `read`, `write`). The caller must hold
  every capability it grants, the default ones included; otherwise `403`. An update with an
  empty list answers `400`: suspend the agent instead.
- `name`: 1 to 256 characters.
- `token_ttl_days` (create) and `ttl_days` (rotation): the token's lifetime, 1 to 3650 days.
  Without it the token does not expire. Other values answer `400`. An agent without an admin
  capability that rotates its own token cannot extend its lifetime: the new token keeps the
  old one's expiry unless `ttl_days` asks for an earlier one.
- `status`: `active`, `suspended` or `archived`. Only active agents can sign in.
- A token appears only in the create and rotation answers; only its hash is stored.
- Changing, deleting or rotating the token of an agent that holds capabilities the caller
  lacks answers `403`.
- Deleting, suspending or demoting the last active admin answers `409`.

**Rotating a token.** `POST /api/v1/agents/:id/token` issues a new token and revokes the old
one in the same write: the old token answers `401` from then on. An agent may rotate its own
token; rotating another agent's needs an admin capability and every capability that agent
holds. With `AIDB_ADMIN_TOKEN` set, the next start sets the built-in admin's token back to it.

```
curl -X POST http://127.0.0.1:8080/api/v1/agents/$AGENT_ID/token \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"ttl_days": 90}'
{"id": "…", "token": "tok_…", "token_expires_at": "2027-03-16T09:30:00+00:00"}
```

Agent: `{"id", "name", "scope_id", "team_id", "org_id", "status", "capabilities",
"created_at", "last_active_at", "token_expires_at"}` (`team_id`/`org_id` are the scopes
above the private scope, or `""`; `token_expires_at` is RFC 3339 or `null`).

## Scopes (admin)

| Method | Path | Body / answer |
|--------|------|---------------|
| GET | `/api/v1/scopes` | `{"scopes": [scope]}` |
| POST | `/api/v1/scopes` | `{"name", "scope_type", "parent_id", "description"?}` → `201` scope |
| GET | `/api/v1/scopes/:id` | scope |
| PUT | `/api/v1/scopes/:id` | `{"name"?, "description"?}` → scope |
| DELETE | `/api/v1/scopes/:id` | `204` |

- `scope_type`: `org`, `team` or `agent`. There is exactly one `global` scope, id `"global"`.
- `parent_id` must exist and sit higher in the hierarchy (global > org > team > agent): an org
  under global; a team under an org or global; an agent scope under a team, an org or global.
- Delete answers `409` while the scope has child scopes, holds memories, or is an agent's
  private scope.

Scope: `{"id", "name", "scope_type", "parent_id", "description", "created_at",
"agent_count", "memory_count"}`. `agent_count` counts agents whose chain includes the scope.

## Policies (admin)

| Method | Path | Body / answer |
|--------|------|---------------|
| GET | `/api/v1/policies` | `{"policies": [policy]}` |
| POST | `/api/v1/policies` | `{"name", "effect", "conditions", "priority"?, "description"?}` → `201` policy |
| GET | `/api/v1/policies/:id` | policy |
| PUT | `/api/v1/policies/:id` | any field, plus `"enabled"` → policy |
| DELETE | `/api/v1/policies/:id` | `204` |

- `effect`: `allow` or `deny`.
- `conditions`: a list of `{"condition_type", "value"}`; all must match. `value` may list
  alternatives separated by commas. Types:
  - `action`: `read`, `query` (list and search), `write` (create), `update`, `delete`;
  - `agent`: agent ids;
  - `scope`: scope ids or `global`;
  - `scope_type`: `global`, `org`, `team`, `agent`.
- An empty `conditions` list matches every request.
- Invalid effects, types or values answer `400`. Disabled policies are kept but not enforced.

Example: forbid deleting memories in team scopes, except for one agent:

```json
{"name": "keep-team-memories", "effect": "deny", "priority": 0,
 "conditions": [{"condition_type": "action", "value": "delete"},
                {"condition_type": "scope_type", "value": "team"}]}
{"name": "lead-may-delete", "effect": "allow", "priority": 10,
 "conditions": [{"condition_type": "agent", "value": "2c9f…"}]}
```

## Audit log (admin or `audit`)

### `GET /api/v1/audit`

Query parameters, all optional: `agent_id`, `action`, `result` (`allowed`/`denied`), `from` and
`to` (RFC 3339), `page` (from 1, default 1), `per_page` (default 50, at most 500; larger
values are lowered to 500).

Answers `{"entries": [entry], "total", "page", "per_page"}`, newest first. Entry:
`{"id", "timestamp", "agent_id", "agent_name", "action", "resource_type", "resource_id",
"result", "details"}`. Successful changes are recorded as `allowed`; every `401`/`403` as
`denied` with the reason. Token rotations appear as action `rotate_token` under the agent that
made them. Tokens are never recorded. `aidb-mcp` keeps a separate audit log in its own store.

The server deletes entries older than 90 days at startup and then hourly; change this with
`aidb start --audit-retention-days N` or `AIDB_AUDIT_RETENTION_DAYS` (`0` keeps every entry).

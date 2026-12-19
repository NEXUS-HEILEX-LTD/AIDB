# Security Policy

## Supported versions

AIDB is pre-1.0 software under active development. Security fixes are made on the `main`
branch only; there are no maintained release branches yet.

## Reporting a vulnerability

**Do not report security vulnerabilities through public GitHub issues, pull requests or
discussions.**

Report them privately with GitHub's vulnerability reporting: open the repository's
[Security tab](https://github.com/NEXUS-HEILEX-LTD/AIDB/security) and choose
**Report a vulnerability**, or go straight to
<https://github.com/NEXUS-HEILEX-LTD/AIDB/security/advisories/new>.

Please include:

- the affected component (the `aidb` server and REST API, `aidb-mcp`, storage, WAL or
  backups, the query language, or the admin UI) and the commit or version;
- steps to reproduce, or a proof of concept;
- what an attacker gains, for example reading another agent's memories, bypassing a
  capability check, or corrupting stored data.

What to expect:

- an acknowledgement within 5 working days;
- for confirmed issues, a fix or mitigation plan and a disclosure date agreed with you;
- credit in the published advisory, unless you prefer to stay anonymous.

Please allow reasonable time for a fix before any public disclosure, and do not access or
change data that is not yours while investigating.

## Scope

In scope:

- authentication or authorization bypasses, and privilege escalation between agents or scopes;
- memories or metadata exposed across scopes, through the REST API, MemQL or `aidb-mcp`;
- data corruption or loss caused by crafted input: API requests, queries, WAL segments or
  backup archives;
- injection in the admin UI.

Out of scope:

- denial of service by request volume (AIDB has no per-client rate limiting; see below);
- attacks that need the admin token, filesystem access to the data directory, or control of
  the environment `aidb-mcp` is launched with;
- vulnerabilities in dependencies with no exploitable path in AIDB. Report those upstream;
  Dependabot tracks dependency updates here.

## Hardening a deployment

- **Admin token.** The first `aidb start` prints the admin token once. Keep it in a secret
  manager, or choose your own with `AIDB_ADMIN_TOKEN`. Whoever holds it controls every agent
  and scope.
- **Agent tokens.** Give each agent only the capabilities it needs. Tokens can be issued with
  an expiry (`token_ttl_days`) and rotated with `POST /api/v1/agents/:id/token`, which revokes
  the old token immediately.
- **Network exposure.** The server binds to `127.0.0.1` by default. Before exposing it, enable
  TLS (`--tls-cert` and `--tls-key`) or put it behind a TLS-terminating reverse proxy, and
  rate-limit requests at that proxy.
- **Data at rest.** RocksDB files, the WAL and backup archives are not encrypted. Restrict
  access to the data directory (`~/.aidb` by default) and to wherever you keep backups.
- **MCP server.** `aidb-mcp` trusts the identity it is launched with (`AGENT_ID` and the
  `[agents]` section of `~/.aidb/config.toml`). Give high trust levels only to agents you
  control.
- **Embedding providers.** With a remote embedding provider configured, memory text is sent
  to that provider. Use no provider, or `mock`, for data that must stay on the machine.

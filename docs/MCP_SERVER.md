# MCP server

`aidb-mcp` gives an AI assistant a knowledge graph that lasts between sessions: named
entities, observations about them, and relations between them. It speaks the
[Model Context Protocol](https://modelcontextprotocol.io) over stdio.

Its tools include the nine of the MCP
[reference memory server](https://github.com/modelcontextprotocol/servers/tree/main/src/memory),
under the same names. Unlike that server, it keeps the graph in RocksDB, checks every call
against the agent's trust level and scopes, and can search by meaning.

## Setup

1. Build it:

   ```bash
   cargo build --release -p aidb-mcp    # writes target/release/aidb-mcp
   ```

2. Add it to your client. This block works in Claude Desktop's `claude_desktop_config.json`
   and in a `.mcp.json` file for Claude Code:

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

3. Give the agent write access in `~/.aidb/config.toml`:

   ```toml
   [agents.my-assistant]
   trust = 2
   scopes = ["global"]
   ```

Don't skip step 3. An agent without an entry runs with trust 0 and no scopes: it can read
global entities, but store only `Session`, `Thought` and `Cache` entities.

### Environment variables

| Variable | Default | Meaning |
|----------|---------|---------|
| `AGENT_ID` | `<AGENT_TYPE>-<process id>` | The agent's name. It owns the entities it creates. |
| `AGENT_TYPE` | `anonymous` | The agent's role, such as `assistant` |
| `AIDB_DATA_DIR` | `~/.aidb/mcp` | Where the graph is stored |

The agent's settings come from the first section that exists: `[agents.<AGENT_ID>]`,
`[agents.<AGENT_TYPE>]`, then `[agents.default]`.

### One client at a time

Each running client starts its own `aidb-mcp`, and RocksDB lets only one process open a data
directory. A second `aidb-mcp` on the same directory exits with a `LOCK` error. Either run the
clients in turn, or give each its own `AIDB_DATA_DIR`, and so its own graph. For several
agents at once, use the [REST API](API_REFERENCE.md).

The MCP server and the REST server don't share data: by default the REST server uses
`~/.aidb/server`.

## Tools

| Tool | What it does |
|------|--------------|
| `create_entities` | Adds entities. A name that already exists is skipped. |
| `create_relations` | Adds relations between entities |
| `add_observations` | Adds observations to an entity |
| `delete_entities` | Deletes entities and their relations |
| `delete_observations` | Deletes observations from an entity |
| `delete_relations` | Deletes relations |
| `read_graph` | Returns everything the agent may see. The answer grows with the graph. |
| `search_nodes` | Finds at most 20 entities for a `query`. `projection` sets how much of each comes back: `minimal`, `summary` (the default) or `full`. `limit` lowers the count. |
| `open_nodes` | Returns entities by name |
| `get_stats` | Counts entities by type, with the oldest, newest and most recently used |
| `audit_graph` | Reports relations to missing entities, names that differ only in case, entities without observations, and entities nobody has used for long. `fix: true` (trusted agents only) removes the relations to missing entities. |

Limits: names and scopes up to 512 bytes, types up to 128 bytes, observations up to 64 KiB
each and 1,000 per entity, and 1,000 items per call.

## Access control

Every entity belongs to a scope, chosen from its type when it is created:

| Entity type | Scope |
|-------------|-------|
| `Rule`, `Person`, `Identity`, `RuleCollection`, `BestPractice` | `global` |
| `Project` | its own name |
| `Session`, `Thought`, `Cache` | `session_<AGENT_ID>`, which only that agent and trusted agents can read |
| anything else | the agent's first scope other than `global`; for trusted agents, the first one listed |

An agent's `trust` decides what it may do:

| Trust | Reads | Writes |
|-------|-------|--------|
| 0 or 1 | global entities, its own, and those in its scopes, unless restricted | its own entities and those in its scopes, never global ones |
| 2 or more ("trusted") | everything | everything |

An entity can be restricted further when it is created:

```json
{"name": "Deploy_Keys", "entityType": "Project", "observations": ["Kept in the vault"],
 "access": {"trust_required": 1, "roles_denied": ["worker"]}}
```

It is then hidden from agents whose trust is below `trust_required`, or whose `AGENT_TYPE` is
in `roles_denied`, even if they hold its scope. Its owner and trusted agents still see it.

- A hidden entity answers exactly like a missing one, in every tool.
- A call is checked as a whole: if one item is refused, nothing in the call is applied.
- Creating an entity whose name is taken is skipped, so an agent can tell that a name exists
  even when it may not see the entity.
- Every change and every refusal is written to the audit log in the MCP server's own store.

The identity and trust come from whoever starts the process. They keep agents from damaging
each other's data, but they are not a security boundary against someone who can edit the
client's configuration.

## Search by meaning

Without a provider, `search_nodes` matches keywords. To search by meaning, add one to
`~/.aidb/config.toml`:

```toml
[embedding]
provider = "openai/text-embedding-3-small"   # or cohere/…, voyage/…
api_key = "${OPENAI_API_KEY}"                # read from the environment
```

The text of your entities and queries is then sent to that provider. An unknown provider or a
missing key stops the server at startup. Embeddings are stored with the graph, so a restart
doesn't compute them again. If a search by meaning finds fewer than five entities, keyword
matches are added.

## Decay

Every entity has a decay score from 0 to 1. It is 1.0 right after a read and then halves every
*effective half-life*, which grows the more often the entity is read:

```text
effective_half_life = half_life × (1 + ln(1 + access_count))
decay_score         = 0.5 ^ (days_since_last_access / effective_half_life)
```

| Type | Half-life |
|------|-----------|
| `Rule` | 90 days |
| `Decision`, `Project` | 45 days |
| `Lesson`, and any other type | 30 days |
| `Session` | 7 days |
| `Cache` | 1 day |
| `Person` | never decays |

Scores are refreshed hourly. The score also sets a tier: hot (0.7 and up), warm (0.3 to 0.7)
or cold. Tiers are only labels today: `audit_graph` lists cold entities, but nothing archives
or summarizes them yet.

## Importing a graph

`migrate` imports a JSONL file with one entity or relation per line, the format the reference
memory server writes to its `memory.jsonl`:

```text
{"type":"entity","name":"Project_X","entityType":"Project","observations":["Uses Rust"]}
{"type":"relation","from":"Project_X","to":"Alice","relationType":"owned_by"}
```

Stop `aidb-mcp` first, then:

```bash
cargo run --release -p aidb-mcp --bin migrate -- memory.jsonl           # only reports
cargo run --release -p aidb-mcp --bin migrate -- memory.jsonl --apply   # imports
```

- Entities without an `access` block are imported with `trust_required` 2, so only trusted
  agents see them.
- Entities that already exist are reported as conflicts and kept. `--merge` adds the new
  observations to those of the same type.
- `Session`, `Thought` and `Cache` entities are skipped unless you pass `--include-ephemeral`.
- `--apply` refuses a file with unreadable lines unless you pass `--allow-parse-errors`.
- `--report FILE` writes the report as JSON.

## Looking inside the store

The `aidb` command works on the MCP server's store too. `stats`, `status` and `export` open it
read-only, so they also work while `aidb-mcp` runs:

```bash
aidb --data-dir ~/.aidb/mcp stats
```

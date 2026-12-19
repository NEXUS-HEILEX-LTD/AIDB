#!/bin/bash
#
# Import a knowledge graph into the store of the MCP server (aidb-mcp)
#
# Reads entities and relations from a JSONL file, such as the memory.jsonl of the
# MCP reference memory server, with the Rust `migrate` tool
# (crates/mcp/src/bin/migrate.rs). It is built on first use.
#
# Usage: ./scripts/import-knowledge-graph.sh <input_file> [data_dir] [migrate flags...]
#
# By default it only validates and prints a report (conflicts, repeated names,
# ephemeral Session/Thought/Cache entities, dangling relations); nothing is
# written. Pass --apply to import, plus --merge, --include-ephemeral,
# --allow-parse-errors or --report FILE as needed.
#
# data_dir defaults to $AIDB_DATA_DIR, else ~/.aidb/mcp
#
# Stop aidb-mcp first: RocksDB lets only one process open a store.

set -euo pipefail

if [ $# -eq 0 ]; then
    echo "Usage: $0 <input_file> [data_dir] [migrate flags...]" >&2
    exit 2
fi

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
INPUT_FILE="$1"
DATA_DIR="${2:-${AIDB_DATA_DIR:-$HOME/.aidb/mcp}}"
MIGRATE="$REPO_DIR/target/release/migrate"

if [ ! -f "$INPUT_FILE" ]; then
    echo "Error: Input file not found: $INPUT_FILE" >&2
    exit 1
fi

if [ ! -x "$MIGRATE" ]; then
    echo "Building the migrate tool..."
    (cd "$REPO_DIR" && cargo build --release -p aidb-mcp --bin migrate)
fi

"$MIGRATE" "$INPUT_FILE" "$DATA_DIR" "${@:3}"

if [[ " ${*:3} " == *" --apply "* ]]; then
    echo ""
    echo "Next steps:"
    echo "  1. Point your MCP client at $REPO_DIR/target/release/aidb-mcp"
    echo "     (set AIDB_DATA_DIR=$DATA_DIR if you used a non-default data dir)"
    echo "  2. Restart the MCP client"
fi

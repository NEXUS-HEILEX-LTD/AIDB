# AIDB admin UI

The web interface for an AIDB server: browse and edit memories, run MemQL queries, and
manage agents, scopes, policies and the audit log. It is a React and TypeScript app built
with Vite.

## Development

```bash
npm ci
npm run dev      # http://localhost:5173; requests to /api go to http://127.0.0.1:8080
```

Start a server in another terminal, for example
`cargo run -p aidb-server -- --data-dir /tmp/aidb-dev start`, and paste the admin token it
prints into the Settings page. The UI keeps the token in this tab's session storage only, so
it is gone when the tab closes.

## Checks and production build

```bash
npm run lint
npm run build    # writes dist/
```

Serve the build from the AIDB server with `aidb start --ui-dir frontend/dist`.

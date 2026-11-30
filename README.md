# AssistDMS

Self-hosted document intelligence that runs entirely on your own hardware. The design is in [SPEC.md](SPEC.md).

Status: **M0 skeleton.** Local accounts, sessions, library membership and roles, the API and a minimal web UI. No document ingestion yet.

## Run with Docker Compose

```sh
mkdir -m 700 -p deploy/secrets
(umask 022; openssl rand -hex 32 > deploy/secrets/db_password)
docker compose -f deploy/compose.yaml up -d --build

# Create the first admin. The password is read from stdin.
read -rs PW && printf '%s\n' "$PW" | docker compose -f deploy/compose.yaml exec -T web assistdms create-user admin --admin
```

Open http://localhost:8080.

- The password file is mode 0644 so the container user (uid 10001) can read it. The 0700 directory keeps other host users out.
- The stack listens on localhost only. Session cookies are `Secure`, so access from other LAN devices needs HTTPS in front (SPEC.md §11.2).
- `serve` applies database migrations on start.

## Develop

You need Rust 1.93 or later, Node 24 and Docker.

```sh
docker run -d --name assistdms-pg -e POSTGRES_PASSWORD=dev -p 127.0.0.1:5432:5432 pgvector/pgvector:0.8.7-pg18-trixie
export DATABASE_URL=postgres://postgres:dev@127.0.0.1:5432/postgres

cargo test                                        # each test creates a throwaway database
printf '%s\n' 'a long dev password' | cargo run -- create-user admin --admin
cargo run -- serve                                # API on 127.0.0.1:8080

cd frontend && npm ci && npm run dev              # UI on http://localhost:5173, proxies /api
```

The `assistdms` binary has three commands: `serve`, `migrate` and `create-user <username> [--admin]`. It reads these environment variables:

| Variable | Purpose |
|---|---|
| `DATABASE_URL` | PostgreSQL connection URL (required) |
| `DATABASE_PASSWORD_FILE` | File with the database password, kept out of the URL |
| `LISTEN` | Listen address, default `127.0.0.1:8080` |
| `STATIC_DIR` | Built frontend to serve; without it only the API is served |
| `RUST_LOG` | Log filter, default `info` |

## Layout

| Path | Contents |
|---|---|
| `crates/assistdms` | Rust server and CLI: API, auth, library scope |
| `migrations` | SQL migrations, embedded in the binary |
| `frontend` | Vue 3 app with the web/PWA platform adapter |
| `deploy` | Dockerfile and Compose file |

# AssistDMS

Self-hosted document intelligence that runs entirely on your own hardware. The design is in [SPEC.md](SPEC.md).

Status: **M1 catalog.** Local accounts and library roles; read-only archive and inbox sources that are scanned, hashed and catalogued into documents and revisions; browser uploads to inboxes; a durable job queue. No text extraction or search yet.

## Run with Docker Compose

```sh
mkdir -m 700 -p deploy/secrets
(umask 022; openssl rand -hex 32 > deploy/secrets/db_password)
mkdir -p deploy/data/archive deploy/data/inbox
sudo chown 10001 deploy/data/inbox    # the web container writes uploads here
docker compose -f deploy/compose.yaml up -d --build

# Create the first admin. The password is read from stdin.
read -rs PW && printf '%s\n' "$PW" | docker compose -f deploy/compose.yaml exec -T web assistdms create-user admin --admin
```

Open http://localhost:8080, create a library, and add a source on mount `archive` or `inbox`.

- Point `ARCHIVE_DIR` and `INBOX_DIR` at your real folders instead of `deploy/data/...`. The archive is mounted read-only everywhere. The inbox is writable only for the web container, for uploads. Files must be readable by uid 10001.
- The worker scans each source every 10 minutes, and when you press "Scan now". A file is catalogued once it has not changed for 30 seconds.
- A file that disappears is marked missing only after two complete scans and 24 hours. A failed, unmounted or empty source never marks anything missing.
- The password file is mode 0644 so the container user (uid 10001) can read it. The 0700 directory keeps other host users out.
- The stack listens on localhost only. Session cookies are `Secure`, so access from other LAN devices needs HTTPS in front (SPEC.md §11.2).
- `serve` and `worker` apply database migrations on start.

## Develop

You need Rust 1.94 or later, Node 24 and Docker.

```sh
docker run -d --name assistdms-pg -e POSTGRES_PASSWORD=dev -p 127.0.0.1:5432:5432 pgvector/pgvector:0.8.7-pg18-trixie
export DATABASE_URL=postgres://postgres:dev@127.0.0.1:5432/postgres

cargo test                                        # each test creates a throwaway database
printf '%s\n' 'a long dev password' | cargo run -- create-user admin --admin
MOUNTS=nas=$HOME/Documents cargo run -- serve    # API on 127.0.0.1:8080
MOUNTS=nas=$HOME/Documents cargo run -- worker   # scans and other jobs

cd frontend && npm ci && npm run dev              # UI on http://localhost:5173, proxies /api
```

The `assistdms` binary has four commands: `serve`, `worker`, `migrate` and `create-user <username> [--admin]`. It reads these environment variables:

| Variable | Purpose |
|---|---|
| `DATABASE_URL` | PostgreSQL connection URL (required) |
| `DATABASE_PASSWORD_FILE` | File with the database password, kept out of the URL |
| `LISTEN` | Listen address, default `127.0.0.1:8080` |
| `STATIC_DIR` | Built frontend to serve; without it only the API is served |
| `MOUNTS` | Mount aliases for sources, as `name=/path,name2=/path2` |
| `SETTLE_SECONDS` | How long a file must be unchanged before it is hashed, default 30 |
| `MISSING_GRACE_SECONDS` | How long a vanished file stays available, default 86400 |
| `MAX_UPLOAD_MIB` | Upload size limit, default 250 |
| `RUST_LOG` | Log filter, default `info` |

## Layout

| Path | Contents |
|---|---|
| `crates/assistdms` | Rust server, worker and CLI: API, auth, library scope, scanner, job queue |
| `migrations` | SQL migrations, embedded in the binary |
| `frontend` | Vue 3 app with the web/PWA platform adapter |
| `deploy` | Dockerfile and Compose file |

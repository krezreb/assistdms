# AssistDMS

Self-hosted document intelligence that runs entirely on your own hardware. The design is in [SPEC.md](SPEC.md).

Status: **M6 assistant.** Local accounts and library roles; read-only archive and inbox sources that are scanned, hashed and catalogued; browser uploads to inboxes; a durable job queue. Every PDF, JPEG, PNG and TIFF is turned into per-page text (Poppler for PDF text, Tesseract OCR in English for scans and images), searchable by words and by identifiers in any punctuation. Documents have a page viewer, editable metadata and an installable PWA. Search also finds passages by meaning, using a local embedding model in Ollama, fused with word search. A local instruction model classifies documents and suggests typed details (invoice numbers, totals, medications, ...) and the people and organizations involved, each with the quote it came from, for you to confirm or reject. Inbox files get a proposed archive folder and file name from your filing rules; after you approve the exact path, a separate filer service moves the file safely, and can undo it. The Ask page answers questions from your documents with a local model, citing pages, and computes counts and invoice totals itself.

## Run with Docker Compose

```sh
make dbinit        # data folders, database password, PostgreSQL and migrations (safe to repeat)
make up            # start; another port: make up WEB_PORT=8599
make up_build      # rebuild the images first (after pulling new code)
make down          # stop (keeps your files, the database and the models)

# Download the models into the ollama volume (needs internet once; ~640 MB + ~2.5 GB).
docker compose -f deploy/compose.yaml --profile setup run --rm ollama-pull

make setpassword   # create the first admin, asking for the password twice
```

There are no default credentials. `make setpassword` also resets a forgotten password and signs that user out everywhere; `make setpassword user=bob` does it for another account (`admin=1` makes it an instance admin). Without make, the same steps are `assistdms set-password <user> [--admin]` with the password on stdin, run in the `web` container.

Open http://localhost:8080, create a library, and add a source by picking a folder under the `archive` or `inbox` mount. Library admins can remove a source again: its files stay on disk, and documents found only there leave the library with their details and reviews. To use another port, set `WEB_PORT` (e.g. `make up WEB_PORT=9090`, or set it in `deploy/.env`: `cp deploy/.env.tpl deploy/.env` gives a commented template of every setting). `WEB_BIND` (default `127.0.0.1`) sets the host address it listens on.

- Point `ARCHIVE_DIR` and `INBOX_DIR` at your real folders instead of `deploy/data/...`. The archive is mounted read-only everywhere. The inbox is writable only for the web container, for uploads. Files must be readable by uid 10001.
- The worker scans each source every 10 minutes, and when you press "Scan now". A file is catalogued once it has not changed for 30 seconds, then its text is extracted.
- The worker parses untrusted files: it copies each original to a private `/tmp`, checks its hash, and runs Poppler and Tesseract there with memory, CPU and time limits. Its network reaches only PostgreSQL. Password-protected, damaged and oversize files are marked failed with the reason; other documents carry on.
- Semantic search: the worker embeds every document with `EMBED_MODEL` (default `qwen3-embedding:0.6b`) and switches search to it when done. Until then, and whenever Ollama or the model is unavailable, search falls back to words only and says so. To change model, pull the new one, set `EMBED_MODEL` and restart: the old model keeps serving while the new one is built, then an instance admin presses "Use for search" under "Search models". Ollama has no network route out.
- Analysis: with `CHAT_MODEL` (default `qwen3:4b`) the worker classifies each document and extracts details and names. Everything is a suggestion with its evidence quote, checked against the page text; confirm, correct or reject them on the document page or under Review. Fields you edit and facts you confirm or reject are kept when documents are processed again. On a CPU expect about a minute per document; set `CHAT_MODEL=` (empty) to switch analysis off. To use an NVIDIA GPU, add `gpus: all` to the `ollama` service.
- Filing (review only): add filing rules under Inbox → Filing rules, e.g. type `invoice` → `Finances/{year}/{issuer}/{date} - {issuer} - {invoice_number}`. Each inbox file gets a proposed path built only from confirmed details or suggestions whose quote was found in the text; missing or conflicting details, existing files (in any letter case) and already-filed copies block approval. Nothing moves until you approve the exact path. The approval is refused if the rule, the details or the file changed since you saw it.
- The `filer` service is the only one with write access to the archive. It re-checks your permission, the pause switch and the file's SHA-256, copies to a hidden temporary file next to the target, verifies it, and publishes with a hard link, which never replaces an existing file. The inbox original is removed only if it is still exactly the file that was copied; otherwise both copies stay and the history says so. The destination filesystem must support hard links; where it does not (some SMB/NFS shares), filing fails without changing anything. Each step is journalled, so a restart resumes from the journal. Undo moves an unchanged file back if its original inbox name is free.
- Ask: the model first turns the question into a plan (one of three fixed tools: count documents, list documents, or sum invoice totals, plus type, date and issuer filters), which is validated; the tool is ordinary SQL over your libraries. Relevant passages are added as numbered evidence, the answer streams in, and every citation is checked: invented ones and uncited statements are flagged. Totals are exact decimals per currency, count each invoice number once, and list invoices without a total, unconfirmed totals and undated documents. Questions and answers are not saved. One answer runs at a time; others wait.
- On an 8 GB NVIDIA GPU (SPEC.md §10.2), add `gpus: all` to `ollama`, pull a larger model and set `ASK_MODEL=qwen3:8b`; keep `ASK_CONTEXT_TOKENS=4096` until you have measured memory. Each answer reports time to first token and tokens per second.
- Pausing an inbox's filing stops approvals and pending moves; files keep being indexed and proposed.
- Page previews live in the `cache` volume. They are derived data; "Extract text again" rebuilds them.
- A file that disappears is marked missing only after two complete scans and 24 hours. A failed, unmounted or empty source never marks anything missing.
- The password file is mode 0644 so the container user (uid 10001) can read it. The 0700 directory keeps other host users out.
- The stack listens on localhost only. Session cookies are `Secure`, so access from other LAN devices needs HTTPS in front (SPEC.md §11.2). Installing the PWA also needs HTTPS (or localhost). Its service worker caches only the app shell, never documents or API responses; offline it shows a disconnected page.
- `serve` and `worker` apply database migrations on start.

## Develop

You need Rust 1.94 or later, Node 24, Docker, and for extraction `poppler-utils`, `tesseract-ocr`, `tesseract-ocr-eng` and `libtiff-tools` (Debian/Ubuntu package names).

```sh
docker run -d --name assistdms-pg -e POSTGRES_PASSWORD=dev -p 127.0.0.1:5432:5432 pgvector/pgvector:0.8.7-pg18-trixie
export DATABASE_URL=postgres://postgres:dev@127.0.0.1:5432/postgres

cargo test                                        # each test creates a throwaway database; needs the tools above
printf '%s\n' 'a long dev password' | cargo run -- create-user admin --admin
MOUNTS=nas=$HOME/Documents cargo run -- serve    # API on 127.0.0.1:8080
MOUNTS=nas=$HOME/Documents cargo run -- worker   # scans and other jobs
MOUNTS=nas=$HOME/Documents cargo run -- filer    # executes approved filings (writes to sources)

# Optional, for semantic search: Ollama with an embedding model, then add to serve and worker:
#   OLLAMA_URL=http://127.0.0.1:11434 EMBED_MODEL=qwen3-embedding:0.6b CHAT_MODEL=qwen3:4b
docker run -d --name assistdms-ollama -p 127.0.0.1:11434:11434 ollama/ollama:0.40.19
docker exec assistdms-ollama ollama pull qwen3-embedding:0.6b
docker exec assistdms-ollama ollama pull qwen3:4b

cd frontend && npm ci && npm run dev              # UI on http://localhost:5173, proxies /api
```

The `assistdms` binary has six commands: `serve`, `worker`, `filer`, `migrate`, `create-user <username> [--admin]` and `set-password <username> [--admin]`. It reads these environment variables:

| Variable | Purpose |
|---|---|
| `DATABASE_URL` | PostgreSQL connection URL (required) |
| `DATABASE_PASSWORD_FILE` | File with the database password, kept out of the URL |
| `LISTEN` | Listen address, default `127.0.0.1:8080` |
| `STATIC_DIR` | Built frontend to serve; without it only the API is served |
| `MOUNTS` | Mount aliases for sources, as `name=/path,name2=/path2` |
| `SETTLE_SECONDS` | How long a file must be unchanged before it is hashed, default 30 |
| `MISSING_GRACE_SECONDS` | How long a vanished file stays available, default 86400 |
| `MAX_FILE_MIB` | Largest file accepted for upload or text extraction, default 250 |
| `MAX_PAGES` | Documents with more pages fail extraction as oversize, default 500 |
| `OLLAMA_URL` | Local Ollama, e.g. `http://127.0.0.1:11434`; without it search is words only |
| `EMBED_MODEL` | Ollama embedding model the worker builds, e.g. `qwen3-embedding:0.6b` |
| `CHAT_MODEL` | Ollama instruction model for classification and extraction, e.g. `qwen3:4b`; unset disables analysis |
| `ASK_MODEL` | Ollama model for assistant answers; default `CHAT_MODEL` |
| `ASK_CONTEXT_TOKENS` | Context window for answers, default 4096 |
| `CACHE_DIR` | Page previews; shared by `serve` (read) and `worker` (write). Default: a folder in the system temp dir |
| `RUST_LOG` | Log filter, default `info` |

## Layout

| Path | Contents |
|---|---|
| `crates/assistdms` | Rust server, worker and CLI: API, auth, library scope, scanner, job queue, extraction, embeddings, search, analysis, review, filing and the assistant |
| `crates/assistdms/tests/fixtures` | Sample documents for extraction tests, and `make.py` that regenerates them |
| `migrations` | SQL migrations, embedded in the binary |
| `frontend` | Vue 3 app with the web/PWA platform adapter |
| `deploy` | Dockerfile and Compose file |

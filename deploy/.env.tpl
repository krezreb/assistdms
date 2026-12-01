# Settings for deploy/compose.yaml. Copy to deploy/.env (git-ignored) and uncomment what you
# change; Compose reads it automatically. The values shown are the defaults.

# Web UI: host port, and the host address it listens on. Anything beyond 127.0.0.1 makes it
# reachable from the LAN, which needs HTTPS in front (login cookies are HTTPS-only).
#WEB_PORT=8080
#WEB_BIND=127.0.0.1

# Your document folders. The archive is read-only except for the filer; the inbox receives
# uploads and scanner drops. Both must be readable and writable by uid 10001.
#ARCHIVE_DIR=./data/archive
#INBOX_DIR=./data/inbox

# Local models in Ollama (pulled by the ollama-pull setup step).
# Embeddings for semantic search.
#EMBED_MODEL=qwen3-embedding:0.6b
# Classification and detail extraction. Set to empty (CHAT_MODEL=) to switch analysis off.
#CHAT_MODEL=qwen3:4b
# Assistant answers; empty means CHAT_MODEL. On an 8 GB GPU, e.g. qwen3:8b.
#ASK_MODEL=
#ASK_CONTEXT_TOKENS=4096

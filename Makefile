# Common Docker Compose tasks; run from the repository root. See README.md.
SHELL := /bin/bash
COMPOSE := docker compose -f deploy/compose.yaml
PG_IMAGE := pgvector/pgvector:0.8.7-pg18-trixie

# Account for `make setpassword`. The `admin` account is always an instance admin; admin=1
# makes another account one too (it never removes admin rights).
user ?= admin
ADMIN_FLAG := $(if $(or $(admin),$(filter admin,$(user))),--admin)

.PHONY: help dbinit up up_build down setpassword

help:
	@echo "make dbinit                  data folders, database password, PostgreSQL and migrations"
	@echo "make up [WEB_PORT=8080]      start everything in the background"
	@echo "make up_build [WEB_PORT=...] rebuild the images, then start (after code changes)"
	@echo "make down                    stop and remove the containers (data and volumes are kept)"
	@echo "make setpassword [user=admin] [admin=1]"
	@echo "                             set (or create) a user's password; signs out its sessions"

# Safe to repeat: keeps an existing password file, and (re)applies it to the database, so the
# file and PostgreSQL always agree.
dbinit:
	mkdir -p deploy/data/archive deploy/data/inbox
	docker run --rm -v "$(CURDIR)/deploy/data:/d" $(PG_IMAGE) chown 10001 /d/archive /d/inbox
	@if [ -s deploy/secrets/db_password ]; then \
	  echo "keeping deploy/secrets/db_password"; \
	else \
	  mkdir -m 700 -p deploy/secrets && (umask 022; openssl rand -hex 32 > deploy/secrets/db_password) && \
	  echo "created deploy/secrets/db_password"; \
	fi
	$(COMPOSE) up -d --wait postgres
	@# Sent on stdin, so the password never appears in a process list.
	@printf "ALTER USER assistdms PASSWORD '%s';\n" "$$(cat deploy/secrets/db_password)" | \
	  $(COMPOSE) exec -T postgres psql -q -U assistdms -d assistdms
	$(COMPOSE) build web
	$(COMPOSE) run --rm web migrate

up up_build:
	@test -s deploy/secrets/db_password || { echo "Run 'make dbinit' first." >&2; exit 1; }
	$(if $(WEB_PORT),WEB_PORT=$(WEB_PORT)) $(COMPOSE) up -d $(if $(filter up_build,$@),--build)
	@echo "AssistDMS: http://$$($(COMPOSE) port web 8080)"

down:
	$(COMPOSE) down

setpassword:
	@read -rsp "New password for $(user): " pw; echo; \
	read -rsp "Repeat it: " again; echo; \
	if [ "$$pw" != "$$again" ]; then echo "The passwords differ." >&2; exit 1; fi; \
	printf '%s\n' "$$pw" | $(COMPOSE) run --rm -T web set-password '$(user)' $(ADMIN_FLAG)

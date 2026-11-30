# Build from the repo root: docker build -f deploy/Dockerfile .
FROM node:24.22.3-trixie-slim AS web
WORKDIR /src
COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci
COPY frontend/ ./
RUN npm run build

FROM rust:1.94.1-slim-trixie AS server
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY migrations migrations
RUN cargo build --release --locked

FROM debian:trixie-20261123-slim
RUN useradd --uid 10001 --no-create-home assistdms
COPY --from=server /src/target/release/assistdms /usr/local/bin/assistdms
COPY --from=web /src/dist /app/web
USER 10001
ENV LISTEN=0.0.0.0:8080 STATIC_DIR=/app/web
EXPOSE 8080
ENTRYPOINT ["assistdms"]
CMD ["serve"]

# Build: docker build -f deploy/Dockerfile -t cairn .
FROM rust:1-slim-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends g++ && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN cargo build --release --locked && strip target/release/cairn

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 10001 --create-home --home-dir /data cairn
COPY --from=build /src/target/release/cairn /usr/local/bin/cairn
USER 10001
# Graphs in /data/tenants/<tenant>/graph.db, the embedding model in /data/hf.
ENV CAIRN_DATA=/data HF_HOME=/data/hf XDG_CONFIG_HOME=/nonexistent CAIRN_TOKENS_FILE=/etc/cairn/tokens
EXPOSE 8080
ENTRYPOINT ["cairn", "serve", "--http", "0.0.0.0:8080"]

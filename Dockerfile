# syntax=docker/dockerfile:1
FROM rust:1-slim AS build
RUN apt-get update && apt-get install -y --no-install-recommends git gcc libc6-dev && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY assets ./assets
COPY migrations ./migrations
RUN cargo build --release && strip target/release/pley302

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/pley302 /usr/local/bin/pley302
WORKDIR /data
ENV PLEY302_CONFIG=/data/config.yaml
EXPOSE 8096 15896
ENTRYPOINT ["pley302"]

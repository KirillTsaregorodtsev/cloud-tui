FROM docker.io/library/rust:1-bookworm AS build
WORKDIR /work
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --locked --release

FROM docker.io/library/debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /work/target/release/cloud-tui /usr/local/bin/cloud-tui
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/cloud-tui"]

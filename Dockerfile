FROM rust:1-slim-bookworm AS builder

WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY migrations ./migrations

RUN cargo build --release --locked

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system wesclass \
    && useradd --system --gid wesclass --no-create-home wesclass

COPY --from=builder /app/target/release/wesclass-backend /usr/local/bin/wesclass-backend

USER wesclass
WORKDIR /app
ENV BIND_ADDR=0.0.0.0:8080
EXPOSE 8080

CMD ["wesclass-backend"]

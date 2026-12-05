FROM rust:alpine AS builder
RUN apk add --no-cache musl-dev gcc
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src && echo 'fn main() {}' > src/main.rs && cargo build --release --locked && rm -rf src
COPY llms.txt llms-full.txt openapi.yaml ./
COPY .well-known ./.well-known
COPY src ./src
RUN touch src/main.rs && cargo build --release --locked

FROM judge0/judge0:1.13.1
USER root
LABEL org.opencontainers.image.source="https://github.com/arbazkhan971/fastjudge0" \
      org.opencontainers.image.description="Drop-in Rust Judge0-compatible code execution engine with built-in isolate --cg sandboxing & MCP" \
      org.opencontainers.image.licenses="MIT" \
      io.modelcontextprotocol.server.name="io.github.arbazkhan971/fastjudge0"

COPY --from=builder /src/target/release/fastjudge0 /usr/local/bin/fastjudge0
COPY harness/ /usr/local/share/fastjudge0/
RUN /usr/local/openjdk13/bin/javac /usr/local/share/fastjudge0/BatchRunner.java && \
    chmod 755 /usr/local/bin/fastjudge0 /usr/local/share/fastjudge0/*.py && \
    chmod 644 /usr/local/share/fastjudge0/*.java /usr/local/share/fastjudge0/*.class && \
    (/usr/local/openjdk13/bin/java -Xshare:dump || true)

ENV TOKEN_DB_PATH=/tmp/fastjudge0-tokens.db
EXPOSE 2358
ENTRYPOINT ["/usr/local/bin/fastjudge0"]

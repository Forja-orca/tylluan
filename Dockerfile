# Tylluan — Docker image
# Base: debian:bookworm-slim (ONNX Runtime needs glibc)
#
# Usage:
#   docker build -t tylluan:latest .
#   docker run -d --name tylluan -p 3030:3030 -v ~/.tylluan:/data tylluan:latest

# ── Stage 1: Builder ──────────────────────────────────────────────────────────
FROM node:22-bookworm-slim@sha256:bb1bfa8eeb0ecbb463fc52f1b689d147b73f53cc57ab6cf0d22eb27504e27070 AS node

FROM rust:1.99.1-bookworm@sha256:e6f2cff35d0f309acf8433b4f05878ed77092602c5065cc81801177da0bb3a9c AS builder

RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential pkg-config libssl-dev libsqlite3-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY crates/ ./crates/
COPY assets/ ./assets/
COPY docs/ ./docs/

# Dashboard build: Node sale de la imagen oficial fijada por digest
# (C-09: nada de curl|bash de nodesource en el builder).
COPY --from=node /usr/local/bin/node /usr/local/bin/node
COPY --from=node /usr/local/lib/node_modules /usr/local/lib/node_modules
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
    && ln -s ../lib/node_modules/corepack/dist/corepack.js /usr/local/bin/corepack \
    && corepack enable
COPY packages/ ./packages/
RUN cd packages/tylluan-ui-core && npm ci --ignore-scripts && npm run build
COPY dashboard/ ./dashboard/
RUN cd dashboard && pnpm install --frozen-lockfile --ignore-scripts && pnpm run build

# Oleada3-C: kernel y CLI con SQLCipher (cifrado por defecto). Builds
# separados: bundled-dashboard es solo del kernel y cargo rechaza pedirla
# para el CLI.
RUN cargo build --release --locked -p tylluan-kernel --features encryption,bundled-dashboard \
 && cargo build --release --locked -p tylluan-cli --features encryption

# ── Stage 2: Runtime ──────────────────────────────────────────────────────────
FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl unzip libssl3 libsqlite3-0 libgomp1 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -m -u 1000 tylluan

COPY --from=builder /build/target/release/tylluan-nexus /usr/local/bin/
COPY --from=builder /build/target/release/tylluan-cli /usr/local/bin/

# Install ONNX Runtime shared library based on target architecture.
#
# D204 (H-20261118-ORT-404): el .tgz de github.com/microsoft/onnxruntime dejó de
# existir (404 entero el 2026-11-18) y con él se caía esta imagen. La librería sale
# ahora de la RUEDA de onnxruntime en PyPI (`onnxruntime==1.22.0`), cuyo sha256 está
# fijado en el script y se verifica ANTES de extraer nada. Mismo script que usan
# ci.yml y scheduled-heavy-tests.yml: una sola fuente de verdad para el binario.
COPY scripts/install_onnxruntime.sh /usr/local/bin/install_onnxruntime.sh
RUN bash /usr/local/bin/install_onnxruntime.sh --dest /usr/lib

COPY tylluan.docker.toml /etc/tylluan/tylluan.toml
RUN mkdir -p /data && chown tylluan:tylluan /data

USER tylluan
WORKDIR /data
EXPOSE 3030

ENV RUST_LOG=info

VOLUME ["/data"]

HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
    CMD curl -sf http://127.0.0.1:3030/health || exit 1

ENTRYPOINT ["/usr/local/bin/tylluan-nexus"]
CMD ["--config", "/etc/tylluan/tylluan.toml"]

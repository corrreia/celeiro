# syntax=docker/dockerfile:1
FROM rust:1-trixie AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release -p celeiro-cli && cp target/release/celeiro /celeiro

FROM debian:trixie-slim AS workerd
ARG WORKERD_VERSION=1.20261209.1
RUN apt-get update && apt-get install -y --no-install-recommends curl ca-certificates && rm -rf /var/lib/apt/lists/*
COPY scripts/fetch-workerd.sh /fetch-workerd.sh
RUN WORKERD_VERSION=${WORKERD_VERSION} /fetch-workerd.sh /out

FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
 && useradd --system --home /var/lib/celeiro --create-home celeiro
COPY --from=workerd /out/workerd /usr/local/bin/workerd
COPY --from=workerd /out/workerd.LICENSE /usr/share/doc/workerd/LICENSE
COPY LICENSE /usr/share/doc/celeiro/LICENSE
COPY --from=build /celeiro /usr/local/bin/celeiro
USER celeiro
WORKDIR /var/lib/celeiro
ENV CELEIRO_LISTEN=0.0.0.0:8080 \
    CELEIRO_DATA_DIR=/var/lib/celeiro \
    CELEIRO_WORKERD_BIN=/usr/local/bin/workerd
EXPOSE 8080 8081
ENTRYPOINT ["celeiro"]
CMD ["serve"]

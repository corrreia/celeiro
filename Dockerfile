# syntax=docker/dockerfile:1
FROM rust:1-trixie AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release -p cellar-cli && cp target/release/cellar /cellar

FROM debian:trixie-slim AS workerd
ARG WORKERD_VERSION=1.20261203.1
RUN apt-get update && apt-get install -y --no-install-recommends curl ca-certificates && rm -rf /var/lib/apt/lists/*
COPY scripts/fetch-workerd.sh /fetch-workerd.sh
RUN WORKERD_VERSION=${WORKERD_VERSION} /fetch-workerd.sh /out

FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
 && useradd --system --home /var/lib/cellar --create-home cellar
COPY --from=workerd /out/workerd /usr/local/bin/workerd
COPY --from=workerd /out/workerd.LICENSE /usr/share/doc/workerd/LICENSE
COPY LICENSE /usr/share/doc/cellar/LICENSE
COPY --from=build /cellar /usr/local/bin/cellar
USER cellar
WORKDIR /var/lib/cellar
ENV CELLAR_LISTEN=0.0.0.0:8080 \
    CELLAR_DATA_DIR=/var/lib/cellar \
    CELLAR_WORKERD_BIN=/usr/local/bin/workerd
EXPOSE 8080
ENTRYPOINT ["cellar"]
CMD ["serve"]

# syntax=docker/dockerfile:1
# MXL pin: dmf-mxl/mxl release/v1.1 218ddaa0a08c12ffe75fc475ae65aa3d9eef16d7, fabrics off.

FROM ubuntu:24.04 AS mxl
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        build-essential cmake ninja-build git curl ca-certificates zip unzip tar pkg-config uuid-dev python3 \
    && rm -rf /var/lib/apt/lists/*
COPY scripts/build-mxl.sh /usr/local/bin/build-mxl.sh
RUN VCPKG_ROOT=/opt/vcpkg MXL_BUILD_DIR=/tmp/mxl /usr/local/bin/build-mxl.sh /opt/mxl \
    && rm -rf /tmp/mxl /opt/vcpkg/buildtrees /opt/vcpkg/downloads

FROM ubuntu:24.04 AS build
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        build-essential cmake curl ca-certificates git pkg-config clang libclang-dev libasound2-dev \
    && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain 1.97.0
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked --bins \
    && install -m 0755 target/release/mxl-alsa-gateway /usr/local/bin/

FROM ubuntu:24.04 AS runtime
ARG VERSION=0.0.1
ARG REVISION=unknown
ARG MXL_REVISION=218ddaa0a08c12ffe75fc475ae65aa3d9eef16d7
LABEL org.opencontainers.image.title="mxl-alsa-gateway" \
      org.opencontainers.image.description="Gateway between local ALSA audio interfaces and MXL audio flows" \
      org.opencontainers.image.source="https://github.com/reckja/mxl-alsa-gateway" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}" \
      io.dmf.mxl.revision="${MXL_REVISION}"
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        ca-certificates libstdc++6 libasound2t64 libcap2-bin \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /config && chown -R 1000:1000 /config
COPY --from=mxl /opt/mxl/lib/libmxl.so* /usr/local/lib/
COPY --from=build /usr/local/bin/mxl-alsa-gateway /usr/local/bin/
# CAP_SYS_NICE as a permitted file capability only (+p): with SYS_NICE granted by
# Kubernetes the gateway raises it for SCHED_FIFO as uid 1000; without it the
# binary still starts (SCHED_OTHER). See SPECIFICATION.md, V12.
RUN ldconfig && ldd /usr/local/lib/libmxl.so.1 | (! grep -q "not found") \
    && ldd /usr/local/bin/mxl-alsa-gateway | (! grep -q "not found") \
    && setcap cap_sys_nice+p /usr/local/bin/mxl-alsa-gateway
# Runs as uid/gid 1000 with a read-only root file system. Writable: /config
# (STATE_DIR), the MXL root and /tmp, all mounted by the deployment. Access to the
# sound card needs the group of /dev/snd (usually `audio`, gid 29) as a
# supplemental group of the pod.
USER 1000:1000
ENTRYPOINT ["/usr/local/bin/mxl-alsa-gateway"]

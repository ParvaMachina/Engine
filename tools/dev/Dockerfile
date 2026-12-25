# Development sandbox for ParvaMachina Engine.
# Every build, test and headless benchmark runs here through tools/dev/run.sh.
#
# Base image: rust:1.100.1-bookworm, pinned by digest.
FROM rust@sha256:06c6f058ead65e977c85a8efe6896e543d0785db44c185831733b58ec74084cd

ARG CARGO_DENY_VERSION=0.22.3
ARG DEV_UID=1000

# wgpu/winit Linux build headers and lavapipe (software Vulkan) for offscreen rendering.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        pkg-config \
        libxkbcommon-dev \
        libwayland-dev \
        libx11-dev \
        libvulkan1 \
        mesa-vulkan-drivers \
    && rm -rf /var/lib/apt/lists/*

RUN rustup component add rustfmt clippy \
    && cargo install cargo-deny --locked --version "${CARGO_DENY_VERSION}" --root /usr/local \
    && rm -rf /usr/local/cargo/registry /usr/local/cargo/git \
    && ln -s "$(dirname "$(rustup which cargo)")" /usr/local/toolchain-bin

# Non-root user. CARGO_HOME and the target directory live on named volumes;
# the directories are created here so new volumes inherit the right owner.
RUN useradd --create-home --uid "${DEV_UID}" --shell /bin/sh dev \
    && mkdir -p /cargo /target /work \
    && chown dev:dev /cargo /target /work

# Instruction counts of `cargo xtask perf-gate` (Cachegrind). A layer of its own,
# after the slow ones, so that adding it keeps their cache.
RUN apt-get update \
    && apt-get install -y --no-install-recommends valgrind \
    && rm -rf /var/lib/apt/lists/*

# RUSTUP_TOOLCHAIN pins the toolchain above any rust-toolchain.toml in the
# repository: the image ships exactly one toolchain and has no network to
# download another, and a repository file must not choose which binary runs.
ENV CARGO_HOME=/cargo \
    RUSTUP_TOOLCHAIN=1.100.1 \
    PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

USER dev
WORKDIR /work

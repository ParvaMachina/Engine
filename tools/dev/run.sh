#!/bin/sh
# Runs a command inside the development container.
#
#   tools/dev/run.sh build                      (re)build the image
#   tools/dev/run.sh fetch [cargo fetch args]   network ON, runs only `cargo fetch`
#   tools/dev/run.sh <command> [args...]        network OFF (--network none)
#
# Isolation:
#   - The repository is mounted at /work READ-ONLY. Only the source directories
#     listed in WRITABLE_DIRS and the root Cargo.lock are writable, so code in
#     the container cannot touch .git, .ssot, .claude, .github, tools/ or any
#     other file the host later executes or trusts.
#   - `fetch` mounts everything read-only except the Cargo.lock it resolves,
#     and bypasses rustup and any repository-selected rustc or wrapper.
#   - No other host directory is visible; capabilities are dropped.
#
# CARGO_HOME and the build output live on named volumes scoped to this
# checkout (hash of its path), so worktrees never share artifacts. Each
# workspace gets its own target directory, selected from --manifest-path.
set -eu

WRITABLE_DIRS="crates xtask prototypes games fuzz"

REPO_ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
DOCKERFILE=$REPO_ROOT/tools/dev/Dockerfile

IMAGE=parva-engine-dev
SCOPE=$(printf '%s' "$REPO_ROOT" | cksum | cut -d' ' -f1)
CARGO_VOLUME=parva-engine-cargo-home-$SCOPE
TARGET_VOLUME=parva-engine-target-$SCOPE

MEMORY_LIMIT=${PARVA_DEV_MEMORY:-16g}
BUILD_JOBS=${PARVA_DEV_JOBS:-2}
PIDS_LIMIT=${PARVA_DEV_PIDS:-4096}

usage() {
    sed -n '2,6p' "$0" | sed 's/^# \{0,1\}//' >&2
    exit 2
}

dockerfile_sum() {
    cksum < "$DOCKERFILE" | cut -d' ' -f1
}

build_image() {
    docker build \
        --build-arg "DEV_UID=$(id -u)" \
        --label "parva.dockerfile.cksum=$(dockerfile_sum)" \
        -t "$IMAGE" \
        -f "$DOCKERFILE" \
        "$REPO_ROOT"
}

[ $# -gt 0 ] || usage

if [ "$1" = "build" ]; then
    build_image
    exit 0
fi

# Rebuild when the image is missing or was built from a different Dockerfile.
built_from=$(docker image inspect "$IMAGE" \
    --format '{{ index .Config.Labels "parva.dockerfile.cksum" }}' 2>/dev/null || true)
if [ "$built_from" != "$(dockerfile_sum)" ]; then
    build_image >&2
fi

mode=offline
if [ "$1" = "fetch" ]; then
    mode=fetch
    shift
fi

# Find --manifest-path: it selects the target directory and, for fetch, the
# Cargo.lock that may be written. Paths are relative to the repository root.
manifest_dir=.
prev=
for arg in "$@"; do
    manifest=
    case "$arg" in
        --manifest-path=*) manifest=${arg#--manifest-path=} ;;
        *) [ "$prev" != "--manifest-path" ] || manifest=$arg ;;
    esac
    if [ -n "$manifest" ]; then
        manifest=${manifest#/work/}
        manifest_dir=$(dirname -- "$manifest")
    fi
    prev=$arg
done

case "$manifest_dir" in
    /* | .. | ../* | */.. | */../*)
        echo "run.sh: --manifest-path must stay inside the repository" >&2
        exit 2
        ;;
esac

# The manifest directory must be a real directory of this checkout: a symlink
# anywhere on the path (the container can create one inside a writable
# directory) would redirect the Cargo.lock written and mounted by `fetch`.
if [ -d "$REPO_ROOT/$manifest_dir" ]; then
    root_real=$(CDPATH= cd -P -- "$REPO_ROOT" && pwd -P)
    dir_real=$(CDPATH= cd -P -- "$REPO_ROOT/$manifest_dir" && pwd -P)
    expected=$root_real
    [ "$manifest_dir" = "." ] || expected=$root_real/${manifest_dir#./}
    if [ "$dir_real" != "$expected" ]; then
        echo "run.sh: --manifest-path goes through a symlink: $manifest_dir" >&2
        exit 2
    fi
fi

if [ "$manifest_dir" = "." ]; then
    target_key=root
else
    target_key=$(printf '%s' "$manifest_dir" | tr -c 'A-Za-z0-9_-' '_')
fi

# Assemble docker arguments in the positional parameters, command last.
add_writable_file() {
    # A regular file only: never follow a symlink out of the repository.
    if [ -f "$REPO_ROOT/$1" ] && [ ! -L "$REPO_ROOT/$1" ]; then
        mounts="$mounts
$1"
    fi
}

mounts=
if [ "$mode" = "fetch" ]; then
    lock=$manifest_dir/Cargo.lock
    lock=${lock#./}
    # A symlink (dangling ones included) is never created through or mounted.
    if [ -L "$REPO_ROOT/$lock" ]; then
        echo "run.sh: $lock is a symlink; refusing to write through it" >&2
        exit 2
    fi
    if [ -f "$REPO_ROOT/$manifest_dir/Cargo.toml" ] && [ ! -e "$REPO_ROOT/$lock" ]; then
        : > "$REPO_ROOT/$lock"
    fi
    add_writable_file "$lock"
else
    for dir in $WRITABLE_DIRS; do
        if [ -d "$REPO_ROOT/$dir" ] && [ ! -L "$REPO_ROOT/$dir" ]; then
            mounts="$mounts
$dir"
        fi
    done
    add_writable_file Cargo.lock
fi

tty_flag=
if [ -t 0 ] && [ -t 1 ]; then
    tty_flag=-t
fi

if [ "$mode" = "fetch" ]; then
    # Call the toolchain's cargo directly (no rustup proxy) and pin rustc and
    # the wrappers through the environment, which outranks .cargo/config.toml.
    set -- \
        -e CARGO_NET_OFFLINE=false \
        -e RUSTC=/usr/local/toolchain-bin/rustc \
        -e RUSTC_WRAPPER= \
        -e RUSTC_WORKSPACE_WRAPPER= \
        --network bridge \
        "$IMAGE" /usr/local/toolchain-bin/cargo fetch "$@"
else
    set -- \
        -e CARGO_NET_OFFLINE=true \
        --network none \
        "$IMAGE" "$@"
fi

old_ifs=$IFS
IFS='
'
for rel in $mounts; do
    set -- -v "$REPO_ROOT/$rel:/work/$rel" "$@"
done
IFS=$old_ifs

# shellcheck disable=SC2086
exec docker run --rm --init -i $tty_flag \
    --cap-drop ALL \
    --security-opt no-new-privileges \
    --pids-limit "$PIDS_LIMIT" \
    --memory "$MEMORY_LIMIT" \
    -e "CARGO_TARGET_DIR=/target/$target_key" \
    -e "CARGO_BUILD_JOBS=$BUILD_JOBS" \
    -v "$CARGO_VOLUME:/cargo" \
    -v "$TARGET_VOLUME:/target" \
    -v "$REPO_ROOT:/work:ro" \
    -w /work \
    "$@"

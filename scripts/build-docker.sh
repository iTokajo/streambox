#!/bin/sh
# Developing on a Mac: builds Linux x86_64 and Windows x86_64 release binaries
# in Docker. On Linux or Windows, build natively instead (`cargo build
# --release`, see the README), and releases are built natively per OS by
# .github/workflows/release.yml when the project has one.
# Output: target/docker/{x86_64-unknown-linux-gnu,x86_64-pc-windows-gnu}/release/
#
# Bundled Linux libraries come from packaging/bundle.env (LINUX_PACKAGES are
# installed in the image; scripts/collect-linux-libs.sh copies
# BUNDLE_LINUX_LIBS with their dependencies into target/linux-libs/).
set -e
cd "$(dirname "$0")/.."
. packaging/bundle.env
docker build --platform linux/amd64 --build-arg EXTRA_PACKAGES="$LINUX_PACKAGES" -t streambox-build docker
REG="$HOME/.cargo/registry"
mkdir -p "$REG"
run() {
  docker run --rm --platform linux/amd64 \
    -v "$PWD":/src -v "$REG":/usr/local/cargo/registry \
    -e CARGO_TARGET_DIR=/src/target/docker \
    streambox-build "$@"
}
run cargo build --release --target x86_64-unknown-linux-gnu
run cargo build --release --target x86_64-pc-windows-gnu
run scripts/collect-linux-libs.sh

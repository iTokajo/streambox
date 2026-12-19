# Build image for Linux x86_64 and Windows (x86_64-pc-windows-gnu) releases.
# Used only when developing on a Mac (scripts/build-docker.sh). EXTRA_PACKAGES
# comes from LINUX_PACKAGES in packaging/bundle.env.
FROM --platform=linux/amd64 rust:1-bookworm
ARG EXTRA_PACKAGES=""
RUN apt-get update && apt-get install -y --no-install-recommends \
        pkg-config libdbus-1-dev libfontconfig1-dev libfreetype-dev \
        libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev libxi-dev libxrandr-dev \
        mingw-w64 zip patchelf $EXTRA_PACKAGES \
    && rm -rf /var/lib/apt/lists/* \
    && rustup target add x86_64-pc-windows-gnu
WORKDIR /src

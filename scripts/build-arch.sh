#!/bin/sh
# Builds the Arch Linux package (packaging/arch/PKGBUILD) from the current
# commit: natively on Arch (needs base-devel), elsewhere in an Arch Linux
# container (Docker; x86_64). Output in dist/arch/:
#   <crate>-<version>-source.tar.gz  the source tarball the PKGBUILD downloads
#   PKGBUILD, .SRCINFO                with pkgver and checksum filled in, ready
#                                     for the AUR once the source tarball is
#                                     published at the PKGBUILD's URL
#   <crate>-<version>-1-x86_64.pkg.tar.zst   the package (pacman -U it)
# Uncommitted changes are not included (the source comes from `git archive`).
set -e
cd "$(dirname "$0")/.."
OUT=dist/arch

makepkg_here() { # runs makepkg in $OUT; as a helper user when root (makepkg refuses root)
  if [ "$(id -u)" = 0 ]; then
    # In containers (Docker, CI) pacman's download sandbox can fail
    # ("error restricting syscalls via seccomp"): turn it off there only.
    if [ -f /.dockerenv ] || [ -n "$GITHUB_ACTIONS" ] || [ -n "$container" ]; then
      grep -qx 'DisableSandbox' /etc/pacman.conf || sed -i '/^\[options\]/a DisableSandbox' /etc/pacman.conf
    fi
    pacman -Syu --noconfirm --needed archlinux-keyring >/dev/null
    id builder >/dev/null 2>&1 || useradd -m builder
    echo "builder ALL=(ALL) NOPASSWD: ALL" > /etc/sudoers.d/builder
    chown -R builder "$OUT"
    su builder -c "cd '$PWD/$OUT' && makepkg -sf --noconfirm && makepkg --printsrcinfo > .SRCINFO"
  else
    (cd "$OUT" && makepkg -sf --noconfirm && makepkg --printsrcinfo > .SRCINFO)
  fi
}

if [ "$1" = --makepkg-only ]; then makepkg_here; exit 0; fi

V=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
P=streambox
[ -z "$(git status --porcelain 2>/dev/null)" ] || echo "note: uncommitted changes are not included"
rm -rf "$OUT" && mkdir -p "$OUT"
git archive --format=tar.gz --prefix="$P-$V/" -o "$OUT/$P-$V-source.tar.gz" HEAD
if command -v sha256sum >/dev/null; then SUM=$(sha256sum "$OUT/$P-$V-source.tar.gz" | cut -d' ' -f1)
else SUM=$(shasum -a 256 "$OUT/$P-$V-source.tar.gz" | cut -d' ' -f1); fi
sed -e "s/^pkgver=.*/pkgver=$V/" -e "s/^sha256sums=.*/sha256sums=('$SUM')/" packaging/arch/PKGBUILD > "$OUT/PKGBUILD"

if [ -f /etc/arch-release ] && command -v makepkg >/dev/null; then
  makepkg_here
else
  command -v docker >/dev/null || { echo "Not on Arch and no Docker: PKGBUILD written to $OUT, build it on Arch."; exit 0; }
  docker run --rm --platform linux/amd64 -v "$PWD:/src" -w /src archlinux:base-devel \
    scripts/build-arch.sh --makepkg-only
fi
ls -la "$OUT"

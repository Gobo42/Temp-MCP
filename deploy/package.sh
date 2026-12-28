#!/bin/sh
set -eu
umask 027
export TMPDIR=/build/tmp GOCACHE=/build/cache GOMODCACHE=/build/mod GOTMPDIR=/build/tmp
mountpoint -q /build && test -w /build && test -w "$TMPDIR" || {
    echo 'Mount a writable /build with /build/tmp before packaging.' >&2
    exit 1
}
test "$(df -Pk /build | awk 'NR==2 {print $4}')" -ge 1048576 || {
    echo 'Free at least 1 GiB on /build before packaging.' >&2
    exit 1
}
cd "$(dirname "$0")/.."
export GOOS=linux GOARCH=amd64
name=tapo-environmental-telemetry-system
stage=$(mktemp -d "$TMPDIR/$name.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
root="$stage/$name"
test ! -L dist || exit 1
mkdir -p "$root/bin"
export CARGO_HOME=/build/tmp-caches/tapo-cargo CARGO_TARGET_DIR=/build/tapo-telemetry/target
test "$(rustc -vV | awk '/^host:/ {print $2}')" = x86_64-unknown-linux-gnu || exit 1
cargo build --release --locked
install -m 0755 "$CARGO_TARGET_DIR/release/tapo-telemetry" "$root/bin/"
for file in README.md deploy/*.service deploy/watchdog.example.json LICENSE deploy/install.sh deploy/README.md docs/workflow.md docs/watchdog.md sql/README.md sql/*.sql config/*.example.json mcp/README.md mcp/apps.d/tapo.json mcp/connections/tapo.json; do
    test -f "$file" && test ! -L "$file" || exit 1
    case "$file" in
        *credentials*) mode=0600 ;;
        *.sh) mode=0750 ;;
        *) mode=0640 ;;
    esac
    install -D -m "$mode" "$file" "$root/$file"
done
find "$root" -type d -exec chmod 0750 {} +
find "$root" -type d -name credentials -exec chmod 0700 {} +
mkdir -p dist
archive="$name-$GOOS-$GOARCH-$(date -u +%Y%m%dT%H%M%S%NZ).tar.gz"
tar --owner=0 --group=0 -C "$stage" -czf "$stage/$archive" "$name"
tar -tzf "$stage/$archive" > "$stage/contents"
awk -v prefix="$name/" 'index($0,prefix)!=1 || /(^|\/)\.\.(\/|$)/ {exit 1} END {if (!NR) exit 1}' "$stage/contents"
(cd "$stage" && sha256sum "$archive" > "$archive.sha256")
set -C
cat "$stage/$archive" > "dist/$archive"
cat "$stage/$archive.sha256" > "dist/$archive.sha256"
printf '%s\n' "$PWD/dist/$archive"

#!/bin/sh
# convi installer — fetches a prebuilt binary from GitHub Releases.
#
# You are not supposed to build convi; use the published builds:
#
#   curl -fsSL https://raw.githubusercontent.com/norandom/convi/master/install.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/norandom/convi/master/install.sh | sh -s -- --version v0.1.0
#   curl -fsSL https://raw.githubusercontent.com/norandom/convi/master/install.sh | sh -s -- --dir "$HOME/bin"
#
# Installs the latest release by default into ~/.local/bin (/usr/local/bin as
# root). Every download is checked against the release's SHA256SUMS file.
#
# Environment:
#   CONVI_VERSION       release tag to install (default: latest)
#   CONVI_INSTALL_DIR   target directory (default: ~/.local/bin, or /usr/local/bin as root)
#   GITHUB_TOKEN        only needed while the repository is private
#
# Supported platforms: Linux x86_64 (static musl), macOS arm64, macOS x86_64.
# Windows is served by install.ps1.

set -eu

REPO=norandom/convi
API=https://api.github.com/repos/$REPO
BIN=convi

say() { printf '%s\n' "$*"; }
warn() { printf 'convi: warning: %s\n' "$*" >&2; }
die() { printf 'convi: error: %s\n' "$*" >&2; exit 1; }

usage() {
	cat <<'EOF'
Install the convi WebM converter from GitHub Releases.

Usage: install.sh [options]

Options:
  --version <tag>   release to install, e.g. v0.1.0 (default: latest)
  --dir <path>      install directory (default: ~/.local/bin, /usr/local/bin as root)
  -h, --help        show this help

Environment:
  CONVI_VERSION, CONVI_INSTALL_DIR, GITHUB_TOKEN
EOF
}

version=${CONVI_VERSION:-}
dir=${CONVI_INSTALL_DIR:-}
token=${GITHUB_TOKEN:-${GH_TOKEN:-}}
base=${CONVI_BASE_URL:-https://github.com/$REPO}

while [ $# -gt 0 ]; do
	case $1 in
	--version)
		[ $# -ge 2 ] || die "--version needs a value"
		version=$2
		shift 2
		;;
	--version=*)
		version=${1#*=}
		shift
		;;
	--dir)
		[ $# -ge 2 ] || die "--dir needs a value"
		dir=$2
		shift 2
		;;
	--dir=*)
		dir=${1#*=}
		shift
		;;
	-h | --help)
		usage
		exit 0
		;;
	*)
		die "unknown argument: $1 (try --help)"
		;;
	esac
done

command -v curl >/dev/null 2>&1 || die "curl is required"

os=$(uname -s 2>/dev/null || echo unknown)
arch=$(uname -m 2>/dev/null || echo unknown)
case $os in
Linux)
	case $arch in
	x86_64 | amd64) target=x86_64-unknown-linux-musl ;;
	*) die "unsupported Linux architecture: $arch (only x86_64 is published)" ;;
	esac
	;;
Darwin)
	case $arch in
	arm64 | aarch64) target=aarch64-apple-darwin ;;
	x86_64) target=x86_64-apple-darwin ;;
	*) die "unsupported macOS architecture: $arch" ;;
	esac
	;;
*)
	die "unsupported operating system: $os (Windows: use install.ps1)"
	;;
esac

asset=$BIN-$target
if [ -n "$version" ]; then
	release_url=$base/releases/download/$version
	release_ref=$version
else
	release_url=$base/releases/latest/download
	release_ref=latest
fi

tmpdir=$(mktemp -d "${TMPDIR:-/tmp}/convi-install.XXXXXX")
trap 'rm -rf "$tmpdir"' EXIT INT TERM

# fetch <url> <dest>: plain download, with the token only sent when it is set.
fetch() {
	if [ -n "$token" ]; then
		curl -fsSL -H "Authorization: Bearer $token" -o "$2" "$1"
	else
		curl -fsSL -o "$2" "$1"
	fi
}

# asset_id <release.json> <name>: the asset id for a name, from a release JSON
# body (the API's field order puts each asset's "id" before its "name").
asset_id() {
	awk -v name="$2" '
		match($0, /"id":[[:space:]]*[0-9]+/) { s = substr($0, RSTART, RLENGTH); gsub(/[^0-9]/, "", s); last = s }
		index($0, "\"name\": \"" name "\"") { print last; exit }
	' "$1"
}

say "convi: downloading $asset (${release_ref})"
if ! fetch "$release_url/$asset" "$tmpdir/$asset" 2>/dev/null; then
	if [ -n "$token" ]; then
		# Private repository: the release web URLs need a browser session, so
		# go through the API, which accepts a token.
		case $release_ref in
		latest) json_url=$API/releases/latest ;;
		*) json_url=$API/releases/tags/$release_ref ;;
		esac
		fetch "$json_url" "$tmpdir/release.json" ||
			die "cannot read release $release_ref from $API (check GITHUB_TOKEN)"
		id=$(asset_id "$tmpdir/release.json" "$asset")
		[ -n "$id" ] || die "release $release_ref has no asset named $asset"
		curl -fsSL -H "Authorization: Bearer $token" \
			-H "Accept: application/octet-stream" \
			-o "$tmpdir/$asset" "$API/releases/assets/$id" ||
			die "cannot download asset $asset (id $id)"
	else
		die "cannot download $release_url/$asset
       No release with that asset exists yet, the platform is unpublished,
       or the repository is private — set GITHUB_TOKEN for a private repo."
	fi
fi

# verify: compare against the release's SHA256SUMS when it carries one.
if fetch "$release_url/SHA256SUMS" "$tmpdir/SHA256SUMS" 2>/dev/null; then
	expected=$(awk -v f="$asset" '{ n = $2; sub(/^\*/, "", n); if (n == f) { print $1; exit } }' "$tmpdir/SHA256SUMS")
	if [ -z "$expected" ]; then
		warn "SHA256SUMS has no entry for $asset; skipping verification"
	elif command -v sha256sum >/dev/null 2>&1; then
		actual=$(sha256sum "$tmpdir/$asset" | awk '{ print $1 }')
	elif command -v shasum >/dev/null 2>&1; then
		actual=$(shasum -a 256 "$tmpdir/$asset" | awk '{ print $1 }')
	elif command -v openssl >/dev/null 2>&1; then
		actual=$(openssl dgst -sha256 "$tmpdir/$asset" | awk '{ print $NF }')
	else
		actual=
		warn "no sha256sum, shasum or openssl found; skipping verification"
	fi
	if [ -n "$expected" ] && [ -n "${actual:-}" ]; then
		[ "$actual" = "$expected" ] || die "checksum mismatch for $asset
       expected $expected
       got      $actual"
		say "convi: checksum verified"
	fi
else
	warn "this release publishes no SHA256SUMS; skipping checksum verification"
fi

if [ -z "$dir" ]; then
	if [ "$(id -u)" = 0 ]; then
		dir=/usr/local/bin
	else
		dir=$HOME/.local/bin
	fi
fi
mkdir -p "$dir" || die "cannot create directory $dir"
dest=$dir/$BIN
if command -v install >/dev/null 2>&1; then
	install -m 0755 "$tmpdir/$asset" "$dest"
else
	chmod 0755 "$tmpdir/$asset"
	mv -f "$tmpdir/$asset" "$dest"
fi

installed=$("$dest" --version 2>/dev/null) ||
	die "installed $dest but it does not run (wrong architecture or corrupted download)"
say "convi: installed $installed to $dest"

case ":${PATH:-}:" in
*":$dir:"*) ;;
*)
	say ""
	say "Add $dir to your PATH:"
	say "  export PATH=\"$dir:\$PATH\""
	;;
esac

say ""
say "Convert with:  convi input.webm output.mp3   (or output.mp4)"

#!/bin/sh
set -eu

# Exercise a real local Homebrew tap install and `brew test` using the staged
# Formula/aion.rb and candidate release archive without touching any remote
# repository or modifying the real tap.
#
# Intended for disposable CI runners (macos-15 and macos-15-intel). Refuses
# to run if Homebrew already has `aion` installed.

CALLER_PWD=$(pwd)
WORK_ROOT=""
TAP_NAME=""
TAPPED=0
INSTALLED=0

cleanup() {
    if [ "$INSTALLED" -eq 1 ] && [ -n "$TAP_NAME" ]; then
        brew uninstall --formula --ignore-dependencies "$TAP_NAME/aion" >/dev/null 2>&1 || true
    fi
    if [ "$TAPPED" -eq 1 ] && [ -n "$TAP_NAME" ]; then
        brew untap "$TAP_NAME" >/dev/null 2>&1 || true
    fi
    if [ -n "$WORK_ROOT" ]; then
        rm -rf "$WORK_ROOT"
    fi
}
trap cleanup EXIT
trap 'cleanup; exit 129' HUP
trap 'cleanup; exit 130' INT
trap 'cleanup; exit 143' TERM

usage() {
    cat <<'EOF'
Usage:
  sh scripts/test-brew-tap.sh \
    --formula <Formula/aion.rb> \
    --archive-dir <dir> \
    --checksums <SHA256SUMS> \
    --version <ver>

Rewrites only the two release archive URL prefixes in a temporary copy of
Formula/aion.rb to file:// URLs pointing at --archive-dir, commits it to a
disposable local git tap, runs `brew tap`, `brew install --formula`, and
`brew test`, verifies `<prefix>/bin/aion --version`, then uninstalls and untaps.
EOF
}

die() {
    printf 'error: %s\n' "$1" >&2
    exit 1
}

resolve_path() {
    case "$1" in
        /*) printf '%s\n' "$1" ;;
        *) printf '%s/%s\n' "$CALLER_PWD" "$1" ;;
    esac
}

formula_arg=""
archive_dir_arg=""
checksums_arg=""
version_arg=""

while [ "$#" -gt 0 ]; do
    case "$1" in
        --formula)
            [ "$#" -ge 2 ] || die "missing value for --formula"
            formula_arg="$2"
            shift 2
            ;;
        --archive-dir)
            [ "$#" -ge 2 ] || die "missing value for --archive-dir"
            archive_dir_arg="$2"
            shift 2
            ;;
        --checksums)
            [ "$#" -ge 2 ] || die "missing value for --checksums"
            checksums_arg="$2"
            shift 2
            ;;
        --version)
            [ "$#" -ge 2 ] || die "missing value for --version"
            version_arg="$2"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            die "unknown option: $1"
            ;;
    esac
done

[ -n "$formula_arg" ] || die "--formula is required"
[ -n "$archive_dir_arg" ] || die "--archive-dir is required"
[ -n "$checksums_arg" ] || die "--checksums is required"
[ -n "$version_arg" ] || die "--version is required"

[ "$(uname -s)" = "Darwin" ] || die "test-brew-tap.sh must run on macOS"
case "$(uname -m)" in
    arm64) HOST_TARGET="aarch64-apple-darwin" ;;
    x86_64) HOST_TARGET="x86_64-apple-darwin" ;;
    *) die "unsupported macOS architecture: $(uname -m)" ;;
esac

for cmd in brew git ruby shasum awk; do
    command -v "$cmd" >/dev/null 2>&1 || die "required command not found: $cmd"
done

VERSION="${version_arg#v}"
printf '%s\n' "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$' || \
    die "invalid semver version: $version_arg"

FORMULA_ABS=$(resolve_path "$formula_arg")
ARCHIVE_DIR_ABS=$(resolve_path "$archive_dir_arg")
CHECKSUMS_ABS=$(resolve_path "$checksums_arg")

[ -f "$FORMULA_ABS" ] || die "formula not found: $FORMULA_ABS"
[ -d "$ARCHIVE_DIR_ABS" ] || die "archive dir not found: $ARCHIVE_DIR_ABS"
[ -f "$CHECKSUMS_ABS" ] || die "checksums file not found: $CHECKSUMS_ABS"

ARCHIVE_DIR_CANON=$(CDPATH= cd -- "$ARCHIVE_DIR_ABS" && pwd -P)
HOST_ARCHIVE="aion-${VERSION}-${HOST_TARGET}.tar.gz"
HOST_ARCHIVE_PATH="$ARCHIVE_DIR_CANON/$HOST_ARCHIVE"
[ -f "$HOST_ARCHIVE_PATH" ] || die "candidate archive not found: $HOST_ARCHIVE_PATH"

expected_sha=$(awk -v name="$HOST_ARCHIVE" '$2 == name { print $1 }' "$CHECKSUMS_ABS")
expected_sha_count=$(awk -v name="$HOST_ARCHIVE" '$2 == name { c++ } END { print c + 0 }' "$CHECKSUMS_ABS")
[ "$expected_sha_count" -eq 1 ] || die "expected exactly 1 SHA256SUMS line for $HOST_ARCHIVE (found $expected_sha_count)"

actual_sha=$(shasum -a 256 "$HOST_ARCHIVE_PATH" | awk '{ print $1 }')
[ "$actual_sha" = "$expected_sha" ] || \
    die "candidate archive SHA-256 mismatch for $HOST_ARCHIVE (expected $expected_sha, got $actual_sha)"

# Refuse to overwrite or collide with an existing Homebrew aion installation.
if brew list --formula aion >/dev/null 2>&1; then
    die "Homebrew formula 'aion' is already installed; refusing to modify an existing install"
fi

WORK_ROOT=$(mktemp -d "${TMPDIR:-/tmp}/aion-brew-tap-test.XXXXXX")
TAP_DIR="$WORK_ROOT/tap"
BREW_CACHE="$WORK_ROOT/brew-cache"
mkdir -p "$TAP_DIR/Formula" "$BREW_CACHE"

# Rewrite only the two GitHub Release URL prefixes to file:// URLs and verify
# strictly those two lines changed while version, sha256, install, and test stayed identical.
ruby - "$FORMULA_ABS" "$TAP_DIR/Formula/aion.rb" "$VERSION" "$ARCHIVE_DIR_CANON" "$HOST_TARGET" "$expected_sha" <<'RUBY'
require "uri"

src_path, dst_path, version, archive_dir, host_target, host_sha = ARGV
orig = File.read(src_path)
base_https = "https://github.com/sthunter/aion/releases/download/v#{version}/"
encoded_dir = archive_dir.split("/").map { |seg| URI.encode_www_form_component(seg).gsub("+", "%20") }.join("/")
base_file = "file://#{encoded_dir}/"

expected_targets = %w[aarch64-apple-darwin x86_64-apple-darwin]
changed_lines = 0
seen_targets = []
host_sha_matched = false

rewritten = orig.lines.map do |line|
  matched = false
  out = line
  expected_targets.each do |target|
    archive = "aion-#{version}-#{target}.tar.gz"
    needle = %(url "#{base_https}#{archive}")
    if line.include?(needle)
      if line.strip != needle
        abort "unexpected content on url line: #{line.inspect}"
      end
      out = line.sub(base_https, base_file)
      changed_lines += 1
      seen_targets << target
      matched = true
    end
  end
  if line.strip == %(sha256 "#{host_sha}")
    host_sha_matched = true
  end
  out
end.join

abort "expected exactly 2 rewritten url lines, got #{changed_lines}" unless changed_lines == 2
abort "expected both macOS targets in formula, got #{seen_targets.inspect}" unless seen_targets.sort == expected_targets.sort
abort "formula does not contain expected #{host_target} sha256 #{host_sha}" unless host_sha_matched

File.write(dst_path, rewritten)
RUBY

ruby -c "$TAP_DIR/Formula/aion.rb" >/dev/null

git -C "$TAP_DIR" init -q
git -C "$TAP_DIR" config user.name "Aion CI Tap Test"
git -C "$TAP_DIR" config user.email "ci-test@example.invalid"
git -C "$TAP_DIR" add Formula/aion.rb
git -C "$TAP_DIR" commit -q -m "Stage candidate aion ${VERSION} for local tap test"

TAP_NAME="aion-local-ci/verify-$$"

export HOMEBREW_NO_AUTO_UPDATE=1
export HOMEBREW_NO_INSTALL_CLEANUP=1
export HOMEBREW_NO_ASK=1
export HOMEBREW_NO_ENV_HINTS=1
export HOMEBREW_NO_ANALYTICS=1
export HOMEBREW_CACHE="$BREW_CACHE"

TAPPED=1
brew tap "$TAP_NAME" "$TAP_DIR"

INSTALLED=1
brew install --formula "$TAP_NAME/aion"

brew test "$TAP_NAME/aion"

brew_prefix=$(brew --prefix)
installed_bin="$brew_prefix/bin/aion"
[ -x "$installed_bin" ] || die "Homebrew did not link executable at $installed_bin"

ver_out=$("$installed_bin" --version </dev/null)
expected_ver_out="aion $VERSION"
[ "$ver_out" = "$expected_ver_out" ] || \
    die "unexpected version from Homebrew install: got '$ver_out', expected '$expected_ver_out'"

printf 'PASS: local Homebrew tap installed and tested %s (%s)\n' "$ver_out" "$HOST_TARGET"

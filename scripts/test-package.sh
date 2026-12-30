#!/bin/sh
set -eu

# Local and native-CI verification suite for scripts/package.sh and release-prepare.yml.
# Runs entirely in disposable directories; performs no audio, MIDI, publishing, or tap edits.

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)
PACKAGE_SH="$SCRIPT_DIR/package.sh"
WORKFLOW="$REPO_ROOT/.github/workflows/release-prepare.yml"

TMP_ROOT=$(mktemp -d "${TMPDIR:-/tmp}/aion-test-package.XXXXXX")
trap 'rm -rf "$TMP_ROOT"' EXIT HUP INT TERM

pass() {
    printf 'PASS: %s\n' "$1"
}

fail() {
    printf 'FAIL: %s\n' "$1" >&2
    exit 1
}

assert_meta() {
    file="$1"
    key="$2"
    expected="$3"
    actual=$(awk -F= -v k="$key" '$1 == k { sub(/^[^=]*=/, ""); print; exit }' "$file")
    [ "$actual" = "$expected" ] || fail "metadata $key: expected '$expected', got '$actual'"
}

assert_meta_nonempty() {
    file="$1"
    key="$2"
    actual=$(awk -F= -v k="$key" '$1 == k { sub(/^[^=]*=/, ""); print; exit }' "$file")
    [ -n "$actual" ] || fail "metadata $key was empty"
}

assert_empty_dir() {
    dir="$1"
    if [ -d "$dir" ]; then
        count=$(find "$dir" -mindepth 1 | wc -l | tr -d '[:space:]')
        [ "$count" -eq 0 ] || fail "expected empty output dir $dir (found $count entries)"
    fi
}

[ "$(uname -s)" = "Darwin" ] || fail "test-package.sh must run on macOS"
case "$(uname -m)" in
    arm64)
        HOST_TARGET="aarch64-apple-darwin"
        HOST_ARCH="arm64"
        OTHER_TARGET="x86_64-apple-darwin"
        ;;
    x86_64)
        HOST_TARGET="x86_64-apple-darwin"
        HOST_ARCH="x86_64"
        OTHER_TARGET="aarch64-apple-darwin"
        ;;
    *) fail "unsupported macOS architecture: $(uname -m)" ;;
esac

WS_VERSION=$(awk '
    /^\[workspace\.package\][[:space:]]*$/ { in_ws = 1; next }
    /^\[/ { in_ws = 0 }
    in_ws && /^version[[:space:]]*=/ {
        line = $0
        sub(/^version[[:space:]]*=[[:space:]]*"/, "", line)
        sub(/".*$/, "", line)
        print line
        exit
    }
' "$REPO_ROOT/Cargo.toml")
[ -n "$WS_VERSION" ] || fail "could not read workspace version from Cargo.toml"

ARCHIVE_NAME="aion-${WS_VERSION}-${HOST_TARGET}.tar.gz"
CHECKSUM_NAME="${ARCHIVE_NAME}.sha256"
META_NAME="aion-${WS_VERSION}-${HOST_TARGET}.metadata.txt"

# 1. Full host build and package.
OUT_DIR="$TMP_ROOT/dist"
sh "$PACKAGE_SH" --out "$OUT_DIR"

[ -f "$OUT_DIR/$ARCHIVE_NAME" ] || fail "missing archive $OUT_DIR/$ARCHIVE_NAME"
[ -f "$OUT_DIR/$CHECKSUM_NAME" ] || fail "missing checksum $OUT_DIR/$CHECKSUM_NAME"
[ -f "$OUT_DIR/$META_NAME" ] || fail "missing metadata $OUT_DIR/$META_NAME"
extra_count=$(find "$OUT_DIR" -mindepth 1 | wc -l | tr -d '[:space:]')
[ "$extra_count" -eq 3 ] || fail "expected exactly 3 output files in $OUT_DIR, found $extra_count"

(cd "$OUT_DIR" && shasum -a 256 -c "$CHECKSUM_NAME") >/dev/null || fail "SHA-256 digest mismatch"
entries=$(tar -tzf "$OUT_DIR/$ARCHIVE_NAME")
[ "$entries" = "aion" ] || fail "expected only 'aion' in archive, got '$entries'"

EXTRACT_DIR="$TMP_ROOT/extract"
mkdir -p "$EXTRACT_DIR"
tar -xzf "$OUT_DIR/$ARCHIVE_NAME" -C "$EXTRACT_DIR"
[ -f "$EXTRACT_DIR/aion" ] && [ -x "$EXTRACT_DIR/aion" ] || fail "extracted aion missing or not executable"
[ "$(lipo -archs "$EXTRACT_DIR/aion")" = "$HOST_ARCH" ] || fail "extracted architecture mismatch"

bad_libs=$(otool -L "$EXTRACT_DIR/aion" | sed '1d; s/^[[:space:]]*//; s/ (compatibility version .*$//' | grep -Ev '^(/usr/lib/|/System/Library/)' || true)
[ -z "$bad_libs" ] || fail "unexpected non-system linked libraries: $bad_libs"

ver_out=$("$EXTRACT_DIR/aion" --version)
[ "$ver_out" = "aion $WS_VERSION" ] || fail "unexpected version output: '$ver_out'"

assert_meta "$OUT_DIR/$META_NAME" version "$WS_VERSION"
assert_meta "$OUT_DIR/$META_NAME" tag "v$WS_VERSION"
assert_meta "$OUT_DIR/$META_NAME" target "$HOST_TARGET"
assert_meta "$OUT_DIR/$META_NAME" arch "$HOST_ARCH"
assert_meta "$OUT_DIR/$META_NAME" archive "$ARCHIVE_NAME"
assert_meta "$OUT_DIR/$META_NAME" codesign_verify "ok"
assert_meta "$OUT_DIR/$META_NAME" binary_version_output "aion $WS_VERSION"
assert_meta_nonempty "$OUT_DIR/$META_NAME" sha256
assert_meta_nonempty "$OUT_DIR/$META_NAME" binary_min_macos
assert_meta_nonempty "$OUT_DIR/$META_NAME" tested_macos_version
assert_meta_nonempty "$OUT_DIR/$META_NAME" codesign_signature
assert_meta_nonempty "$OUT_DIR/$META_NAME" gatekeeper_status
assert_meta_nonempty "$OUT_DIR/$META_NAME" linked_libraries
assert_meta_nonempty "$OUT_DIR/$META_NAME" distribution_note
pass "host build packaged, digest matched, extracted binary and metadata verified ($HOST_TARGET, minos=$(awk -F= '/^binary_min_macos=/{print $2}' "$OUT_DIR/$META_NAME"), tested=$(awk -F= '/^tested_macos_version=/{print $2}' "$OUT_DIR/$META_NAME"))"

# 2. Standalone --verify-only accepts the packaged archive.
VERIFY_META="$TMP_ROOT/verify.metadata.txt"
sh "$PACKAGE_SH" --verify-only \
    --archive "$OUT_DIR/$ARCHIVE_NAME" \
    --checksum-file "$OUT_DIR/$CHECKSUM_NAME" \
    --version "$WS_VERSION" \
    --target "$HOST_TARGET" \
    --metadata-out "$VERIFY_META"
assert_meta "$VERIFY_META" codesign_verify "ok"
pass "standalone --verify-only passed"

# 3. Single-leading-v tag form matching workspace version succeeds.
TAG_OUT="$TMP_ROOT/dist-tag"
sh "$PACKAGE_SH" --skip-build --version "v$WS_VERSION" --out "$TAG_OUT" >/dev/null
[ -f "$TAG_OUT/$ARCHIVE_NAME" ] || fail "tag-prefixed matching version did not create $ARCHIVE_NAME"
pass "tag-prefixed version v$WS_VERSION accepted"

# 4. Mismatched / malformed versions are rejected with no artifacts written.
for bad_ver in "9.9.9" "v9.9.9" "vv$WS_VERSION" "${WS_VERSION}-rc.1" ""; do
    bad_out="$TMP_ROOT/bad-ver-$(printf '%s' "$bad_ver" | tr -c 'A-Za-z0-9' '_')"
    if sh "$PACKAGE_SH" --skip-build --version "$bad_ver" --out "$bad_out" >"$TMP_ROOT/bad.log" 2>&1; then
        fail "expected version '$bad_ver' to be rejected"
    fi
    assert_empty_dir "$bad_out"
done
pass "mismatched and malformed versions rejected without creating artifacts"

# 5. Cross-target request is rejected in native-only mode.
cross_out="$TMP_ROOT/cross-out"
if sh "$PACKAGE_SH" --skip-build --target "$OTHER_TARGET" --out "$cross_out" >"$TMP_ROOT/cross.log" 2>&1; then
    fail "expected non-host target '$OTHER_TARGET' to be rejected"
fi
assert_empty_dir "$cross_out"
pass "non-host target '$OTHER_TARGET' rejected"

# 6. Corrupted archive fails SHA-256 digest verification.
CORRUPT_DIR="$TMP_ROOT/corrupt"
mkdir -p "$CORRUPT_DIR"
cp "$OUT_DIR/$ARCHIVE_NAME" "$CORRUPT_DIR/$ARCHIVE_NAME"
printf 'x' >> "$CORRUPT_DIR/$ARCHIVE_NAME"
if sh "$PACKAGE_SH" --verify-only \
    --archive "$CORRUPT_DIR/$ARCHIVE_NAME" \
    --checksum-file "$OUT_DIR/$CHECKSUM_NAME" \
    --version "$WS_VERSION" \
    --target "$HOST_TARGET" >"$TMP_ROOT/corrupt.log" 2>&1; then
    fail "expected corrupted archive to fail verification"
fi
pass "corrupted archive rejected by SHA-256 check"

# 7. Archive with extra file fails layout verification.
EXTRA_STAGE="$TMP_ROOT/extra-stage"
EXTRA_DIR="$TMP_ROOT/extra-out"
mkdir -p "$EXTRA_STAGE" "$EXTRA_DIR"
cp "$EXTRACT_DIR/aion" "$EXTRA_STAGE/aion"
printf 'unexpected\n' > "$EXTRA_STAGE/extra.txt"
COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -C "$EXTRA_STAGE" -cf - aion extra.txt | gzip -n > "$EXTRA_DIR/$ARCHIVE_NAME"
(cd "$EXTRA_DIR" && shasum -a 256 "$ARCHIVE_NAME" > "$CHECKSUM_NAME")
if sh "$PACKAGE_SH" --verify-only \
    --archive "$EXTRA_DIR/$ARCHIVE_NAME" \
    --checksum-file "$EXTRA_DIR/$CHECKSUM_NAME" \
    --version "$WS_VERSION" \
    --target "$HOST_TARGET" >"$TMP_ROOT/extra.log" 2>&1; then
    fail "expected archive with extra file to fail verification"
fi
pass "archive with extra file rejected"

# 8. Non-executable binary fails mode verification.
NOEXEC_STAGE="$TMP_ROOT/noexec-stage"
NOEXEC_DIR="$TMP_ROOT/noexec-out"
mkdir -p "$NOEXEC_STAGE" "$NOEXEC_DIR"
cp "$EXTRACT_DIR/aion" "$NOEXEC_STAGE/aion"
chmod 0644 "$NOEXEC_STAGE/aion"
COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -C "$NOEXEC_STAGE" -cf - aion | gzip -n > "$NOEXEC_DIR/$ARCHIVE_NAME"
(cd "$NOEXEC_DIR" && shasum -a 256 "$ARCHIVE_NAME" > "$CHECKSUM_NAME")
if sh "$PACKAGE_SH" --verify-only \
    --archive "$NOEXEC_DIR/$ARCHIVE_NAME" \
    --checksum-file "$NOEXEC_DIR/$CHECKSUM_NAME" \
    --version "$WS_VERSION" \
    --target "$HOST_TARGET" >"$TMP_ROOT/noexec.log" 2>&1; then
    fail "expected non-executable binary to fail verification"
fi
pass "non-executable binary rejected"

# 9. Unsigned / invalid-signature (blocked) binary fails signature verification.
UNSIGNED_STAGE="$TMP_ROOT/unsigned-stage"
UNSIGNED_DIR="$TMP_ROOT/unsigned-out"
mkdir -p "$UNSIGNED_STAGE" "$UNSIGNED_DIR"
cp "$EXTRACT_DIR/aion" "$UNSIGNED_STAGE/aion"
codesign --remove-signature "$UNSIGNED_STAGE/aion"
COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -C "$UNSIGNED_STAGE" -cf - aion | gzip -n > "$UNSIGNED_DIR/$ARCHIVE_NAME"
(cd "$UNSIGNED_DIR" && shasum -a 256 "$ARCHIVE_NAME" > "$CHECKSUM_NAME")
if sh "$PACKAGE_SH" --verify-only \
    --archive "$UNSIGNED_DIR/$ARCHIVE_NAME" \
    --checksum-file "$UNSIGNED_DIR/$CHECKSUM_NAME" \
    --version "$WS_VERSION" \
    --target "$HOST_TARGET" >"$TMP_ROOT/unsigned.log" 2>&1; then
    fail "expected unsigned binary to fail verification"
fi
pass "unsigned binary rejected by codesign verification"

# 10. Tampered binary (invalid signature) fails verification.
TAMPER_STAGE="$TMP_ROOT/tamper-stage"
TAMPER_DIR="$TMP_ROOT/tamper-out"
mkdir -p "$TAMPER_STAGE" "$TAMPER_DIR"
cp "$EXTRACT_DIR/aion" "$TAMPER_STAGE/aion"
printf '\0' >> "$TAMPER_STAGE/aion"
COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -C "$TAMPER_STAGE" -cf - aion | gzip -n > "$TAMPER_DIR/$ARCHIVE_NAME"
(cd "$TAMPER_DIR" && shasum -a 256 "$ARCHIVE_NAME" > "$CHECKSUM_NAME")
if sh "$PACKAGE_SH" --verify-only \
    --archive "$TAMPER_DIR/$ARCHIVE_NAME" \
    --checksum-file "$TAMPER_DIR/$CHECKSUM_NAME" \
    --version "$WS_VERSION" \
    --target "$HOST_TARGET" >"$TMP_ROOT/tamper.log" 2>&1; then
    fail "expected tampered binary to fail verification"
fi
pass "tampered binary rejected by codesign verification"

# 11. Gatekeeper rejection is recorded and fails when --require-gatekeeper is set.
FAKE_BIN="$TMP_ROOT/fake-bin"
mkdir -p "$FAKE_BIN"
cat > "$FAKE_BIN/spctl" <<'EOF'
#!/bin/sh
if [ "${1:-}" = "--status" ]; then
    printf 'assessments enabled\n'
    exit 0
fi
printf '%s: rejected (source=no usable signature)\n' "$5" >&2
exit 3
EOF
chmod +x "$FAKE_BIN/spctl"

GK_META="$TMP_ROOT/gk-rejected.metadata.txt"
PATH="$FAKE_BIN:$PATH" sh "$PACKAGE_SH" --verify-only \
    --archive "$OUT_DIR/$ARCHIVE_NAME" \
    --checksum-file "$OUT_DIR/$CHECKSUM_NAME" \
    --version "$WS_VERSION" \
    --target "$HOST_TARGET" \
    --metadata-out "$GK_META"
assert_meta "$GK_META" gatekeeper_status "rejected"

if PATH="$FAKE_BIN:$PATH" sh "$PACKAGE_SH" --verify-only \
    --require-gatekeeper \
    --archive "$OUT_DIR/$ARCHIVE_NAME" \
    --checksum-file "$OUT_DIR/$CHECKSUM_NAME" \
    --version "$WS_VERSION" \
    --target "$HOST_TARGET" >"$TMP_ROOT/gk.log" 2>&1; then
    fail "expected --require-gatekeeper to fail when spctl rejects binary"
fi
pass "Gatekeeper rejection recorded and enforced under --require-gatekeeper"

# 12. Release preparation workflow is valid YAML, read-only, and cannot publish or touch a tap.
[ -f "$WORKFLOW" ] || fail "missing workflow $WORKFLOW"
ruby -ryaml -e '
  data = YAML.load_file(ARGV[0])
  raise "permissions must be read-only contents: read" unless data["permissions"] == { "contents" => "read" }
  raw = File.read(ARGV[0])
  %w[gh\ release action-gh-release homebrew-tap releases/upload].each do |forbidden|
    raise "workflow must not contain #{forbidden}" if raw.include?(forbidden)
  end
  jobs = data.fetch("jobs")
  pkg = jobs.fetch("package")
  matrix = pkg.fetch("strategy").fetch("matrix").fetch("include")
  targets = matrix.map { |m| m.fetch("target") }.sort
  raise "matrix must build both macOS architectures" unless targets == %w[aarch64-apple-darwin x86_64-apple-darwin]
  raise "assemble job missing" unless jobs.key?("assemble")
' "$WORKFLOW" || fail "workflow policy validation failed"
pass "release-prepare.yml is valid, read-only, native arm64+x86_64, and non-publishing"

printf 'All packaging checks passed for %s (%s).\n' "$WS_VERSION" "$HOST_TARGET"

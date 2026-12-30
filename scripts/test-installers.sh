#!/bin/sh
set -eu

# Disposable local verification suite for scripts/generate-installers.sh, the
# generated install.sh, Formula/aion.rb, scripts/test-brew-tap.sh, and
# .github/workflows/release-prepare.yml.
#
# Uses fixture archives and mocked curl/uname/tar/brew shims so it runs offline,
# without Rust, without audio/MIDI, and without modifying ~/.local/bin,
# ~/.cargo/bin, /opt/homebrew, shell startup files, or any sound library.

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)
GEN_SH="$SCRIPT_DIR/generate-installers.sh"
TAP_TEST_SH="$SCRIPT_DIR/test-brew-tap.sh"
WORKFLOW="$REPO_ROOT/.github/workflows/release-prepare.yml"

TMP_ROOT=""
cleanup() {
    if [ -n "$TMP_ROOT" ]; then
        rm -rf "$TMP_ROOT"
    fi
}
trap cleanup EXIT
trap 'cleanup; exit 129' HUP
trap 'cleanup; exit 130' INT
trap 'cleanup; exit 143' TERM

TMP_ROOT=$(mktemp -d "${TMPDIR:-/tmp}/aion-test-installers.XXXXXX")

pass() {
    printf 'PASS: %s\n' "$1"
}

fail() {
    printf 'FAIL: %s\n' "$1" >&2
    exit 1
}

assert_empty_dir() {
    dir="$1"
    if [ -d "$dir" ]; then
        count=$(find "$dir" -mindepth 1 | wc -l | tr -d '[:space:]')
        [ "$count" -eq 0 ] || fail "expected empty dir $dir (found $count entries)"
    fi
}

assert_no_temp_leaks() {
    tmp_dir="$1"
    leaks=$(find "$tmp_dir" -maxdepth 1 -name 'aion-install.*' | wc -l | tr -d '[:space:]')
    [ "$leaks" -eq 0 ] || fail "found leftover aion-install temp dir(s) in $tmp_dir"
}

assert_no_staged_leaks() {
    bin_dir="$1"
    if [ -d "$bin_dir" ]; then
        leaks=$(find "$bin_dir" -maxdepth 1 -name '.aion.*' | wc -l | tr -d '[:space:]')
        [ "$leaks" -eq 0 ] || fail "found leftover staged .aion.* file(s) in $bin_dir"
    fi
}

file_sha256() {
    shasum -a 256 "$1" | awk '{ print $1 }'
}

# Build a fixture tarball containing strictly a single top-level 'aion' script.
make_fixture_archive() {
    dest_dir="$1"
    version="$2"
    target="$3"
    marker="$4"
    mode="${5:-0755}"

    stage="$TMP_ROOT/fx-${version}-${target}-${marker}"
    rm -rf "$stage"
    mkdir -p "$stage"
    cat > "$stage/aion" <<EOF
#!/bin/sh
if [ "\${1:-}" = "--version" ]; then
    printf 'aion %s\n' '${version}'
    exit 0
fi
printf 'fixture %s %s\n' '${version}' '${marker}'
EOF
    chmod "$mode" "$stage/aion"
    archive_name="aion-${version}-${target}.tar.gz"
    COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -C "$stage" -cf - aion | gzip -n > "$dest_dir/$archive_name"
    (cd "$dest_dir" && shasum -a 256 "$archive_name" > "${archive_name}.sha256")
}

# Build a minimal disposable HOME with shell startup files and a music library.
seed_home() {
    home_dir="$1"
    mkdir -p "$home_dir/my-lib/patterns"
    printf '# zshrc sentinel\n' > "$home_dir/.zshrc"
    printf '# zprofile sentinel\n' > "$home_dir/.zprofile"
    printf '# bashrc sentinel\n' > "$home_dir/.bashrc"
    printf '# profile sentinel\n' > "$home_dir/.profile"
    printf '{"sc_version":"3.14.1"}\n' > "$home_dir/my-lib/aion.json"
    printf 'export const kick = { engine: "kick" };\n' > "$home_dir/my-lib/patterns/first.js"
}

snapshot_home_sentinels() {
    home_dir="$1"
    out_file="$2"
    {
        for rel in .zshrc .zprofile .bashrc .profile my-lib/aion.json my-lib/patterns/first.js; do
            printf '%s  %s\n' "$(file_sha256 "$home_dir/$rel")" "$rel"
        done
    } > "$out_file"
}

verify_home_sentinels() {
    home_dir="$1"
    expected_file="$2"
    actual_file="$TMP_ROOT/sentinel-actual.$$"
    snapshot_home_sentinels "$home_dir" "$actual_file"
    diff -u "$expected_file" "$actual_file" || fail "shell startup file or music library changed in $home_dir"
    rm -f "$actual_file"
}

# Create a minimal shim directory containing uname and curl mocks.
# Modes via env vars:
#   MOCK_OS (default: Darwin)
#   MOCK_ARCH (default: arm64)
#   MOCK_CURL_MODE: serve | fail | empty | corrupt | sleep_term
#   MOCK_CURL_FILE: path to fixture archive to serve
#   MOCK_CURL_EXPECT_URL: exact HTTPS URL curl must receive
#   MOCK_CURL_LOG: file to record invocations
#   MOCK_TAR_LOG: optional file to record tar invocations (wraps /usr/bin/tar)
make_shims() {
    shim_dir="$1"
    mkdir -p "$shim_dir"

    cat > "$shim_dir/uname" <<'EOF'
#!/bin/sh
case "${1:-}" in
    -s) printf '%s\n' "${MOCK_OS:-Darwin}" ;;
    -m) printf '%s\n' "${MOCK_ARCH:-arm64}" ;;
    *) exec /usr/bin/uname "$@" ;;
esac
EOF
    chmod 0755 "$shim_dir/uname"

    cat > "$shim_dir/curl" <<'EOF'
#!/bin/sh
set -eu
out=""
url=""
saw_proto=0
saw_tls=0
saw_fail=0

while [ "$#" -gt 0 ]; do
    case "$1" in
        --output|-o)
            out="$2"
            shift 2
            ;;
        --proto)
            if [ "$2" = "=https" ]; then
                saw_proto=1
            fi
            shift 2
            ;;
        --tlsv1.2)
            saw_tls=1
            shift
            ;;
        --fail|-f)
            saw_fail=1
            shift
            ;;
        --silent|-s|--show-error|-S|--location|-L)
            shift
            ;;
        http://*|https://*)
            url="$1"
            shift
            ;;
        *)
            shift
            ;;
    esac
done

if [ -n "${MOCK_CURL_LOG:-}" ]; then
    printf '%s\n' "$url" >> "$MOCK_CURL_LOG"
fi

[ "$saw_proto" -eq 1 ] || { printf 'mock curl: missing --proto =https\n' >&2; exit 90; }
[ "$saw_tls" -eq 1 ] || { printf 'mock curl: missing --tlsv1.2\n' >&2; exit 91; }
[ "$saw_fail" -eq 1 ] || { printf 'mock curl: missing --fail\n' >&2; exit 92; }
if [ -n "${MOCK_CURL_EXPECT_URL:-}" ] && [ "$url" != "$MOCK_CURL_EXPECT_URL" ]; then
    printf 'mock curl: unexpected URL %s (expected %s)\n' "$url" "$MOCK_CURL_EXPECT_URL" >&2
    exit 93
fi

case "${MOCK_CURL_MODE:-serve}" in
    serve)
        cp "$MOCK_CURL_FILE" "$out"
        ;;
    fail)
        printf 'curl: (22) The requested URL returned error: 404\n' >&2
        exit 22
        ;;
    empty)
        : > "$out"
        ;;
    corrupt)
        cp "$MOCK_CURL_FILE" "$out"
        printf 'X' >> "$out"
        ;;
    sleep_term)
        printf 'ready\n' > "${MOCK_CURL_READY:?}"
        sleep 2
        ;;
    *)
        printf 'mock curl: unknown mode %s\n' "$MOCK_CURL_MODE" >&2
        exit 94
        ;;
esac
EOF
    chmod 0755 "$shim_dir/curl"
}

make_tar_spy() {
    shim_dir="$1"
    mkdir -p "$shim_dir"
    cat > "$shim_dir/tar" <<'EOF'
#!/bin/sh
if [ -n "${MOCK_TAR_LOG:-}" ]; then
    printf '%s\n' "$*" >> "$MOCK_TAR_LOG"
fi
exec /usr/bin/tar "$@"
EOF
    chmod 0755 "$shim_dir/tar"
}

# 0. Syntax checks on repository scripts.
sh -n "$GEN_SH" "$TAP_TEST_SH" "$SCRIPT_DIR/test-installers.sh"
pass "POSIX syntax check passed for installer scripts"

# 1. Generate v0.1.0 and v0.2.0 fixture archives and installers.
FX_V1="$TMP_ROOT/fx-v1"
FX_V2="$TMP_ROOT/fx-v2"
DIST_V1="$TMP_ROOT/dist-v1"
DIST_V2="$TMP_ROOT/dist-v2"
mkdir -p "$FX_V1" "$FX_V2"

make_fixture_archive "$FX_V1" "0.1.0" "aarch64-apple-darwin" "arm64-v1"
make_fixture_archive "$FX_V1" "0.1.0" "x86_64-apple-darwin" "x86_64-v1"
cat "$FX_V1/aion-0.1.0-aarch64-apple-darwin.tar.gz.sha256" \
    "$FX_V1/aion-0.1.0-x86_64-apple-darwin.tar.gz.sha256" | sort -k2 > "$FX_V1/SHA256SUMS"

make_fixture_archive "$FX_V2" "0.2.0" "aarch64-apple-darwin" "arm64-v2"
make_fixture_archive "$FX_V2" "0.2.0" "x86_64-apple-darwin" "x86_64-v2"
cat "$FX_V2/aion-0.2.0-aarch64-apple-darwin.tar.gz.sha256" \
    "$FX_V2/aion-0.2.0-x86_64-apple-darwin.tar.gz.sha256" | sort -k2 > "$FX_V2/SHA256SUMS"

sh "$GEN_SH" --version "v0.1.0" --checksums "$FX_V1/SHA256SUMS" --out "$DIST_V1" >/dev/null
sh "$GEN_SH" --version "0.2.0" --checksums "$FX_V2/SHA256SUMS" --out "$DIST_V2" >/dev/null

[ -f "$DIST_V1/install.sh" ] && [ -x "$DIST_V1/install.sh" ] || fail "missing executable install.sh"
[ -f "$DIST_V1/Formula/aion.rb" ] || fail "missing Formula/aion.rb"
sh -n "$DIST_V1/install.sh" "$DIST_V2/install.sh"
ruby -c "$DIST_V1/Formula/aion.rb" >/dev/null
ruby -c "$DIST_V2/Formula/aion.rb" >/dev/null
pass "generated install.sh and Formula/aion.rb for v0.1.0 (tag-prefixed) and v0.2.0"

# 2. Generator rejects invalid inputs without writing outputs.
BAD_DIR="$TMP_ROOT/gen-bad"
mkdir -p "$BAD_DIR"

# Bad versions
for bad_ver in "" "bad" "0.1.0 bad" "0.1.0;rm"; do
    out="$BAD_DIR/out-ver"
    if sh "$GEN_SH" --version "$bad_ver" --checksums "$FX_V1/SHA256SUMS" --out "$out" >/dev/null 2>&1; then
        fail "generator accepted bad version '$bad_ver'"
    fi
    assert_empty_dir "$out"
done

# Missing one target
head -n 1 "$FX_V1/SHA256SUMS" > "$BAD_DIR/missing-one.sums"
if sh "$GEN_SH" --version "0.1.0" --checksums "$BAD_DIR/missing-one.sums" --out "$BAD_DIR/out-missing" >/dev/null 2>&1; then
    fail "generator accepted SHA256SUMS missing a target"
fi
assert_empty_dir "$BAD_DIR/out-missing"

# Duplicate target
cat "$FX_V1/aion-0.1.0-aarch64-apple-darwin.tar.gz.sha256" \
    "$FX_V1/aion-0.1.0-aarch64-apple-darwin.tar.gz.sha256" > "$BAD_DIR/dup.sums"
if sh "$GEN_SH" --version "0.1.0" --checksums "$BAD_DIR/dup.sums" --out "$BAD_DIR/out-dup" >/dev/null 2>&1; then
    fail "generator accepted duplicate target in SHA256SUMS"
fi
assert_empty_dir "$BAD_DIR/out-dup"

# Identical hashes for both CPUs
arm_sha_v1=$(awk '/aarch64/ { print $1 }' "$FX_V1/SHA256SUMS")
printf '%s  aion-0.1.0-aarch64-apple-darwin.tar.gz\n%s  aion-0.1.0-x86_64-apple-darwin.tar.gz\n' \
    "$arm_sha_v1" "$arm_sha_v1" > "$BAD_DIR/same-sha.sums"
if sh "$GEN_SH" --version "0.1.0" --checksums "$BAD_DIR/same-sha.sums" --out "$BAD_DIR/out-same" >/dev/null 2>&1; then
    fail "generator accepted identical hashes for both CPUs"
fi
assert_empty_dir "$BAD_DIR/out-same"

# Uppercase / malformed hash and extra line
upper_sha=$(printf '%s' "$arm_sha_v1" | tr 'a-f' 'A-F')
printf '%s  aion-0.1.0-aarch64-apple-darwin.tar.gz\n' "$upper_sha" > "$BAD_DIR/upper.sums"
if sh "$GEN_SH" --version "0.1.0" --checksums "$BAD_DIR/upper.sums" --out "$BAD_DIR/out-upper" >/dev/null 2>&1; then
    fail "generator accepted uppercase SHA-256"
fi
assert_empty_dir "$BAD_DIR/out-upper"

{
    cat "$FX_V1/SHA256SUMS"
    printf '%s  extra.tar.gz\n' "$arm_sha_v1"
} > "$BAD_DIR/extra.sums"
if sh "$GEN_SH" --version "0.1.0" --checksums "$BAD_DIR/extra.sums" --out "$BAD_DIR/out-extra" >/dev/null 2>&1; then
    fail "generator accepted extra line in SHA256SUMS"
fi
assert_empty_dir "$BAD_DIR/out-extra"
pass "generator rejected invalid versions, missing/duplicate/extra lines, uppercase and identical hashes"

# 3. Verify exact agreement across SHA256SUMS, install.sh, and Formula/aion.rb (both CPUs) and policy hygiene.
ruby - "$FX_V1/SHA256SUMS" "$DIST_V1/install.sh" "$DIST_V1/Formula/aion.rb" "0.1.0" <<'RUBY'
sums_path, script_path, formula_path, expected_ver = ARGV

sums = {}
File.readlines(sums_path).each do |line|
  sha, name = line.strip.split("  ", 2)
  sums[name] = sha
end

script = File.read(script_path)
extract_var = lambda do |name|
  m = script.match(/^#{Regexp.escape(name)}="([^"]+)"$/)
  abort "missing #{name} in install.sh" unless m
  m[1]
end

s_ver = extract_var.call("VERSION")
s_arm_url = extract_var.call("ARM64_URL")
s_arm_sha = extract_var.call("ARM64_SHA256")
s_x86_url = extract_var.call("X86_64_URL")
s_x86_sha = extract_var.call("X86_64_SHA256")

base = "https://github.com/sthunter/aion/releases/download/v#{expected_ver}"
arm_name = "aion-#{expected_ver}-aarch64-apple-darwin.tar.gz"
x86_name = "aion-#{expected_ver}-x86_64-apple-darwin.tar.gz"

abort "script version mismatch" unless s_ver == expected_ver
abort "script arm64 URL mismatch" unless s_arm_url == "#{base}/#{arm_name}"
abort "script x86_64 URL mismatch" unless s_x86_url == "#{base}/#{x86_name}"
abort "script arm64 sha mismatch" unless s_arm_sha == sums.fetch(arm_name)
abort "script x86_64 sha mismatch" unless s_x86_sha == sums.fetch(x86_name)

# Safety hygiene on install.sh
%w[xattr spctl http:// agent].each do |word|
  abort "install.sh must not contain #{word.inspect}" if script.downcase.include?(word)
end
script.each_line do |line|
  next if line.match?(/^\s*#/) || line.match?(/\b(without|no)\s+sudo\b/i)
  abort "install.sh must not invoke sudo: #{line.inspect}" if line.match?(/\bsudo\b/i)
  abort "install.sh must not write to shell startup files: #{line.inspect}" if line.match?(/>\s*.*(\.zshrc|\.zprofile|\.bashrc|\.bash_profile|\.profile|config\.fish)/)
end

# Load Formula/aion.rb against a minimal Homebrew DSL stub for both arm and intel.
def eval_formula(formula_path, arch)
  data = { arch: arch, urls: [], shas: [], installed: [], depends: [] }
  base_class = Class.new do
    define_singleton_method(:data) { data }
    define_singleton_method(:desc) { |v| data[:desc] = v }
    define_singleton_method(:homepage) { |v| data[:homepage] = v }
    define_singleton_method(:version) { |v| data[:version] = v }
    define_singleton_method(:depends_on) { |v| data[:depends] << v }
    define_singleton_method(:on_macos) { |&blk| blk.call }
    define_singleton_method(:on_arm) { |&blk| blk.call if arch == :arm }
    define_singleton_method(:on_intel) { |&blk| blk.call if arch == :intel }
    define_singleton_method(:url) { |v| data[:urls] << v }
    define_singleton_method(:sha256) { |v| data[:shas] << v }
    define_singleton_method(:test) { |&blk| data[:test_blk] = blk }
  end
  mod = Module.new
  mod.const_set(:Formula, base_class)
  mod.module_eval(File.read(formula_path), formula_path)
  cls = mod.const_get(:Aion)
  [cls, data]
end

%i[arm intel].each do |arch|
  cls, data = eval_formula(formula_path, arch)
  exp_url = arch == :arm ? s_arm_url : s_x86_url
  exp_sha = arch == :arm ? s_arm_sha : s_x86_sha
  abort "formula #{arch} desc invalid: #{data[:desc].inspect}" if data[:desc].to_s.empty? || data[:desc].end_with?(".")
  abort "formula #{arch} desc mentions agent" if data[:desc].downcase.include?("agent")
  abort "formula #{arch} homepage mismatch" unless data[:homepage] == "https://github.com/sthunter/aion"
  abort "formula #{arch} version mismatch" unless data[:version] == expected_ver
  abort "formula #{arch} missing depends_on :macos" unless data[:depends].include?(:macos)
  abort "formula #{arch} URL mismatch: #{data[:urls]}" unless data[:urls] == [exp_url]
  abort "formula #{arch} sha mismatch: #{data[:shas]}" unless data[:shas] == [exp_sha]

  inst = cls.allocate
  installed = []
  bin_stub = Object.new
  bin_stub.define_singleton_method(:install) { |name| installed << name }
  bin_stub.define_singleton_method(:to_s) { "/stub/bin" }
  inst.define_singleton_method(:bin) { bin_stub }
  inst.define_singleton_method(:version) { data[:version] }
  inst.install
  abort "formula #{arch} did not call bin.install 'aion'" unless installed == ["aion"]

  caveats = inst.caveats
  abort "formula #{arch} caveats missing SuperCollider 3.14.1" unless caveats.include?("SuperCollider 3.14.1")
  abort "formula #{arch} caveats must not mention xattr/spctl/sudo" if caveats =~ /xattr|spctl|sudo/i

  # Exercise test block for both matching and mismatching versions.
  inst.define_singleton_method(:shell_output) { |_cmd| "aion #{expected_ver}\n" }
  inst.define_singleton_method(:assert_equal) { |a, b| abort "test assertion failed: #{a.inspect} != #{b.inspect}" unless a == b }
  inst.instance_exec(&data[:test_blk])

  failed_as_expected = false
  inst.define_singleton_method(:shell_output) { |_cmd| "aion 9.9.9\n" }
  inst.define_singleton_method(:assert_equal) { |a, b| raise "mismatch" unless a == b }
  begin
    inst.instance_exec(&data[:test_blk])
  rescue RuntimeError
    failed_as_expected = true
  end
  abort "formula #{arch} test block failed to reject wrong version" unless failed_as_expected
end
RUBY
pass "install.sh, Formula/aion.rb, and SHA256SUMS agree on version, HTTPS URLs, and hashes for both CPUs"

# 4. Fresh install on arm64 (no sudo, no Rust, ~/.local/bin not on PATH).
SHIMS="$TMP_ROOT/shims"
make_shims "$SHIMS"

HOME_ARM="$TMP_ROOT/home-arm64"
TMP_ARM="$TMP_ROOT/tmp-arm64"
mkdir -p "$TMP_ARM"
seed_home "$HOME_ARM"
snapshot_home_sentinels "$HOME_ARM" "$TMP_ROOT/arm.sentinels"

arm_url_v1="https://github.com/sthunter/aion/releases/download/v0.1.0/aion-0.1.0-aarch64-apple-darwin.tar.gz"
env -i \
    HOME="$HOME_ARM" \
    TMPDIR="$TMP_ARM" \
    PATH="$SHIMS:/usr/bin:/bin" \
    MOCK_OS="Darwin" \
    MOCK_ARCH="arm64" \
    MOCK_CURL_MODE="serve" \
    MOCK_CURL_FILE="$FX_V1/aion-0.1.0-aarch64-apple-darwin.tar.gz" \
    MOCK_CURL_EXPECT_URL="$arm_url_v1" \
    sh "$DIST_V1/install.sh" > "$TMP_ROOT/arm-install.out" 2>&1

[ -x "$HOME_ARM/.local/bin/aion" ] || fail "arm64 binary not installed to ~/.local/bin/aion"
[ "$(stat -f '%Lp' "$HOME_ARM/.local/bin/aion")" = "755" ] || fail "installed binary mode is not 755"
[ "$("$HOME_ARM/.local/bin/aion" --version)" = "aion 0.1.0" ] || fail "arm64 version mismatch"
[ "$("$HOME_ARM/.local/bin/aion")" = "fixture 0.1.0 arm64-v1" ] || fail "arm64 fixture payload mismatch"
grep -q "Installed aion 0.1.0" "$TMP_ROOT/arm-install.out" || fail "missing installed version message"
grep -q "not currently on your PATH" "$TMP_ROOT/arm-install.out" || fail "missing PATH guidance"
grep -q "SuperCollider 3.14.1" "$TMP_ROOT/arm-install.out" || fail "missing SuperCollider 3.14.1 notice"
grep -q "does not edit shell startup files" "$TMP_ROOT/arm-install.out" || fail "missing no-startup-edit notice"
verify_home_sentinels "$HOME_ARM" "$TMP_ROOT/arm.sentinels"
assert_no_temp_leaks "$TMP_ARM"
assert_no_staged_leaks "$HOME_ARM/.local/bin"
pass "fresh arm64 install succeeded with version/PATH/SuperCollider output, untouched dotfiles/library, and clean temp dirs"

# 5. Fresh install on x86_64.
HOME_X86="$TMP_ROOT/home-x86_64"
TMP_X86="$TMP_ROOT/tmp-x86_64"
mkdir -p "$TMP_X86"
seed_home "$HOME_X86"
snapshot_home_sentinels "$HOME_X86" "$TMP_ROOT/x86.sentinels"

x86_url_v1="https://github.com/sthunter/aion/releases/download/v0.1.0/aion-0.1.0-x86_64-apple-darwin.tar.gz"
env -i \
    HOME="$HOME_X86" \
    TMPDIR="$TMP_X86" \
    PATH="$SHIMS:/usr/bin:/bin" \
    MOCK_OS="Darwin" \
    MOCK_ARCH="x86_64" \
    MOCK_CURL_MODE="serve" \
    MOCK_CURL_FILE="$FX_V1/aion-0.1.0-x86_64-apple-darwin.tar.gz" \
    MOCK_CURL_EXPECT_URL="$x86_url_v1" \
    sh "$DIST_V1/install.sh" > "$TMP_ROOT/x86-install.out" 2>&1

[ "$("$HOME_X86/.local/bin/aion" --version)" = "aion 0.1.0" ] || fail "x86_64 version mismatch"
[ "$("$HOME_X86/.local/bin/aion")" = "fixture 0.1.0 x86_64-v1" ] || fail "x86_64 fixture payload mismatch"
verify_home_sentinels "$HOME_X86" "$TMP_ROOT/x86.sentinels"
assert_no_temp_leaks "$TMP_X86"
assert_no_staged_leaks "$HOME_X86/.local/bin"
pass "fresh x86_64 install selected x86_64 HTTPS URL and installed verified fixture"

# 6. Upgrade v0.1.0 -> v0.2.0 (with ~/.local/bin on PATH).
arm_url_v2="https://github.com/sthunter/aion/releases/download/v0.2.0/aion-0.2.0-aarch64-apple-darwin.tar.gz"
env -i \
    HOME="$HOME_ARM" \
    TMPDIR="$TMP_ARM" \
    PATH="$HOME_ARM/.local/bin:$SHIMS:/usr/bin:/bin" \
    MOCK_OS="Darwin" \
    MOCK_ARCH="arm64" \
    MOCK_CURL_MODE="serve" \
    MOCK_CURL_FILE="$FX_V2/aion-0.2.0-aarch64-apple-darwin.tar.gz" \
    MOCK_CURL_EXPECT_URL="$arm_url_v2" \
    sh "$DIST_V2/install.sh" > "$TMP_ROOT/arm-upgrade.out" 2>&1

[ "$("$HOME_ARM/.local/bin/aion" --version)" = "aion 0.2.0" ] || fail "upgrade version mismatch"
[ "$("$HOME_ARM/.local/bin/aion")" = "fixture 0.2.0 arm64-v2" ] || fail "upgrade payload mismatch"
grep -q "Updated aion 0.1.0 -> aion 0.2.0" "$TMP_ROOT/arm-upgrade.out" || fail "missing upgrade message"
if grep -q "not currently on your PATH" "$TMP_ROOT/arm-upgrade.out"; then
    fail "unexpected PATH missing warning when ~/.local/bin is on PATH"
fi
verify_home_sentinels "$HOME_ARM" "$TMP_ROOT/arm.sentinels"
assert_no_temp_leaks "$TMP_ARM"
assert_no_staged_leaks "$HOME_ARM/.local/bin"
pass "upgrade v0.1.0 -> v0.2.0 replaced binary atomically without touching dotfiles or library"

# 7. Shadowing detection: Cargo and Homebrew binaries earlier on PATH (and no false positive when after).
mkdir -p "$HOME_ARM/.cargo/bin"
cat > "$HOME_ARM/.cargo/bin/aion" <<'EOF'
#!/bin/sh
printf 'aion 0.0.8\n'
EOF
chmod 0755 "$HOME_ARM/.cargo/bin/aion"
cargo_sha=$(file_sha256 "$HOME_ARM/.cargo/bin/aion")

env -i \
    HOME="$HOME_ARM" \
    TMPDIR="$TMP_ARM" \
    PATH="$HOME_ARM/.cargo/bin:$HOME_ARM/.local/bin:$SHIMS:/usr/bin:/bin" \
    MOCK_OS="Darwin" \
    MOCK_ARCH="arm64" \
    MOCK_CURL_MODE="serve" \
    MOCK_CURL_FILE="$FX_V2/aion-0.2.0-aarch64-apple-darwin.tar.gz" \
    sh "$DIST_V2/install.sh" > "$TMP_ROOT/shadow-cargo.out" 2>&1
grep -q "existing Cargo install appears earlier on your PATH" "$TMP_ROOT/shadow-cargo.out" || fail "did not detect Cargo shadowing binary"
[ "$(file_sha256 "$HOME_ARM/.cargo/bin/aion")" = "$cargo_sha" ] || fail "Cargo binary was modified"

FAKE_BREW="$TMP_ROOT/fake-homebrew"
mkdir -p "$FAKE_BREW/Cellar/aion/0.0.9/bin" "$FAKE_BREW/bin"
cat > "$FAKE_BREW/Cellar/aion/0.0.9/bin/aion" <<'EOF'
#!/bin/sh
printf 'aion 0.0.9\n'
EOF
chmod 0755 "$FAKE_BREW/Cellar/aion/0.0.9/bin/aion"
ln -s "../Cellar/aion/0.0.9/bin/aion" "$FAKE_BREW/bin/aion"
brew_sha=$(file_sha256 "$FAKE_BREW/Cellar/aion/0.0.9/bin/aion")

env -i \
    HOME="$HOME_ARM" \
    TMPDIR="$TMP_ARM" \
    PATH="$FAKE_BREW/bin:$SHIMS:/usr/bin:/bin" \
    MOCK_OS="Darwin" \
    MOCK_ARCH="arm64" \
    MOCK_CURL_MODE="serve" \
    MOCK_CURL_FILE="$FX_V2/aion-0.2.0-aarch64-apple-darwin.tar.gz" \
    sh "$DIST_V2/install.sh" > "$TMP_ROOT/shadow-brew.out" 2>&1
grep -q "existing Homebrew install appears earlier on your PATH" "$TMP_ROOT/shadow-brew.out" || fail "did not detect Homebrew shadowing binary"
grep -q "not currently on your PATH" "$TMP_ROOT/shadow-brew.out" || fail "missing PATH guidance alongside Homebrew warning"
[ "$(file_sha256 "$FAKE_BREW/Cellar/aion/0.0.9/bin/aion")" = "$brew_sha" ] || fail "Homebrew binary was modified"

env -i \
    HOME="$HOME_ARM" \
    TMPDIR="$TMP_ARM" \
    PATH="$HOME_ARM/.local/bin:$HOME_ARM/.cargo/bin:$FAKE_BREW/bin:$SHIMS:/usr/bin:/bin" \
    MOCK_OS="Darwin" \
    MOCK_ARCH="arm64" \
    MOCK_CURL_MODE="serve" \
    MOCK_CURL_FILE="$FX_V2/aion-0.2.0-aarch64-apple-darwin.tar.gz" \
    sh "$DIST_V2/install.sh" > "$TMP_ROOT/no-shadow.out" 2>&1
if grep -q "appears earlier on your PATH" "$TMP_ROOT/no-shadow.out"; then
    fail "false shadowing warning when ~/.local/bin is first on PATH"
fi
pass "detected Cargo and Homebrew binaries earlier on PATH without modifying them or false positives"

# 8. Failure modes preserve prior install inode/bytes, library, dotfiles, and leave no temp files.
prior_sha=$(file_sha256 "$HOME_ARM/.local/bin/aion")
prior_inode=$(stat -f '%i' "$HOME_ARM/.local/bin/aion")
assert_prior_intact() {
    [ "$(file_sha256 "$HOME_ARM/.local/bin/aion")" = "$prior_sha" ] || fail "prior binary bytes changed after $1"
    [ "$(stat -f '%i' "$HOME_ARM/.local/bin/aion")" = "$prior_inode" ] || fail "prior binary inode changed after $1"
    verify_home_sentinels "$HOME_ARM" "$TMP_ROOT/arm.sentinels"
    assert_no_temp_leaks "$TMP_ARM"
    assert_no_staged_leaks "$HOME_ARM/.local/bin"
}

# 8a. Unsupported OS (Linux) & unsupported arch (armv7l) & unknown flag; curl must never run.
CURL_LOG="$TMP_ROOT/curl-nope.log"
: > "$CURL_LOG"
for bad_pair in "Linux:x86_64" "Darwin:armv7l"; do
    bad_os="${bad_pair%%:*}"
    bad_arch="${bad_pair#*:}"
    if env -i \
        HOME="$HOME_ARM" TMPDIR="$TMP_ARM" PATH="$SHIMS:/usr/bin:/bin" \
        MOCK_OS="$bad_os" MOCK_ARCH="$bad_arch" MOCK_CURL_LOG="$CURL_LOG" \
        sh "$DIST_V1/install.sh" >/dev/null 2>&1; then
        fail "expected $bad_os/$bad_arch to be rejected"
    fi
    assert_prior_intact "$bad_os/$bad_arch"
done

if env -i HOME="$HOME_ARM" TMPDIR="$TMP_ARM" PATH="$SHIMS:/usr/bin:/bin" \
    MOCK_CURL_LOG="$CURL_LOG" sh "$DIST_V1/install.sh" --url https://evil.example/x >/dev/null 2>&1; then
    fail "expected unknown flag to be rejected"
fi
[ ! -s "$CURL_LOG" ] || fail "curl was invoked on unsupported platform or invalid flag"
assert_prior_intact "unknown flag"

# Fresh home should not even create ~/.local/bin on unsupported platform.
HOME_UNSUP="$TMP_ROOT/home-unsup"
mkdir -p "$HOME_UNSUP"
if env -i HOME="$HOME_UNSUP" TMPDIR="$TMP_ARM" PATH="$SHIMS:/usr/bin:/bin" \
    MOCK_OS="Linux" MOCK_ARCH="x86_64" sh "$DIST_V1/install.sh" >/dev/null 2>&1; then
    fail "expected Linux fresh home to fail"
fi
[ ! -e "$HOME_UNSUP/.local" ] || fail "created ~/.local on unsupported platform"
pass "unsupported platforms and unknown options rejected before downloading or creating ~/.local/bin"

# 8b. Download failure & empty download.
if env -i HOME="$HOME_ARM" TMPDIR="$TMP_ARM" PATH="$SHIMS:/usr/bin:/bin" \
    MOCK_OS="Darwin" MOCK_ARCH="arm64" MOCK_CURL_MODE="fail" \
    sh "$DIST_V1/install.sh" >/dev/null 2>&1; then
    fail "expected download failure to exit non-zero"
fi
assert_prior_intact "download failure"

if env -i HOME="$HOME_ARM" TMPDIR="$TMP_ARM" PATH="$SHIMS:/usr/bin:/bin" \
    MOCK_OS="Darwin" MOCK_ARCH="arm64" MOCK_CURL_MODE="empty" \
    sh "$DIST_V1/install.sh" >/dev/null 2>&1; then
    fail "expected empty download to exit non-zero"
fi
assert_prior_intact "empty download"
pass "download failure and empty download preserved prior install, library, and cleaned temp files"

# 8c. Corrupted archive fails SHA-256 BEFORE tar is ever invoked.
TAR_SPY_DIR="$TMP_ROOT/tar-spy"
make_tar_spy "$TAR_SPY_DIR"
TAR_LOG="$TMP_ROOT/tar-called.log"
: > "$TAR_LOG"
if env -i HOME="$HOME_ARM" TMPDIR="$TMP_ARM" PATH="$TAR_SPY_DIR:$SHIMS:/usr/bin:/bin" \
    MOCK_OS="Darwin" MOCK_ARCH="arm64" MOCK_CURL_MODE="corrupt" \
    MOCK_CURL_FILE="$FX_V1/aion-0.1.0-aarch64-apple-darwin.tar.gz" \
    MOCK_TAR_LOG="$TAR_LOG" \
    sh "$DIST_V1/install.sh" >/dev/null 2>&1; then
    fail "expected corrupted archive to fail SHA-256 check"
fi
[ ! -s "$TAR_LOG" ] || fail "tar was invoked on a corrupted archive before hash verification"
assert_prior_intact "corrupted archive"
pass "corrupted archive rejected before extraction with prior install and library intact"

# 8d. Valid hash but extra file / non-executable / wrong --version binary.
make_bad_release() {
    label="$1"
    stage_dir="$2"
    tar_args="$3"
    fx_dir="$TMP_ROOT/fx-bad-$label"
    dist_dir="$TMP_ROOT/dist-bad-$label"
    mkdir -p "$fx_dir"
    # shellcheck disable=SC2086
    COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -C "$stage_dir" -cf - $tar_args | gzip -n > "$fx_dir/aion-0.3.0-aarch64-apple-darwin.tar.gz"
    (cd "$fx_dir" && shasum -a 256 "aion-0.3.0-aarch64-apple-darwin.tar.gz" > "aion-0.3.0-aarch64-apple-darwin.tar.gz.sha256")
    make_fixture_archive "$fx_dir" "0.3.0" "x86_64-apple-darwin" "dummy"
    cat "$fx_dir/aion-0.3.0-aarch64-apple-darwin.tar.gz.sha256" \
        "$fx_dir/aion-0.3.0-x86_64-apple-darwin.tar.gz.sha256" | sort -k2 > "$fx_dir/SHA256SUMS"
    sh "$GEN_SH" --version "0.3.0" --checksums "$fx_dir/SHA256SUMS" --out "$dist_dir" >/dev/null
    err_log="$TMP_ROOT/bad-${label}.stderr"
    if env -i HOME="$HOME_ARM" TMPDIR="$TMP_ARM" PATH="$SHIMS:/usr/bin:/bin" \
        MOCK_OS="Darwin" MOCK_ARCH="arm64" MOCK_CURL_MODE="serve" \
        MOCK_CURL_FILE="$fx_dir/aion-0.3.0-aarch64-apple-darwin.tar.gz" \
        sh "$dist_dir/install.sh" >/dev/null 2>"$err_log"; then
        fail "expected bad archive ($label) to be rejected"
    fi
    assert_prior_intact "bad archive ($label)"
}

BAD_EXTRA="$TMP_ROOT/stage-extra"
mkdir -p "$BAD_EXTRA"
printf '#!/bin/sh\necho aion 0.3.0\n' > "$BAD_EXTRA/aion"
chmod 0755 "$BAD_EXTRA/aion"
printf 'nope\n' > "$BAD_EXTRA/extra.txt"
make_bad_release "extra-file" "$BAD_EXTRA" "aion extra.txt"

BAD_NOEXEC="$TMP_ROOT/stage-noexec"
mkdir -p "$BAD_NOEXEC"
printf '#!/bin/sh\necho aion 0.3.0\n' > "$BAD_NOEXEC/aion"
chmod 0644 "$BAD_NOEXEC/aion"
make_bad_release "non-exec" "$BAD_NOEXEC" "aion"

BAD_VER="$TMP_ROOT/stage-wrongver"
mkdir -p "$BAD_VER"
printf '#!/bin/sh\necho aion 9.9.9\n' > "$BAD_VER/aion"
chmod 0755 "$BAD_VER/aion"
make_bad_release "wrong-ver" "$BAD_VER" "aion"

BAD_SYM="$TMP_ROOT/stage-symlink"
mkdir -p "$BAD_SYM"
ln -s /bin/echo "$BAD_SYM/aion"
make_bad_release "symlink" "$BAD_SYM" "aion"

BAD_EXTRACTED_ERR="$TMP_ROOT/stage-extracted-err"
mkdir -p "$BAD_EXTRACTED_ERR"
cat > "$BAD_EXTRACTED_ERR/aion" <<'EOF'
#!/bin/sh
printf 'dyld: simulated launch error\n' >&2
exit 1
EOF
chmod 0755 "$BAD_EXTRACTED_ERR/aion"
make_bad_release "extracted-stderr" "$BAD_EXTRACTED_ERR" "aion"
grep -q "dyld: simulated launch error" "$TMP_ROOT/bad-extracted-stderr.stderr" || \
    fail "install.sh did not surface extracted binary --version stderr"

BAD_STAGED_ERR="$TMP_ROOT/stage-staged-err"
mkdir -p "$BAD_STAGED_ERR"
cat > "$BAD_STAGED_ERR/aion" <<'EOF'
#!/bin/sh
case "$0" in
    */extract/aion) printf 'aion 0.3.0\n'; exit 0 ;;
    *) printf 'staged: simulated exec error\n' >&2; exit 1 ;;
esac
EOF
chmod 0755 "$BAD_STAGED_ERR/aion"
make_bad_release "staged-stderr" "$BAD_STAGED_ERR" "aion"
grep -q "staged: simulated exec error" "$TMP_ROOT/bad-staged-stderr.stderr" || \
    fail "install.sh did not surface staged binary --version stderr"
pass "extra file, non-executable, wrong-version, symlink, and failing --version (with stderr) archives rejected with prior install intact"

# 8e. SIGTERM cleans temp dir and exits non-zero.
READY_FLAG="$TMP_ROOT/curl-ready"
rm -f "$READY_FLAG"
env -i HOME="$HOME_ARM" TMPDIR="$TMP_ARM" PATH="$SHIMS:/usr/bin:/bin" \
    MOCK_OS="Darwin" MOCK_ARCH="arm64" MOCK_CURL_MODE="sleep_term" MOCK_CURL_READY="$READY_FLAG" \
    sh "$DIST_V1/install.sh" >/dev/null 2>&1 &
inst_pid=$!
waited=0
while [ ! -f "$READY_FLAG" ] && [ "$waited" -lt 50 ]; do
    sleep 0.1
    waited=$((waited + 1))
done
[ -f "$READY_FLAG" ] || fail "mock curl did not start for SIGTERM test"
kill -TERM "$inst_pid" 2>/dev/null || true
if wait "$inst_pid"; then
    fail "expected SIGTERM-interrupted installer to exit non-zero"
fi
assert_prior_intact "SIGTERM interruption"
pass "SIGTERM cleaned temporary files and preserved prior install"

# 9. Verify scripts/test-brew-tap.sh logic using a mocked `brew` (never touches real /opt/homebrew).
BREW_MOCK_DIR="$TMP_ROOT/brew-mock"
BREW_LOG="$TMP_ROOT/brew-mock.log"
BREW_PREFIX="$TMP_ROOT/brew-prefix"
mkdir -p "$BREW_MOCK_DIR" "$BREW_PREFIX/bin"
cat > "$BREW_MOCK_DIR/brew" <<EOF
#!/bin/sh
printf '%s\n' "\$*" >> "$BREW_LOG"
case "\$1" in
    list) exit 1 ;;
    --prefix) printf '%s\n' "$BREW_PREFIX" ;;
    tap) exit 0 ;;
    install)
        cat > "$BREW_PREFIX/bin/aion" <<'BIN'
#!/bin/sh
printf 'aion 0.1.0\n'
BIN
        chmod 0755 "$BREW_PREFIX/bin/aion"
        exit 0
        ;;
    test) exit 0 ;;
    uninstall) rm -f "$BREW_PREFIX/bin/aion"; exit 0 ;;
    untap) exit 0 ;;
    *) exit 0 ;;
esac
EOF
chmod 0755 "$BREW_MOCK_DIR/brew"
: > "$BREW_LOG"

PATH="$BREW_MOCK_DIR:$SHIMS:$PATH" \
    MOCK_OS="Darwin" MOCK_ARCH="arm64" \
    sh "$TAP_TEST_SH" \
    --formula "$DIST_V1/Formula/aion.rb" \
    --archive-dir "$FX_V1" \
    --checksums "$FX_V1/SHA256SUMS" \
    --version "0.1.0" >/dev/null

grep -q '^tap aion-local-ci/verify-' "$BREW_LOG" || fail "test-brew-tap.sh did not call brew tap"
grep -q '^install --formula aion-local-ci/verify-' "$BREW_LOG" || fail "test-brew-tap.sh did not call brew install"
grep -q '^test aion-local-ci/verify-' "$BREW_LOG" || fail "test-brew-tap.sh did not call brew test"
grep -q '^uninstall --formula --ignore-dependencies aion-local-ci/verify-' "$BREW_LOG" || fail "test-brew-tap.sh did not uninstall on cleanup"
grep -q '^untap aion-local-ci/verify-' "$BREW_LOG" || fail "test-brew-tap.sh did not untap on cleanup"
[ ! -e "$BREW_PREFIX/bin/aion" ] || fail "mock brew uninstall did not remove linked binary"

# Verify partial/failing brew install still runs uninstall and untap during cleanup.
BREW_PARTIAL_DIR="$TMP_ROOT/brew-partial-mock"
BREW_PARTIAL_LOG="$TMP_ROOT/brew-partial.log"
mkdir -p "$BREW_PARTIAL_DIR"
cat > "$BREW_PARTIAL_DIR/brew" <<EOF
#!/bin/sh
printf '%s\n' "\$*" >> "$BREW_PARTIAL_LOG"
case "\$1" in
    list) exit 1 ;;
    tap) exit 0 ;;
    install)
        printf '#!/bin/sh\n' > "$BREW_PREFIX/bin/aion"
        chmod 0755 "$BREW_PREFIX/bin/aion"
        exit 1
        ;;
    uninstall) rm -f "$BREW_PREFIX/bin/aion"; exit 0 ;;
    untap) exit 0 ;;
    *) exit 0 ;;
esac
EOF
chmod 0755 "$BREW_PARTIAL_DIR/brew"
: > "$BREW_PARTIAL_LOG"
if PATH="$BREW_PARTIAL_DIR:$SHIMS:$PATH" MOCK_OS="Darwin" MOCK_ARCH="arm64" \
    sh "$TAP_TEST_SH" \
    --formula "$DIST_V1/Formula/aion.rb" \
    --archive-dir "$FX_V1" \
    --checksums "$FX_V1/SHA256SUMS" \
    --version "0.1.0" >/dev/null 2>&1; then
    fail "test-brew-tap.sh succeeded despite failing brew install"
fi
grep -q '^uninstall --formula --ignore-dependencies aion-local-ci/verify-' "$BREW_PARTIAL_LOG" || \
    fail "test-brew-tap.sh did not uninstall after partial brew install failure"
grep -q '^untap aion-local-ci/verify-' "$BREW_PARTIAL_LOG" || \
    fail "test-brew-tap.sh did not untap after partial brew install failure"
[ ! -e "$BREW_PREFIX/bin/aion" ] || fail "partial brew install left linked binary behind"

# Verify test-brew-tap.sh refuses corrupted candidate archives and existing Homebrew installs.
CORRUPT_FX="$TMP_ROOT/corrupt-fx"
mkdir -p "$CORRUPT_FX"
cp "$FX_V1/aion-0.1.0-aarch64-apple-darwin.tar.gz" "$CORRUPT_FX/"
printf 'X' >> "$CORRUPT_FX/aion-0.1.0-aarch64-apple-darwin.tar.gz"
if PATH="$BREW_MOCK_DIR:$SHIMS:$PATH" MOCK_OS="Darwin" MOCK_ARCH="arm64" \
    sh "$TAP_TEST_SH" \
    --formula "$DIST_V1/Formula/aion.rb" \
    --archive-dir "$CORRUPT_FX" \
    --checksums "$FX_V1/SHA256SUMS" \
    --version "0.1.0" >/dev/null 2>&1; then
    fail "test-brew-tap.sh accepted corrupted candidate archive"
fi

BREW_INSTALLED_DIR="$TMP_ROOT/brew-installed-mock"
mkdir -p "$BREW_INSTALLED_DIR"
cat > "$BREW_INSTALLED_DIR/brew" <<'EOF'
#!/bin/sh
if [ "${1:-}" = "list" ]; then
    exit 0
fi
exit 99
EOF
chmod 0755 "$BREW_INSTALLED_DIR/brew"
if PATH="$BREW_INSTALLED_DIR:$SHIMS:$PATH" MOCK_OS="Darwin" MOCK_ARCH="arm64" \
    sh "$TAP_TEST_SH" \
    --formula "$DIST_V1/Formula/aion.rb" \
    --archive-dir "$FX_V1" \
    --checksums "$FX_V1/SHA256SUMS" \
    --version "0.1.0" >/dev/null 2>&1; then
    fail "test-brew-tap.sh ran despite existing Homebrew aion install"
fi
pass "test-brew-tap.sh exercised tap/install/test/cleanup sequence and safety guards (mocked brew; real brew runs in CI)"

# 10. Workflow policy check: read-only, generates installers in assemble, runs verify-brew on both CPUs.
ruby -ryaml -e '
  data = YAML.load_file(ARGV[0])
  raise "top-level permissions must be read-only contents: read" unless data["permissions"] == { "contents" => "read" }
  jobs = data.fetch("jobs")
  jobs.each do |name, job|
    if job.key?("permissions")
      raise "job #{name} must not override permissions" unless job["permissions"] == { "contents" => "read" }
    end
  end
  assemble_raw = YAML.dump(jobs.fetch("assemble"))
  raise "assemble must run scripts/generate-installers.sh" unless assemble_raw.include?("scripts/generate-installers.sh")
  brew_job = jobs.fetch("verify-brew")
  matrix = brew_job.fetch("strategy").fetch("matrix").fetch("include")
  targets = matrix.map { |m| m.fetch("target") }.sort
  raise "verify-brew must test both macOS architectures" unless targets == %w[aarch64-apple-darwin x86_64-apple-darwin]
  brew_raw = YAML.dump(brew_job)
  raise "verify-brew must run scripts/test-brew-tap.sh" unless brew_raw.include?("scripts/test-brew-tap.sh")
  raise "verify-brew must run scripts/test-installers.sh" unless brew_raw.include?("scripts/test-installers.sh")
' "$WORKFLOW" || fail "release-prepare.yml T-70 policy check failed"
pass "release-prepare.yml generates installers and runs disposable Homebrew tap tests on both CPUs with read-only permissions"

printf 'All installer checks passed.\n'

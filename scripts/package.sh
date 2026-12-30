#!/bin/sh
set -eu

# Package and verify a native macOS release archive for aion-cli.
# Outputs (in --out dir, default ./dist):
#   aion-<version>-<target>.tar.gz
#   aion-<version>-<target>.tar.gz.sha256
#   aion-<version>-<target>.metadata.txt
#
# This script never publishes a GitHub Release or modifies any Homebrew tap.

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)
CALLER_PWD=$(pwd)

usage() {
    cat <<'EOF'
Usage:
  sh scripts/package.sh [options]
  sh scripts/package.sh --verify-only --archive <path> --checksum-file <path> [options]

Options:
  --version <ver>         Expected version (exact workspace version or single leading 'v').
  --out <dir>             Output directory for packaged artifacts (default: dist).
  --target <triple>       Target triple (default: native host target; must match host).
  --skip-build            Reuse target/release/aion without running cargo build.
  --require-gatekeeper    Fail unless spctl --assess reports accepted.
  --verify-only           Verify an existing archive without building or repacking.
  --archive <path>        Archive path to verify (required with --verify-only).
  --checksum-file <path>  SHA-256 file to verify (required with --verify-only).
  --metadata-out <path>   Write verification metadata to this file (optional in --verify-only).
  -h, --help              Show this help.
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

detect_host_target() {
    os=$(uname -s)
    [ "$os" = "Darwin" ] || die "macOS is required (found OS: $os)"

    arch=$(uname -m)
    case "$arch" in
        arm64) printf '%s\n' "aarch64-apple-darwin" ;;
        x86_64) printf '%s\n' "x86_64-apple-darwin" ;;
        *) die "unsupported macOS architecture: $arch" ;;
    esac
}

target_to_macho_arch() {
    case "$1" in
        aarch64-apple-darwin) printf '%s\n' "arm64" ;;
        x86_64-apple-darwin) printf '%s\n' "x86_64" ;;
        *) die "unsupported target triple: $1" ;;
    esac
}

read_workspace_version() {
    cargo_toml="$REPO_ROOT/Cargo.toml"
    [ -f "$cargo_toml" ] || die "missing Cargo.toml at $cargo_toml"

    ver=$(awk '
        /^\[workspace\.package\][[:space:]]*$/ { in_ws = 1; next }
        /^\[/ { in_ws = 0 }
        in_ws && /^version[[:space:]]*=/ {
            line = $0
            sub(/^version[[:space:]]*=[[:space:]]*"/, "", line)
            sub(/".*$/, "", line)
            print line
            exit
        }
    ' "$cargo_toml")

    [ -n "$ver" ] || die "could not read [workspace.package].version from $cargo_toml"
    printf '%s\n' "$ver"
}

validate_version_string() {
    printf '%s\n' "$1" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$'
}

normalize_and_check_version() {
    ws_ver="$1"
    validate_version_string "$ws_ver" || die "workspace version '$ws_ver' is not valid semver"

    if [ "$version_set" -eq 0 ]; then
        printf '%s\n' "$ws_ver"
        return 0
    fi

    [ -n "$requested_version" ] || die "requested version cannot be empty (workspace version is '$ws_ver')"

    # Reject leading/trailing whitespace or control characters.
    case "$requested_version" in
        *[[:space:]]*) die "requested version '$requested_version' contains whitespace" ;;
    esac

    # Allow a single leading 'v' to match GitHub Release tags (e.g. v0.1.0 -> 0.1.0).
    normalized="${requested_version#v}"

    if [ "$normalized" != "$ws_ver" ]; then
        die "requested version '$requested_version' does not match workspace version '$ws_ver'"
    fi

    printf '%s\n' "$ws_ver"
}

sanitize_one_line() {
    tr '\r\n' '  ' | sed 's/  */ /g; s/^ //; s/ $//'
}

verify_archive() {
    va_archive="$1"
    va_checksum="$2"
    va_version="$3"
    va_target="$4"
    va_meta_out="$5"
    va_rustc_ver="$6"

    va_arch=$(target_to_macho_arch "$va_target")
    va_expected_name="aion-${va_version}-${va_target}.tar.gz"

    [ -f "$va_archive" ] || die "archive not found: $va_archive"
    [ -f "$va_checksum" ] || die "checksum file not found: $va_checksum"

    va_actual_name=$(basename "$va_archive")
    [ "$va_actual_name" = "$va_expected_name" ] || \
        die "archive name '$va_actual_name' does not match expected '$va_expected_name'"

    # Validate checksum format strictly: single line '<64 lowercase hex>  <expected archive name>'.
    line_count=$(wc -l < "$va_checksum" | tr -d '[:space:]')
    [ "$line_count" -eq 1 ] || die "checksum file must contain exactly 1 line (found $line_count)"

    checksum_line=$(cat "$va_checksum")
    va_expected_name_re=$(printf '%s\n' "$va_expected_name" | sed 's/\./\\./g')
    printf '%s\n' "$checksum_line" | grep -Eq "^[0-9a-f]{64}  ${va_expected_name_re}$" || \
        die "checksum file format or filename mismatch in $va_checksum"

    va_archive_dir=$(CDPATH= cd -- "$(dirname -- "$va_archive")" && pwd)
    va_checksum_abs=$(resolve_path "$va_checksum")
    (cd "$va_archive_dir" && shasum -a 256 -c "$va_checksum_abs") >/dev/null || \
        die "SHA-256 checksum verification failed for $va_expected_name"

    va_sha256=$(printf '%s\n' "$checksum_line" | awk '{ print $1 }')
    va_size=$(stat -f '%z' "$va_archive")

    # Verify archive contains strictly a single top-level file named 'aion'.
    va_entries=$(tar -tzf "$va_archive")
    [ "$va_entries" = "aion" ] || \
        die "archive must contain only top-level 'aion' (found: $(printf '%s' "$va_entries" | sanitize_one_line))"

    # Verify archived permissions include execute bits.
    va_tar_mode=$(tar -tvzf "$va_archive" | awk 'NR == 1 { print $1 }')
    case "$va_tar_mode" in
        -*x*x*x*) ;;
        -*) die "archived 'aion' is not executable (mode: $va_tar_mode)" ;;
        *) die "archived 'aion' is not a regular file (mode: $va_tar_mode)" ;;
    esac

    va_extract_dir=$(mktemp -d "$WORK_ROOT/extract.XXXXXX")
    tar -xzf "$va_archive" -C "$va_extract_dir"
    va_bin="$va_extract_dir/aion"

    [ -f "$va_bin" ] && [ ! -L "$va_bin" ] || die "extracted 'aion' is missing or not a regular file"
    [ -x "$va_bin" ] || die "extracted 'aion' is not executable"
    va_mode=$(stat -f '%Lp' "$va_bin")

    # Check native Mach-O architecture (reject wrong arch or fat binaries).
    va_lipo_archs=$(lipo -archs "$va_bin")
    [ "$va_lipo_archs" = "$va_arch" ] || \
        die "binary architecture '$va_lipo_archs' does not match expected '$va_arch'"

    va_file_desc=$(file "$va_bin")
    case "$va_file_desc" in
        *"Mach-O 64-bit executable"*"$va_arch"*) ;;
        *) die "unexpected binary format: $va_file_desc" ;;
    esac

    # Inspect Mach-O minimum OS version, SDK version, and forbid LC_RPATH entries.
    va_load_cmds=$(otool -l "$va_bin")
    if printf '%s\n' "$va_load_cmds" | grep -q 'cmd LC_RPATH'; then
        die "binary contains unexpected LC_RPATH entries"
    fi

    va_min_sdk=$(printf '%s\n' "$va_load_cmds" | awk '
        $1 == "cmd" && $2 == "LC_BUILD_VERSION" { in_bv = 1; in_vm = 0; next }
        $1 == "cmd" && $2 == "LC_VERSION_MIN_MACOSX" { in_vm = 1; in_bv = 0; next }
        $1 == "cmd" { in_bv = 0; in_vm = 0 }
        in_bv && $1 == "minos" && minos == "" { minos = $2 }
        in_bv && $1 == "sdk" && sdk == "" { sdk = $2 }
        in_vm && $1 == "version" && minos == "" { minos = $2 }
        in_vm && $1 == "sdk" && sdk == "" { sdk = $2 }
        END { if (minos != "") print minos "\t" (sdk != "" ? sdk : "unknown") }
    ')
    [ -n "$va_min_sdk" ] || die "could not determine Mach-O minimum macOS version from otool -l"
    va_min_macos=$(printf '%s\n' "$va_min_sdk" | cut -f1)
    va_sdk=$(printf '%s\n' "$va_min_sdk" | cut -f2)

    # Check runtime linkage: system libraries only (/usr/lib/ or /System/Library/).
    va_libs_file="$WORK_ROOT/libs.$$"
    otool -L "$va_bin" | sed '1d; s/^[[:space:]]*//; s/ (compatibility version .*$//' > "$va_libs_file"
    [ -s "$va_libs_file" ] || die "otool -L reported no linked libraries"

    va_linked_libs=""
    while IFS= read -r lib; do
        [ -n "$lib" ] || continue
        case "$lib" in
            /usr/lib/*|/System/Library/*) ;;
            *) die "unexpected non-system runtime library dependency: $lib" ;;
        esac
        if [ -z "$va_linked_libs" ]; then
            va_linked_libs="$lib"
        else
            va_linked_libs="$va_linked_libs;$lib"
        fi
    done < "$va_libs_file"

    # Inspect code signature details and enforce valid signature on disk.
    if va_cs_info=$(codesign -dv --verbose=4 "$va_bin" 2>&1); then
        va_cs_sig=$(printf '%s\n' "$va_cs_info" | awk -F= '/^Signature=/{print $2; exit}')
        va_cs_auth=$(printf '%s\n' "$va_cs_info" | awk -F= '/^Authority=/{print $2; exit}')
        va_cs_team=$(printf '%s\n' "$va_cs_info" | awk -F= '/^TeamIdentifier=/{print $2; exit}')
        [ -n "$va_cs_sig" ] || va_cs_sig="signed"
        [ -n "$va_cs_auth" ] || va_cs_auth="none"
        [ -n "$va_cs_team" ] || va_cs_team="not set"
    else
        va_cs_sig="unsigned"
        va_cs_auth="none"
        va_cs_team="not set"
    fi

    if ! va_cs_verify=$(codesign --verify --strict --verbose=2 "$va_bin" 2>&1); then
        die "codesign verification failed (binary is unsigned, tampered, or blocked): $(printf '%s' "$va_cs_verify" | sanitize_one_line)"
    fi

    # Record quarantine state without modifying or clearing extended attributes.
    if xattr -p com.apple.quarantine "$va_bin" >/dev/null 2>&1; then
        va_quarantine="present"
    else
        va_quarantine="absent"
    fi

    # Assess and record Gatekeeper behavior.
    if va_spctl_status=$(spctl --status 2>&1); then
        va_spctl_status=$(printf '%s' "$va_spctl_status" | sanitize_one_line)
    else
        va_spctl_status=$(printf '%s' "$va_spctl_status" | sanitize_one_line)
        [ -n "$va_spctl_status" ] || va_spctl_status="unknown"
    fi

    if va_spctl_out=$(spctl --assess --type execute --verbose=4 "$va_bin" 2>&1); then
        va_spctl_rc=0
    else
        va_spctl_rc=$?
    fi
    va_spctl_detail=$(printf '%s' "$va_spctl_out" | sanitize_one_line)
    [ -n "$va_spctl_detail" ] || va_spctl_detail="exit $va_spctl_rc"

    if [ "$va_spctl_rc" -eq 0 ]; then
        va_gk_status="accepted"
        va_dist_note="Gatekeeper accepted the binary signature."
    elif printf '%s\n' "$va_spctl_detail" | grep -qi 'internal error in Code Signing subsystem'; then
        va_gk_status="unavailable"
        va_dist_note="spctl assessment could not run in this environment (internal error in Code Signing subsystem). Code signature integrity was verified on disk with codesign --verify --strict and the extracted binary executed cleanly. Ad-hoc signed binaries are not Developer ID signed or notarized; quarantined browser downloads require Developer ID signing and notarization."
    else
        va_gk_status="rejected"
        va_dist_note="Gatekeeper rejected the binary ($va_spctl_detail). Ad-hoc signed binaries are not Developer ID signed or notarized; quarantined browser downloads will be blocked by macOS. curl and Homebrew formula installs do not add com.apple.quarantine."
    fi

    if [ "$require_gatekeeper" -eq 1 ] && [ "$va_gk_status" != "accepted" ]; then
        die "Gatekeeper check failed (status=$va_gk_status, detail=$va_spctl_detail)"
    fi

    # Execute the extracted binary directly; a blocked or broken binary fails here.
    va_ver_stderr="$WORK_ROOT/ver.stderr.$$"
    if va_ver_out=$("$va_bin" --version </dev/null 2>"$va_ver_stderr"); then
        va_ver_rc=0
    else
        va_ver_rc=$?
    fi
    if [ "$va_ver_rc" -ne 0 ]; then
        va_err_text=$(sanitize_one_line < "$va_ver_stderr")
        die "extracted binary failed to run 'aion --version' (exit $va_ver_rc): $va_err_text"
    fi
    va_expected_ver_out="aion $va_version"
    [ "$va_ver_out" = "$va_expected_ver_out" ] || \
        die "unexpected 'aion --version' output: got '$va_ver_out', expected '$va_expected_ver_out'"

    va_tested_macos=$(sw_vers -productVersion)
    va_tested_build=$(sw_vers -buildVersion)
    va_tested_arch=$(uname -m)

    va_meta_content=$(cat <<EOF
version=$va_version
tag=v$va_version
target=$va_target
arch=$va_arch
archive=$va_expected_name
sha256=$va_sha256
size_bytes=$va_size
mode=$va_mode
tar_mode=$va_tar_mode
binary_min_macos=$va_min_macos
binary_sdk=$va_sdk
tested_macos_version=$va_tested_macos
tested_macos_build=$va_tested_build
tested_arch=$va_tested_arch
rustc_version=$va_rustc_ver
binary_version_output=$va_ver_out
codesign_signature=$va_cs_sig
codesign_authority=$va_cs_auth
codesign_team_identifier=$va_cs_team
codesign_verify=ok
quarantine_xattr=$va_quarantine
spctl_status=$va_spctl_status
gatekeeper_status=$va_gk_status
gatekeeper_detail=$va_spctl_detail
linked_libraries=$va_linked_libs
distribution_note=$va_dist_note
EOF
)

    if [ -n "$va_meta_out" ]; then
        mkdir -p "$(dirname -- "$va_meta_out")"
        printf '%s\n' "$va_meta_content" > "$va_meta_out"
    else
        printf '%s\n' "$va_meta_content"
    fi
}

version_set=0
requested_version=""
out_dir="dist"
target=""
skip_build=0
require_gatekeeper=0
verify_only=0
archive_arg=""
checksum_arg=""
metadata_out=""

while [ "$#" -gt 0 ]; do
    case "$1" in
        --version)
            [ "$#" -ge 2 ] || die "missing value for --version"
            version_set=1
            requested_version="$2"
            shift 2
            ;;
        --out)
            [ "$#" -ge 2 ] || die "missing value for --out"
            out_dir="$2"
            shift 2
            ;;
        --target)
            [ "$#" -ge 2 ] || die "missing value for --target"
            target="$2"
            shift 2
            ;;
        --skip-build)
            skip_build=1
            shift
            ;;
        --require-gatekeeper)
            require_gatekeeper=1
            shift
            ;;
        --verify-only)
            verify_only=1
            shift
            ;;
        --archive)
            [ "$#" -ge 2 ] || die "missing value for --archive"
            archive_arg="$2"
            shift 2
            ;;
        --checksum-file)
            [ "$#" -ge 2 ] || die "missing value for --checksum-file"
            checksum_arg="$2"
            shift 2
            ;;
        --metadata-out)
            [ "$#" -ge 2 ] || die "missing value for --metadata-out"
            metadata_out="$2"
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

host_target=$(detect_host_target)
[ -n "$target" ] || target="$host_target"
if [ "$target" != "$host_target" ]; then
    die "target '$target' does not match native host target '$host_target' (build and test natively on each macOS architecture)"
fi

workspace_version=$(read_workspace_version)
version=$(normalize_and_check_version "$workspace_version")

WORK_ROOT=$(mktemp -d "${TMPDIR:-/tmp}/aion-package.XXXXXX")
trap 'rm -rf "$WORK_ROOT"' EXIT HUP INT TERM

if [ "$verify_only" -eq 1 ]; then
    [ -n "$archive_arg" ] || die "--archive is required with --verify-only"
    [ -n "$checksum_arg" ] || die "--checksum-file is required with --verify-only"
    archive_abs=$(resolve_path "$archive_arg")
    checksum_abs=$(resolve_path "$checksum_arg")
    meta_abs=""
    if [ -n "$metadata_out" ]; then
        meta_abs=$(resolve_path "$metadata_out")
    fi
    rustc_ver="unknown"
    if command -v rustc >/dev/null 2>&1; then
        rustc_ver=$(rustc --version)
    fi
    verify_archive "$archive_abs" "$checksum_abs" "$version" "$target" "$meta_abs" "$rustc_ver"
    exit 0
fi

out_dir_abs=$(resolve_path "$out_dir")
archive_name="aion-${version}-${target}.tar.gz"
checksum_name="${archive_name}.sha256"
metadata_name="aion-${version}-${target}.metadata.txt"

built_bin="$REPO_ROOT/target/release/aion"
if [ "$skip_build" -eq 0 ]; then
    (cd "$REPO_ROOT" && cargo build --release --locked -p aion-cli --bin aion)
fi
[ -f "$built_bin" ] || die "release binary not found at $built_bin"

rustc_ver=$(rustc --version)

stage_dir="$WORK_ROOT/stage"
artifact_dir="$WORK_ROOT/artifact"
mkdir -p "$stage_dir" "$artifact_dir"

cp "$built_bin" "$stage_dir/aion"
chmod 0755 "$stage_dir/aion"

# Ensure native Intel/Apple Silicon outputs have at least a valid ad-hoc signature.
# Do not overwrite an existing valid signature (including Developer ID signatures).
if ! cs_precheck=$(codesign --verify --strict "$stage_dir/aion" 2>&1); then
    if printf '%s\n' "$cs_precheck" | grep -q 'code object is not signed at all'; then
        codesign --sign - "$stage_dir/aion"
    else
        die "pre-archive signature check failed: $(printf '%s' "$cs_precheck" | sanitize_one_line)"
    fi
fi

# Strip macOS metadata/xattrs and omit gzip timestamp for clean, reproducible archives.
COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -C "$stage_dir" -cf - aion | gzip -n > "$artifact_dir/$archive_name"
(cd "$artifact_dir" && shasum -a 256 "$archive_name" > "$checksum_name")

verify_archive \
    "$artifact_dir/$archive_name" \
    "$artifact_dir/$checksum_name" \
    "$version" \
    "$target" \
    "$artifact_dir/$metadata_name" \
    "$rustc_ver"

mkdir -p "$out_dir_abs"
mv "$artifact_dir/$archive_name" "$out_dir_abs/$archive_name"
mv "$artifact_dir/$checksum_name" "$out_dir_abs/$checksum_name"
mv "$artifact_dir/$metadata_name" "$out_dir_abs/$metadata_name"

printf 'packaged %s\n' "$out_dir_abs/$archive_name"
printf 'checksum %s\n' "$out_dir_abs/$checksum_name"
printf 'metadata %s\n' "$out_dir_abs/$metadata_name"

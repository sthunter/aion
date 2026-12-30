#!/bin/sh
set -eu

# Generate a version-pinned install.sh (GitHub Release asset) and a staged
# Homebrew tap formula (Formula/aion.rb) from T-69's SHA256SUMS contract.
#
# Never publishes a release, never modifies any tap repository, and never
# requires cross-repository credentials.

CALLER_PWD=$(pwd)
WORK_ROOT=""

cleanup() {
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
  sh scripts/generate-installers.sh --version <ver> --checksums <SHA256SUMS> [--out <dir>]

Options:
  --version <ver>     Release version (semver or single leading 'v', e.g. 0.1.0 or v0.1.0).
  --checksums <path>  Path to SHA256SUMS containing both macOS archive digests.
  --out <dir>         Output directory for install.sh and Formula/aion.rb (default: dist).
  -h, --help          Show this help.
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

validate_version() {
    raw="$1"
    [ -n "$raw" ] || die "version cannot be empty"
    case "$raw" in
        *[[:space:]]*) die "version '$raw' contains whitespace" ;;
    esac
    normalized="${raw#v}"
    printf '%s\n' "$normalized" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$' || \
        die "version '$raw' is not valid semver (expected X.Y.Z or vX.Y.Z)"
    printf '%s\n' "$normalized"
}

parse_checksums() {
    sums_file="$1"
    exp_arm="$2"
    exp_x86="$3"

    [ -f "$sums_file" ] && [ ! -L "$sums_file" ] || die "checksums file not found: $sums_file"

    # Reject CRLF line endings.
    if LC_ALL=C grep -q "$(printf '\r')" "$sums_file"; then
        die "checksums file must use LF line endings: $sums_file"
    fi

    line_count=0
    arm_count=0
    x86_count=0
    arm_sha=""
    x86_sha=""

    while IFS= read -r line || [ -n "$line" ]; do
        line_count=$((line_count + 1))
        printf '%s\n' "$line" | grep -Eq '^[0-9a-f]{64}  [A-Za-z0-9._-]+$' || \
            die "malformed checksum line $line_count in $sums_file"

        sha="${line%%  *}"
        name="${line#*  }"

        if [ "$name" = "$exp_arm" ]; then
            arm_count=$((arm_count + 1))
            arm_sha="$sha"
        elif [ "$name" = "$exp_x86" ]; then
            x86_count=$((x86_count + 1))
            x86_sha="$sha"
        else
            die "unexpected archive '$name' in $sums_file (expected '$exp_arm' and '$exp_x86')"
        fi
    done < "$sums_file"

    [ "$arm_count" -eq 1 ] || die "expected exactly 1 entry for $exp_arm in $sums_file (found $arm_count)"
    [ "$x86_count" -eq 1 ] || die "expected exactly 1 entry for $exp_x86 in $sums_file (found $x86_count)"
    [ "$line_count" -eq 2 ] || die "expected exactly 2 lines in $sums_file (found $line_count)"
    [ "$arm_sha" != "$x86_sha" ] || die "arm64 and x86_64 SHA-256 digests are identical ($arm_sha)"

    ARM64_SHA256="$arm_sha"
    X86_64_SHA256="$x86_sha"
}

write_install_sh() {
    out_file="$1"

    {
        cat <<EOF
#!/bin/sh
set -eu

# Aion v${VERSION} shell installer for macOS (Apple Silicon and Intel).
# Installs the verified CLI to ~/.local/bin/aion without sudo, Rust, or
# edits to shell startup files.

VERSION="${VERSION}"
RELEASE_TAG="v${VERSION}"
BASE_URL="${BASE_URL}"
ARM64_ARCHIVE="${ARM64_ARCHIVE}"
ARM64_URL="${ARM64_URL}"
ARM64_SHA256="${ARM64_SHA256}"
X86_64_ARCHIVE="${X86_64_ARCHIVE}"
X86_64_URL="${X86_64_URL}"
X86_64_SHA256="${X86_64_SHA256}"
EOF
        cat <<'EOF'

WORK_DIR=""
STAGED_BIN=""

cleanup() {
    if [ -n "$STAGED_BIN" ] && [ -e "$STAGED_BIN" ]; then
        rm -f "$STAGED_BIN"
    fi
    if [ -n "$WORK_DIR" ]; then
        rm -rf "$WORK_DIR"
    fi
}
trap cleanup EXIT
trap 'cleanup; exit 129' HUP
trap 'cleanup; exit 130' INT
trap 'cleanup; exit 143' TERM

die() {
    printf 'error: %s\n' "$1" >&2
    exit 1
}

usage() {
    cat <<USAGE
Install Aion ${VERSION} for designing sounds and making music with code.

Usage:
  sh install.sh

Installs the verified macOS binary for this Mac's CPU to:
  ~/.local/bin/aion

No sudo, no Rust toolchain, and no shell startup file edits are needed.
SuperCollider 3.14.1 (tested baseline) is installed separately for making music.
USAGE
}

require_cmd() {
    command -v "$1" >/dev/null 2>&1 || die "required command not found: $1"
}

format_stderr() {
    if [ -s "$1" ]; then
        tr '\r\n' '  ' < "$1" | sed 's/  */ /g; s/^ //; s/ $//'
    fi
}

strip_trailing_slashes() {
    sts_path="$1"
    while [ "$sts_path" != "/" ] && [ "${sts_path%/}" != "$sts_path" ]; do
        sts_path="${sts_path%/}"
    done
    printf '%s\n' "$sts_path"
}

canonical_dir() {
    cd_path=$(strip_trailing_slashes "$1")
    if [ -d "$cd_path" ]; then
        if cd_real=$(CDPATH= cd -- "$cd_path" 2>/dev/null && pwd -P); then
            printf '%s\n' "$cd_real"
            return 0
        fi
    fi
    printf '%s\n' "$cd_path"
}

resolve_symlink() {
    rs_path="$1"
    rs_hops=0
    while [ -L "$rs_path" ] && [ "$rs_hops" -lt 16 ]; do
        rs_target=$(readlink "$rs_path" 2>/dev/null) || break
        case "$rs_target" in
            /*) rs_path="$rs_target" ;;
            *)
                rs_dir=$(dirname -- "$rs_path")
                rs_path="$rs_dir/$rs_target"
                ;;
        esac
        rs_hops=$((rs_hops + 1))
    done
    printf '%s\n' "$rs_path"
}

classify_existing_binary() {
    ceb_path="$1"
    ceb_resolved=$(resolve_symlink "$ceb_path")
    ceb_cargo_home="${CARGO_HOME:-$HOME/.cargo}"
    ceb_cargo_bin=$(strip_trailing_slashes "$ceb_cargo_home")/bin

    case "$ceb_path" in
        "${ceb_cargo_bin}/aion")
            printf '%s\n' "Cargo"
            return 0
            ;;
    esac

    case "$ceb_resolved" in
        */.cargo/bin/aion|"${ceb_cargo_bin}/aion")
            printf '%s\n' "Cargo"
            return 0
            ;;
        /opt/homebrew/*|*/Cellar/aion/*|*/opt/aion/*)
            printf '%s\n' "Homebrew"
            return 0
            ;;
    esac

    case "$ceb_path" in
        /opt/homebrew/*)
            printf '%s\n' "Homebrew"
            return 0
            ;;
    esac

    printf '%s\n' "existing"
}

inspect_path_status() {
    ips_install_dir="$1"
    ips_install_canon=$(canonical_dir "$ips_install_dir")
    ips_in_path=0
    ips_shadow_path=""
    ips_shadow_kind=""

    ips_remaining="${PATH:-}:"
    while [ -n "$ips_remaining" ]; do
        ips_entry="${ips_remaining%%:*}"
        if [ "$ips_remaining" = "$ips_entry" ]; then
            ips_remaining=""
        else
            ips_remaining="${ips_remaining#*:}"
        fi

        [ -n "$ips_entry" ] || continue
        ips_entry_clean=$(strip_trailing_slashes "$ips_entry")
        ips_entry_canon=$(canonical_dir "$ips_entry_clean")

        if [ "$ips_entry_canon" = "$ips_install_canon" ]; then
            ips_in_path=1
            break
        fi

        ips_candidate="$ips_entry_clean/aion"
        if [ -z "$ips_shadow_path" ] && [ -x "$ips_candidate" ] && [ ! -d "$ips_candidate" ]; then
            ips_shadow_path="$ips_candidate"
            ips_shadow_kind=$(classify_existing_binary "$ips_candidate")
        fi
    done

    if [ -n "$ips_shadow_path" ]; then
        printf '\n'
        case "$ips_shadow_kind" in
            Cargo)
                printf 'Note: An existing Cargo install appears earlier on your PATH:\n'
                printf '  %s\n' "$ips_shadow_path"
                printf 'Running `aion` will use that copy instead of %s/aion.\n' "$ips_install_dir"
                printf 'To use this release by default, put %s earlier on PATH or remove the Cargo install (`cargo uninstall aion-cli`).\n' "$ips_install_dir"
                ;;
            Homebrew)
                printf 'Note: An existing Homebrew install appears earlier on your PATH:\n'
                printf '  %s\n' "$ips_shadow_path"
                printf 'Running `aion` will use that copy instead of %s/aion.\n' "$ips_install_dir"
                printf 'To use this release by default, put %s earlier on PATH or remove the Homebrew install (`brew uninstall aion`).\n' "$ips_install_dir"
                ;;
            *)
                printf 'Note: Another `aion` binary appears earlier on your PATH:\n'
                printf '  %s\n' "$ips_shadow_path"
                printf 'Running `aion` will use that copy instead of %s/aion.\n' "$ips_install_dir"
                printf 'To use this release by default, put %s earlier on PATH or remove %s.\n' "$ips_install_dir" "$ips_shadow_path"
                ;;
        esac
    fi

    if [ "$ips_in_path" -eq 0 ]; then
        printf '\n'
        printf 'PATH setup:\n'
        printf '  %s is not currently on your PATH.\n' "$ips_install_dir"
        printf '  To run `aion` by name, add this line to your shell startup file (for example ~/.zshrc):\n'
        printf '    export PATH="$HOME/.local/bin:$PATH"\n'
        printf '  This installer does not edit shell startup files.\n'
    fi
}

main() {
    if [ "$#" -gt 0 ]; then
        case "$1" in
            -h|--help)
                if [ "$#" -eq 1 ]; then
                    usage
                    exit 0
                fi
                die "unexpected option after $1: $2"
                ;;
            *)
                die "unsupported option: $1 (this installer is pinned to Aion ${VERSION})"
                ;;
        esac
    fi

    [ -n "${HOME:-}" ] || die "HOME is not set"
    case "$HOME" in
        /*) ;;
        *) die "HOME must be an absolute path (got '$HOME')" ;;
    esac

    require_cmd uname
    require_cmd curl
    require_cmd shasum
    require_cmd tar
    require_cmd mktemp
    require_cmd awk
    require_cmd sed
    require_cmd wc
    require_cmd tr
    require_cmd cp
    require_cmd chmod
    require_cmd mv
    require_cmd mkdir
    require_cmd rm
    require_cmd dirname

    os=$(uname -s)
    [ "$os" = "Darwin" ] || die "Aion currently supports macOS only (detected OS: $os)"

    arch=$(uname -m)
    case "$arch" in
        arm64)
            archive_name="$ARM64_ARCHIVE"
            archive_url="$ARM64_URL"
            expected_sha256="$ARM64_SHA256"
            ;;
        x86_64)
            archive_name="$X86_64_ARCHIVE"
            archive_url="$X86_64_URL"
            expected_sha256="$X86_64_SHA256"
            ;;
        *)
            die "unsupported macOS architecture: $arch (expected arm64 or x86_64)"
            ;;
    esac

    install_dir="$(strip_trailing_slashes "$HOME")/.local/bin"
    target_bin="$install_dir/aion"
    if [ -d "$target_bin" ]; then
        die "destination path is a directory, not a file: $target_bin"
    fi

    WORK_DIR=$(mktemp -d "${TMPDIR:-/tmp}/aion-install.XXXXXX")
    archive_path="$WORK_DIR/$archive_name"
    extract_dir="$WORK_DIR/extract"
    ver_err="$WORK_DIR/version.stderr"

    printf 'Downloading Aion %s (%s)...\n' "$VERSION" "$arch"
    if ! curl --fail --silent --show-error --location \
        --proto '=https' --tlsv1.2 \
        --output "$archive_path" \
        "$archive_url"; then
        die "failed to download $archive_url"
    fi

    if [ ! -f "$archive_path" ] || [ ! -s "$archive_path" ]; then
        die "downloaded archive is missing or empty: $archive_name"
    fi

    # Verify SHA-256 before inspecting or extracting the archive.
    actual_sha256=$(shasum -a 256 "$archive_path" | awk '{ print $1 }')
    case "$actual_sha256" in
        [0-9a-f]*)
            if [ "${#actual_sha256}" -ne 64 ]; then
                die "could not compute a valid SHA-256 digest for $archive_name"
            fi
            ;;
        *)
            die "could not compute a valid SHA-256 digest for $archive_name"
            ;;
    esac

    if [ "$actual_sha256" != "$expected_sha256" ]; then
        printf 'error: SHA-256 mismatch for %s\n' "$archive_name" >&2
        printf '  expected: %s\n' "$expected_sha256" >&2
        printf '  actual:   %s\n' "$actual_sha256" >&2
        exit 1
    fi

    # Verify the archive contains strictly one regular executable file named 'aion'.
    entries=$(tar -tzf "$archive_path") || die "failed to read archive contents"
    [ "$entries" = "aion" ] || die "archive must contain only top-level 'aion'"

    tar_list=$(tar -tvzf "$archive_path") || die "failed to inspect archive metadata"
    tar_lines=$(printf '%s\n' "$tar_list" | wc -l | tr -d '[:space:]')
    [ "$tar_lines" -eq 1 ] || die "archive must contain exactly one entry"

    tar_mode=$(printf '%s\n' "$tar_list" | awk 'NR == 1 { print $1 }')
    case "$tar_mode" in
        -*x*x*x*) ;;
        -*) die "archived 'aion' is not executable (mode: $tar_mode)" ;;
        *) die "archived 'aion' is not a regular file (mode: $tar_mode)" ;;
    esac

    mkdir -p "$extract_dir"
    tar -xzf "$archive_path" -C "$extract_dir" || die "failed to extract $archive_name"

    extracted_bin="$extract_dir/aion"
    [ -f "$extracted_bin" ] && [ ! -L "$extracted_bin" ] || \
        die "extracted 'aion' is missing or not a regular file"
    [ -x "$extracted_bin" ] || die "extracted 'aion' is not executable"

    # Test the extracted binary before creating ~/.local/bin or touching any prior install.
    if ! extracted_ver=$("$extracted_bin" --version </dev/null 2>"$ver_err"); then
        ver_diag=$(format_stderr "$ver_err")
        if [ -n "$ver_diag" ]; then
            die "extracted binary failed to run '--version': $ver_diag"
        fi
        die "extracted binary failed to run '--version'"
    fi
    expected_ver_out="aion $VERSION"
    [ "$extracted_ver" = "$expected_ver_out" ] || \
        die "unexpected version output from downloaded binary: got '$extracted_ver', expected '$expected_ver_out'"

    # Read any existing version before replacing (never fails if old binary is broken).
    previous_ver=""
    if [ -x "$target_bin" ] && [ ! -d "$target_bin" ]; then
        previous_ver=$("$target_bin" --version </dev/null 2>/dev/null || true)
    fi

    # Stage onto the same filesystem as ~/.local/bin, test the staged inode, then rename atomically.
    mkdir -p "$install_dir"
    STAGED_BIN=$(mktemp "$install_dir/.aion.XXXXXX")
    cp "$extracted_bin" "$STAGED_BIN" || die "failed to stage binary in $install_dir"
    chmod 0755 "$STAGED_BIN" || die "failed to mark staged binary executable"

    if ! staged_ver=$("$STAGED_BIN" --version </dev/null 2>"$ver_err"); then
        ver_diag=$(format_stderr "$ver_err")
        if [ -n "$ver_diag" ]; then
            die "staged binary failed to run '--version' from $install_dir: $ver_diag"
        fi
        die "staged binary failed to run '--version' from $install_dir"
    fi
    [ "$staged_ver" = "$expected_ver_out" ] || \
        die "unexpected version output from staged binary: got '$staged_ver', expected '$expected_ver_out'"

    mv -f "$STAGED_BIN" "$target_bin" || die "failed to replace $target_bin atomically"
    STAGED_BIN=""

    if [ -n "$previous_ver" ] && [ "$previous_ver" != "$expected_ver_out" ]; then
        printf 'Updated %s -> %s at %s\n' "$previous_ver" "$staged_ver" "$target_bin"
    else
        printf 'Installed %s at %s\n' "$staged_ver" "$target_bin"
    fi

    inspect_path_status "$install_dir"

    cat <<'NOTICE'

Prerequisite for making music:
  SuperCollider 3.14.1 is the tested baseline and is installed separately:
    brew install --cask supercollider
  Aion finds SuperCollider in aion.json (sc_path), AION_SC_DIR, PATH,
  or /Applications/SuperCollider.app.

Quick start:
  aion --version
  aion init my-sounds
NOTICE
}

main "$@"
EOF
    } > "$out_file"
}

write_formula() {
    out_file="$1"

    cat > "$out_file" <<EOF
class Aion < Formula
  desc "Design sounds and make music with code"
  homepage "https://github.com/sthunter/aion"
  version "${VERSION}"
  depends_on :macos

  on_macos do
    on_arm do
      url "${ARM64_URL}"
      sha256 "${ARM64_SHA256}"
    end

    on_intel do
      url "${X86_64_URL}"
      sha256 "${X86_64_SHA256}"
    end
  end

  def install
    bin.install "aion"
  end

  def caveats
    <<~EOS
      SuperCollider 3.14.1 is the tested baseline for making music and is installed separately:
        brew install --cask supercollider

      Aion finds SuperCollider in aion.json (sc_path), AION_SC_DIR, PATH,
      or /Applications/SuperCollider.app.
    EOS
  end

  test do
    assert_equal "aion #{version}", shell_output("#{bin}/aion --version").strip
  end
end
EOF
}

version_arg=""
checksums_arg=""
out_dir="dist"

while [ "$#" -gt 0 ]; do
    case "$1" in
        --version)
            [ "$#" -ge 2 ] || die "missing value for --version"
            version_arg="$2"
            shift 2
            ;;
        --checksums)
            [ "$#" -ge 2 ] || die "missing value for --checksums"
            checksums_arg="$2"
            shift 2
            ;;
        --out)
            [ "$#" -ge 2 ] || die "missing value for --out"
            out_dir="$2"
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

[ -n "$version_arg" ] || die "--version is required"
[ -n "$checksums_arg" ] || die "--checksums is required"

VERSION=$(validate_version "$version_arg")
checksums_abs=$(resolve_path "$checksums_arg")
out_dir_abs=$(resolve_path "$out_dir")

ARM64_ARCHIVE="aion-${VERSION}-aarch64-apple-darwin.tar.gz"
X86_64_ARCHIVE="aion-${VERSION}-x86_64-apple-darwin.tar.gz"
BASE_URL="https://github.com/sthunter/aion/releases/download/v${VERSION}"
ARM64_URL="${BASE_URL}/${ARM64_ARCHIVE}"
X86_64_URL="${BASE_URL}/${X86_64_ARCHIVE}"

parse_checksums "$checksums_abs" "$ARM64_ARCHIVE" "$X86_64_ARCHIVE"

WORK_ROOT=$(mktemp -d "${TMPDIR:-/tmp}/aion-gen-installers.XXXXXX")
mkdir -p "$WORK_ROOT/Formula"

write_install_sh "$WORK_ROOT/install.sh"
write_formula "$WORK_ROOT/Formula/aion.rb"

chmod 0755 "$WORK_ROOT/install.sh"
chmod 0644 "$WORK_ROOT/Formula/aion.rb"

sh -n "$WORK_ROOT/install.sh" || die "generated install.sh failed syntax check"
if command -v ruby >/dev/null 2>&1; then
    ruby -c "$WORK_ROOT/Formula/aion.rb" >/dev/null || die "generated Formula/aion.rb failed Ruby syntax check"
fi

mkdir -p "$out_dir_abs/Formula"
mv -f "$WORK_ROOT/install.sh" "$out_dir_abs/install.sh"
mv -f "$WORK_ROOT/Formula/aion.rb" "$out_dir_abs/Formula/aion.rb"

printf 'version=%s\n' "$VERSION"
printf 'install_sh=%s/install.sh\n' "$out_dir_abs"
printf 'formula=%s/Formula/aion.rb\n' "$out_dir_abs"
printf 'arm64_url=%s\n' "$ARM64_URL"
printf 'arm64_sha256=%s\n' "$ARM64_SHA256"
printf 'x86_64_url=%s\n' "$X86_64_URL"
printf 'x86_64_sha256=%s\n' "$X86_64_SHA256"

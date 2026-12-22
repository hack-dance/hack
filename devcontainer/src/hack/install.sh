#!/bin/sh
set -eu

REPO="hack-dance/hack"
GITHUB_API_RELEASES="https://api.github.com/repos/${REPO}/releases"
GITHUB_RELEASES_ATOM="https://github.com/${REPO}/releases.atom"
GITHUB_RELEASES_LATEST="https://github.com/${REPO}/releases/latest"
GITHUB_DOWNLOAD_BASE="https://github.com/${REPO}/releases/download"

fail() {
  printf 'hack devcontainer feature: %s\n' "$*" >&2
  exit 1
}

validate_sha256() {
  case "$1" in
    *[!0-9a-f]*|'') return 1 ;;
  esac
  [ "${#1}" -eq 64 ]
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    out=$(sha256sum "$1") || return 1
    printf '%s' "${out%% *}"
  elif command -v shasum >/dev/null 2>&1; then
    out=$(shasum -a 256 "$1") || return 1
    printf '%s' "${out%% *}"
  else
    fail "Required tool unavailable: sha256sum (or shasum)."
  fi
}

extract_checksum() {
  sums_file=$1
  asset_name=$2
  found=""
  while read -r sum name extra || [ -n "${sum:-}" ]; do
    # Standard sha256sum format: "<64-hex>  <filename>" (or "*<filename>" binary mode)
    [ -n "${sum:-}" ] || continue
    [ -z "${extra:-}" ] || continue
    name=${name#\*}
    if [ "$name" = "$asset_name" ]; then
      found="$sum"
      break
    fi
  done < "$sums_file"
  [ -n "$found" ] || return 1
  validate_sha256 "$found" || return 1
  printf '%s' "$found"
}

curl_https() {
  curl --proto '=https' --proto-redir '=https' --tlsv1.2 \
    --connect-timeout 15 --max-time 180 \
    --retry 3 --retry-delay 2 \
    -fsSL "$@"
}

curl_github_api() {
  url=$1
  token="${GITHUB_TOKEN:-${GH_TOKEN:-}}"
  if [ -n "$token" ]; then
    curl_https \
      -H "Accept: application/vnd.github+json" \
      -H "Authorization: Bearer ${token}" \
      "$url"
  else
    curl_https \
      -H "Accept: application/vnd.github+json" \
      "$url"
  fi
}

# Parse GitHub Releases JSON (array or single release object) without jq/python.
# Selects the first release matching the requested mode:
#   mode=latest      -> first non-draft, non-prerelease tag_name matching ^v[0-9]+\.[0-9]+\.[0-9]+$
#   mode=next        -> first non-draft prerelease tag_name matching ^v[0-9]+\.[0-9]+\.[0-9]+-next\.[1-9][0-9]*$
#   mode=prefix:<p>  -> first non-draft, non-prerelease tag_name matching ^v<p>\.
resolve_tag_from_releases_json() {
  mode=$1
  awk -v mode="$mode" '
    function flush_release() {
      if (tag == "" || draft == "true") {
        return
      }
      if (mode == "next") {
        if (prerelease == "true" && tag ~ /^v[0-9]+\.[0-9]+\.[0-9]+-next\.[1-9][0-9]*$/) {
          print tag
          found = 1
        }
      } else if (mode == "latest") {
        if (prerelease != "true" && tag ~ /^v[0-9]+\.[0-9]+\.[0-9]+$/) {
          print tag
          found = 1
        }
      } else if (substr(mode, 1, 7) == "prefix:") {
        prefix = substr(mode, 8)
        escaped = prefix
        gsub(/\./, "\\.", escaped)
        if (prerelease != "true" && tag ~ ("^v" escaped "\\.[0-9]+(\\.[0-9]+)?$")) {
          print tag
          found = 1
        }
      }
    }
    BEGIN {
      tag = ""
      draft = ""
      prerelease = ""
      found = 0
    }
    {
      line = $0
      while (match(line, /"(tag_name|draft|prerelease)"[[:space:]]*:[[:space:]]*("[^"]*"|true|false)/)) {
        token = substr(line, RSTART, RLENGTH)
        line = substr(line, RSTART + RLENGTH)
        if (token ~ /^"tag_name"/) {
          flush_release()
          if (found) {
            exit 0
          }
          val = token
          sub(/^"tag_name"[[:space:]]*:[[:space:]]*"/, "", val)
          sub(/"$/, "", val)
          tag = val
          draft = ""
          prerelease = ""
        } else if (token ~ /^"draft"/) {
          draft = (token ~ /true$/) ? "true" : "false"
        } else if (token ~ /^"prerelease"/) {
          prerelease = (token ~ /true$/) ? "true" : "false"
        }
      }
    }
    END {
      if (!found) {
        flush_release()
      }
    }
  '
}

# Parse GitHub public releases.atom feed (no REST API rate limit, published
# non-draft releases only) and select the first matching tag.
resolve_tag_from_releases_atom() {
  mode=$1
  awk -v mode="$mode" -v url_prefix="https://github.com/${REPO}/releases/tag/" '
    {
      line = $0
      while ((pos = index(line, url_prefix)) > 0) {
        rest = substr(line, pos + length(url_prefix))
        if (match(rest, /^[^"<[:space:]&]+/)) {
          tag = substr(rest, 1, RLENGTH)
          line = substr(rest, RLENGTH + 1)
          if (mode == "next") {
            if (tag ~ /^v[0-9]+\.[0-9]+\.[0-9]+-next\.[1-9][0-9]*$/) {
              print tag
              exit 0
            }
          } else if (mode == "latest") {
            if (tag ~ /^v[0-9]+\.[0-9]+\.[0-9]+$/) {
              print tag
              exit 0
            }
          } else if (substr(mode, 1, 7) == "prefix:") {
            prefix = substr(mode, 8)
            escaped = prefix
            gsub(/\./, "\\.", escaped)
            if (tag ~ ("^v" escaped "\\.[0-9]+(\\.[0-9]+)?$")) {
              print tag
              exit 0
            }
          }
        } else {
          break
        }
      }
    }
  '
}

extract_tag_from_release_url() {
  url=$1
  prefix="https://github.com/${REPO}/releases/tag/"
  case "$url" in
    "${prefix}"*)
      tag=${url#"$prefix"}
      tag=${tag%%\?*}
      tag=${tag%%#*}
      if printf '%s' "$tag" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$'; then
        printf '%s\n' "$tag"
        return 0
      fi
      ;;
  esac
  return 1
}

# Classify requested version option into "<kind> <value>":
#   next-latest
#   next-tag vX.Y.Z-next.N
#   stable-latest
#   stable-prefix X or X.Y
#   stable-tag vX.Y.Z
classify_version_spec() {
  raw=$(printf '%s' "${1:-next}" | tr -d '[:space:]')
  case "$raw" in
    ""|next)
      printf 'next-latest\n'
      return 0
      ;;
    latest)
      printf 'stable-latest\n'
      return 0
      ;;
  esac

  trimmed=${raw#v}
  if printf '%s' "$trimmed" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+-next\.[1-9][0-9]*$'; then
    printf 'next-tag v%s\n' "$trimmed"
    return 0
  fi
  if printf '%s' "$trimmed" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$'; then
    printf 'stable-tag v%s\n' "$trimmed"
    return 0
  fi
  if printf '%s' "$trimmed" | grep -Eq '^[0-9]+(\.x)?$'; then
    prefix=${trimmed%.x}
    printf 'stable-prefix %s\n' "$prefix"
    return 0
  fi
  if printf '%s' "$trimmed" | grep -Eq '^[0-9]+\.[0-9]+(\.x)?$'; then
    prefix=${trimmed%.x}
    printf 'stable-prefix %s\n' "$prefix"
    return 0
  fi
  return 1
}

detect_linux_arch() {
  os=$(uname -s)
  if [ "$os" != "Linux" ]; then
    fail "Unsupported OS: ${os}. This Dev Container Feature supports Linux only."
  fi

  if [ -e /etc/alpine-release ] || (command -v ldd >/dev/null 2>&1 && ldd --version 2>&1 | grep -qi musl); then
    fail "Unsupported C library (musl/Alpine). Hack Linux releases require glibc (Debian, Ubuntu, Fedora, etc.)."
  fi

  arch=$(uname -m)
  case "$arch" in
    x86_64|amd64) printf 'x86_64\n' ;;
    aarch64|arm64) printf 'arm64\n' ;;
    *) fail "Unsupported architecture: ${arch}. Supported Linux architectures: x86_64, arm64." ;;
  esac
}

ensure_prerequisites() {
  missing=""
  for cmd in curl tar bash gzip; do
    if ! command -v "$cmd" >/dev/null 2>&1; then
      missing="${missing} ${cmd}"
    fi
  done
  if ! command -v sha256sum >/dev/null 2>&1 && ! command -v shasum >/dev/null 2>&1; then
    missing="${missing} coreutils"
  fi
  if [ ! -f /etc/ssl/certs/ca-certificates.crt ] && [ ! -f /etc/pki/tls/certs/ca-bundle.crt ]; then
    missing="${missing} ca-certificates"
  fi

  if [ -z "$missing" ]; then
    return 0
  fi

  if [ "$(id -u)" -ne 0 ]; then
    fail "Missing required tools (${missing# }) and not running as root."
  fi

  if command -v apt-get >/dev/null 2>&1; then
    export DEBIAN_FRONTEND=noninteractive
    apt-get update
    # shellcheck disable=SC2086
    apt-get install -y --no-install-recommends ca-certificates curl tar bash gzip coreutils
    rm -rf /var/lib/apt/lists/*
  elif command -v dnf >/dev/null 2>&1; then
    dnf install -y ca-certificates curl tar bash gzip coreutils
    dnf clean all
  elif command -v yum >/dev/null 2>&1; then
    yum install -y ca-certificates curl tar bash gzip coreutils
    yum clean all
  else
    fail "Missing required tools (${missing# }) and no supported package manager (apt-get, dnf, yum) found."
  fi
}

verify_bundle_checksums() {
  bundle_dir=$1
  sums_file="${bundle_dir}/SHA256SUMS"
  [ -f "$sums_file" ] && [ ! -L "$sums_file" ] || fail "Prerelease bundle is missing inner SHA256SUMS."

  seen_cli=0
  seen_launcher=0
  verified_names=""
  while read -r sum name extra || [ -n "${sum:-}" ]; do
    [ -n "${sum:-}" ] || continue
    [ -z "${extra:-}" ] || fail "Malformed line in bundle SHA256SUMS."
    name=${name#\*}
    validate_sha256 "$sum" || fail "Invalid SHA-256 entry in bundle SHA256SUMS."
    case "$name" in
      ""|*/*|.|..|-*) fail "Unsafe path in bundle SHA256SUMS: ${name}" ;;
    esac
    [ -f "${bundle_dir}/${name}" ] && [ ! -L "${bundle_dir}/${name}" ] ||
      fail "Missing regular file listed in bundle SHA256SUMS: ${name}"
    actual=$(sha256_of "${bundle_dir}/${name}")
    if [ "$actual" != "$sum" ]; then
      fail "Inner bundle checksum mismatch for ${name}: expected ${sum}, got ${actual}."
    fi
    verified_names="${verified_names}${name}
"
    if [ "$name" = "hack-cli" ]; then
      seen_cli=1
    elif [ "$name" = "hack-v5" ]; then
      seen_launcher=1
    fi
  done < "$sums_file"

  if [ "$seen_cli" -ne 1 ] || [ "$seen_launcher" -ne 1 ]; then
    fail "Prerelease bundle SHA256SUMS did not verify hack-cli and hack-v5."
  fi

  for entry in "$bundle_dir"/* "$bundle_dir"/.[!.]* "$bundle_dir"/..?*; do
    [ -e "$entry" ] || [ -L "$entry" ] || continue
    base=${entry##*/}
    if [ "$base" = "SHA256SUMS" ]; then
      continue
    fi
    case "
${verified_names}" in
      *"
${base}
"*) ;;
      *) fail "Unlisted file in prerelease bundle: ${base}" ;;
    esac
  done
}

write_launcher_wrapper() {
  wrapper_path=$1
  launcher_target=$2
  cat > "$wrapper_path" <<EOF
#!/bin/sh
set -eu
exec '${launcher_target}' "\$@"
EOF
  chmod 0755 "$wrapper_path"
}

install_prerelease() {
  tag=$1
  arch=$2
  scratch=$3
  install_bin=$4
  install_lib=$5

  version=${tag#v}
  archive="hack-${version}-linux-${arch}-compose.tar.gz"
  sums_url="${GITHUB_DOWNLOAD_BASE}/${tag}/SHA256SUMS-linux"
  archive_url="${GITHUB_DOWNLOAD_BASE}/${tag}/${archive}"

  printf 'Downloading %s Linux checksums for %s...\n' "$REPO" "$tag"
  curl_https "$sums_url" -o "$scratch/SHA256SUMS-linux" ||
    fail "Failed to download SHA256SUMS-linux for ${tag}."
  expected_sha=$(extract_checksum "$scratch/SHA256SUMS-linux" "$archive") ||
    fail "SHA256SUMS-linux for ${tag} does not contain a valid SHA-256 for ${archive}."

  printf 'Downloading %s...\n' "$archive"
  curl_https "$archive_url" -o "$scratch/$archive" ||
    fail "Failed to download ${archive} for ${tag}."
  actual_sha=$(sha256_of "$scratch/$archive")
  if [ "$actual_sha" != "$expected_sha" ]; then
    fail "Checksum mismatch for ${archive} (${tag}): expected ${expected_sha}, got ${actual_sha}."
  fi

  mkdir -p "$scratch/bundle"
  tar --no-same-owner -xzf "$scratch/$archive" -C "$scratch/bundle"
  verify_bundle_checksums "$scratch/bundle"

  # Install the relocatable Compose-only v5 bundle system-wide instead of using
  # the host channel manager (whose receipt pins host uid/device/inode, which
  # changes across container overlayfs mounts and non-root container users).
  rm -rf "$install_lib"
  mkdir -p "$install_lib" "$install_bin"
  cp -R "$scratch/bundle/." "$install_lib/"
  chmod 0755 "$install_lib"
  for exec_name in hack-cli hack-cli-compat hack-v5 hack-lifecycle-supervisor hack-config-compiler; do
    if [ -f "${install_lib}/${exec_name}" ]; then
      chmod 0755 "${install_lib}/${exec_name}"
    fi
  done
  for data_name in prerelease.json README.md SHA256SUMS hack.project.schema.json hack.local.schema.json; do
    if [ -f "${install_lib}/${data_name}" ]; then
      chmod 0644 "${install_lib}/${data_name}"
    fi
  done

  write_launcher_wrapper "${install_bin}/hack" "${install_lib}/hack-v5"
  write_launcher_wrapper "${install_bin}/hack-v5" "${install_lib}/hack-v5"
  for companion in hack-lifecycle-supervisor hack-config-compiler; do
    if [ -x "${install_lib}/${companion}" ]; then
      ln -sf "${install_lib}/${companion}" "${install_bin}/${companion}"
    fi
  done

  "${install_bin}/hack" --version
}

install_stable() {
  tag=$1
  arch=$2
  scratch=$3
  install_bin=$4
  install_assets=$5

  version=${tag#v}
  tarball="hack-${version}-linux-${arch}.tar.gz"
  sums_asset="hack-${version}-SHA256SUMS"
  sums_url="${GITHUB_DOWNLOAD_BASE}/${tag}/${sums_asset}"
  installer_url="${GITHUB_DOWNLOAD_BASE}/${tag}/hack-install.sh"

  printf 'Downloading %s checksums for %s...\n' "$REPO" "$tag"
  curl_https "$sums_url" -o "$scratch/$sums_asset" ||
    fail "Release ${tag} does not publish ${sums_asset}. Checksum-verified stable releases start at v5.0.0; set option \"version\": \"next\" for v5 prereleases."

  expected_sha=$(extract_checksum "$scratch/$sums_asset" "$tarball") ||
    fail "${sums_asset} for ${tag} does not list a valid SHA-256 for ${tarball}."

  curl_https "$installer_url" -o "$scratch/hack-install.sh" ||
    fail "Failed to download hack-install.sh for ${tag}."

  if ! grep -Fq "HACK_INSTALL_SHA256" "$scratch/hack-install.sh"; then
    fail "hack-install.sh from ${tag} does not support HACK_INSTALL_SHA256 verification. Refusing unverified install."
  fi

  mkdir -p "$install_bin" "$install_assets" "$scratch/home"
  # Keep install_bin on PATH so hack-install.sh skips shell rc edits, leave
  # HACK_INSTALL_NONINTERACTIVE unset (setting it auto-answers 'y' to
  # 'hack global install'), and pipe 'n' to decline global install during build.
  printf 'n\n' | \
    HOME="$scratch/home" \
    PATH="${install_bin}:${PATH}" \
    HACK_INSTALL_TAG="$tag" \
    HACK_INSTALL_SHA256="$expected_sha" \
    HACK_NO_INTERACTIVE=1 \
    HACK_DAEMON_AUTOSTART_DISABLE=1 \
    HACK_INSTALL_BIN="$install_bin" \
    HACK_INSTALL_ASSETS="$install_assets" \
    bash "$scratch/hack-install.sh"

  for bin_name in hack hack-lifecycle-supervisor hack-config-compiler; do
    if [ -f "${install_bin}/${bin_name}" ]; then
      chmod 0755 "${install_bin}/${bin_name}"
    fi
  done

  "${install_bin}/hack" --version
}

main() {
  arch=$(detect_linux_arch)
  ensure_prerequisites

  requested_version="${VERSION:-next}"
  spec=$(classify_version_spec "$requested_version") ||
    fail "Invalid version option \"${requested_version}\". Expected 'next', 'latest', '5.x', '5.0', '5.0.0', or '5.0.0-next.N'."

  set -- $spec
  kind=$1
  arg=${2:-}

  scratch=$(mktemp -d "${TMPDIR:-/tmp}/hack-devcontainer-feature.XXXXXX")
  cleanup() {
    rm -rf "$scratch"
  }
  trap cleanup EXIT INT TERM

  install_bin="/usr/local/bin"
  install_lib="/usr/local/lib/hack"
  install_assets="/usr/local/share/hack/assets"

  case "$kind" in
    next-latest)
      tag=""
      if [ -n "${GITHUB_TOKEN:-${GH_TOKEN:-}}" ]; then
        if releases_json=$(curl_github_api "${GITHUB_API_RELEASES}?per_page=50" 2>/dev/null); then
          tag=$(printf '%s\n' "$releases_json" | resolve_tag_from_releases_json "next")
        fi
      fi
      if [ -z "$tag" ]; then
        if atom_xml=$(curl_https "$GITHUB_RELEASES_ATOM" 2>/dev/null); then
          tag=$(printf '%s\n' "$atom_xml" | resolve_tag_from_releases_atom "next")
        fi
      fi
      if [ -z "$tag" ]; then
        releases_json=$(curl_github_api "${GITHUB_API_RELEASES}?per_page=50") ||
          fail "Failed to query GitHub releases for 'next'."
        tag=$(printf '%s\n' "$releases_json" | resolve_tag_from_releases_json "next")
      fi
      [ -n "$tag" ] || fail "No published v5 prerelease tag found."
      install_prerelease "$tag" "$arch" "$scratch" "$install_bin" "$install_lib"
      ;;
    next-tag)
      install_prerelease "$arg" "$arch" "$scratch" "$install_bin" "$install_lib"
      ;;
    stable-latest)
      tag=""
      if effective_url=$(curl_https -o /dev/null -w '%{url_effective}' "$GITHUB_RELEASES_LATEST" 2>/dev/null); then
        tag=$(extract_tag_from_release_url "$effective_url" || true)
      fi
      if [ -z "$tag" ]; then
        latest_json=$(curl_github_api "${GITHUB_API_RELEASES}/latest") ||
          fail "Failed to query latest GitHub release."
        tag=$(printf '%s\n' "$latest_json" | resolve_tag_from_releases_json "latest")
      fi
      [ -n "$tag" ] || fail "Could not resolve latest stable release tag."
      install_stable "$tag" "$arch" "$scratch" "$install_bin" "$install_assets"
      ;;
    stable-prefix)
      tag=""
      if releases_json=$(curl_github_api "${GITHUB_API_RELEASES}?per_page=100" 2>/dev/null); then
        tag=$(printf '%s\n' "$releases_json" | resolve_tag_from_releases_json "prefix:${arg}")
      elif atom_xml=$(curl_https "$GITHUB_RELEASES_ATOM" 2>/dev/null); then
        tag=$(printf '%s\n' "$atom_xml" | resolve_tag_from_releases_atom "prefix:${arg}")
      else
        fail "Failed to query GitHub releases for ${requested_version}."
      fi
      if [ -z "$tag" ]; then
        if effective_url=$(curl_https -o /dev/null -w '%{url_effective}' "$GITHUB_RELEASES_LATEST" 2>/dev/null); then
          latest_tag=$(extract_tag_from_release_url "$effective_url" || true)
          if [ -n "$latest_tag" ]; then
            tag=$(printf '<link href="https://github.com/%s/releases/tag/%s"/>\n' "$REPO" "$latest_tag" | resolve_tag_from_releases_atom "prefix:${arg}")
          fi
        fi
      fi
      [ -n "$tag" ] || fail "No published stable release matching ${requested_version} found (if v5.0.0 has not shipped yet, use version \"next\")."
      install_stable "$tag" "$arch" "$scratch" "$install_bin" "$install_assets"
      ;;
    stable-tag)
      install_stable "$arg" "$arch" "$scratch" "$install_bin" "$install_assets"
      ;;
    *)
      fail "Unexpected version kind: ${kind}"
      ;;
  esac
}

if [ "${HACK_FEATURE_SOURCE_ONLY:-0}" != "1" ]; then
  main "$@"
fi

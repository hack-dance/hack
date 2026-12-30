#!/usr/bin/env bash
# Native jobs smoke the image from the same OCI layout the publisher receives.
set -euo pipefail

validate_variant() {
  case "$1" in
    runtime) title=hack; dockerfile=docker/runtime/Dockerfile ;;
    slim) title=hack-slim-runtime; dockerfile=docker/slim-runtime/Dockerfile ;;
    *) echo "Unknown image variant" >&2; exit 2 ;;
  esac
}

check_config() {
  local source=$1 arch=$2
  skopeo --override-os linux --override-arch "$arch" inspect --config "oci:$source" |
    jq -e --arg arch "$arch" --arg version "$version" --arg revision "$revision" --arg title "$title" '
      .os == "linux" and .architecture == $arch and
      .config.Labels["org.opencontainers.image.title"] == $title and
      .config.Labels["org.opencontainers.image.version"] == $version and
      .config.Labels["org.opencontainers.image.revision"] == $revision
    ' >/dev/null
}

build_native() {
  local platform=$1 layout=$2
  [[ ! -e "$layout" ]]
  # BuildKit uses the export name to bind provenance to the platform image.
  local tag
  if [[ "$variant" == slim ]]; then tag=${SLIM_TAG:?}; else tag=${RUNTIME_TAG:?}; fi
  docker buildx build --platform "$platform" --file "$dockerfile" --tag "$tag" \
    --build-arg "HACK_VERSION=$version" --build-arg "VCS_REF=$revision" \
    --build-arg "BUILD_DATE=$(date -u +%FT%TZ)" \
    --provenance=mode=min --output "type=oci,tar=false,dest=$layout" .
}

smoke_native() {
  local platform=$1 layout=$2 tag=$3
  check_config "$layout" "${platform#linux/}"
  # Use the runner's Docker CLI to negotiate the current daemon API.
  # Only the original layout (including provenance) goes to the publisher.
  local archive="$RUNNER_TEMP/smoke-$variant.tar"
  skopeo copy "oci:$layout" "docker-archive:$archive:$tag"
  docker load --input "$archive"
  bun scripts/runtime-image-smoke.ts --variant "$variant" --platform "$platform" \
    --image "$tag" --expected-version "$version"
  if [[ "$variant" == slim ]]; then
    bash scripts/portable-container-smoke.sh "$tag" "$platform"
  fi
}

# Read the provenance statement from the copied OCI layout. Its subject
# must name the same platform image as the attestation descriptor.
has_provenance_subject() {
  local descriptors=$1 blobs=$2 native proof statement
  native=$(jq -er '.[] | select(.platform.os == "linux") | .digest' "$descriptors") || return 1
  proof=$(jq -er '.[] | select(.platform.os == "unknown") | .digest' "$descriptors") || return 1
  [[ "$native" =~ ^sha256:[0-9a-f]{64}$ && "$proof" =~ ^sha256:[0-9a-f]{64}$ ]] || return 1
  statement=$(jq -er '
    .layers[] | select(.mediaType == "application/vnd.in-toto+json" and
      (.annotations["in-toto.io/predicate-type"] // "" | startswith("https://slsa.dev/provenance/")))
    | .digest
  ' "$blobs/${proof#sha256:}") || return 1
  [[ "$statement" =~ ^sha256:[0-9a-f]{64}$ ]] || return 1
  jq -es --arg hash "${native#sha256:}" '
    length == 1 and (.[0] |
      (.predicateType | startswith("https://slsa.dev/provenance/")) and
      (.subject | type == "array" and length > 0 and all(.[]; .digest.sha256 == $hash)))
  ' "$blobs/${statement#sha256:}" >/dev/null
}

# Docker BuildKit exports an image and its provenance as siblings. Keep the
# original descriptors, including the association between each attestation
# and the architecture it covers. Never mix the runtime and slim images.
assemble() {
  local dest=$3
  local arch source digest size
  mkdir "$dest"
  mkdir -p "$dest/blobs/sha256"
  for arch in amd64 arm64; do
    if [[ "$arch" == amd64 ]]; then source=$1; else source=$2; fi
    check_config "$source" "$arch"
    skopeo inspect --raw "oci:$source" |
      jq -ce --arg arch "$arch" '
        [.manifests[] | select(.platform.os == "linux" and .platform.architecture == $arch)] as $native
        | if ($native | length) == 1 and (.manifests | length) >= 2 and
            all(.manifests[]; . == $native[0] or (
              .platform.os == "unknown" and .platform.architecture == "unknown" and
              .annotations["vnd.docker.reference.type"] == "attestation-manifest" and
              .annotations["vnd.docker.reference.digest"] == $native[0].digest
            ))
          then .manifests else error("Unexpected native image or attestation") end
      ' > "$dest/$arch.json"
    # BuildKit marks blobs read-only. Both exports can contain the same
    # layers and empty config, so compare duplicate blobs without rewriting.
    local blob output
    for blob in "$source"/blobs/sha256/*; do
      [[ -f "$blob" && ! -L "$blob" ]]
      output="$dest/blobs/sha256/${blob##*/}"
      if [[ -e "$output" ]]; then
        cmp "$blob" "$output"
      else
        cp "$blob" "$output"
      fi
    done
  done
  local index=application/vnd.oci.image.index.v1+json
  jq -cs --arg index "$index" '{schemaVersion:2, mediaType:$index, manifests:add}' \
    "$dest/amd64.json" "$dest/arm64.json" > "$dest/combined.json"
  digest=$(sha256sum "$dest/combined.json" | cut -d' ' -f1)
  size=$(wc -c < "$dest/combined.json")
  mv "$dest/combined.json" "$dest/blobs/sha256/$digest"
  jq -cn --arg index "$index" --arg digest "sha256:$digest" --argjson size "$size" \
    '{schemaVersion:2, mediaType:$index, manifests:[{mediaType:$index, digest:$digest, size:$size}]}' > "$dest/index.json"
  printf '%s\n' '{"imageLayoutVersion":"1.0.0"}' > "$dest/oci-layout"
  for arch in amd64 arm64; do check_config "$dest" "$arch"; done
  # Exercise an all-platform copy even on a dry run, including attestation blobs.
  local check="$dest-readback"
  skopeo copy --all --preserve-digests "oci:$dest" "oci:$check"
  local actual
  actual=$(skopeo inspect --raw "oci:$check" | sha256sum | cut -d' ' -f1)
  [[ "$actual" == "$digest" ]]
  # Older verified archives can have empty subjects. Warn without changing
  # the recovered bytes or the existing rules for archive reuse.
  for arch in amd64 arm64; do
    if ! has_provenance_subject "$dest/$arch.json" "$check/blobs/sha256"; then
      echo "::warning::Could not confirm the provenance subject for $variant linux/$arch" >&2
    fi
  done
  echo "$variant $version sha256:$digest"
}

case "$1" in
  build|smoke|assemble)
    variant=$2 version=$3 revision=$4
    validate_variant "$variant"
    [[ "$revision" =~ ^[0-9a-f]{40}$ ]]
    if [[ "$1" == assemble ]]; then
      assemble "$5" "$6" "$7"
    else
      [[ "$5" == linux/amd64 || "$5" == linux/arm64 ]]
      [[ "$(git rev-parse HEAD)" == "$revision" ]]
      if [[ "$1" == build ]]; then
        build_native "$5" "$6"
      fi
      smoke_native "$5" "$6" "$7"
    fi
    ;;
  *) echo "Expected build, smoke or assemble" >&2; exit 2 ;;
esac

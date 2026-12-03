#!/usr/bin/env bash
# Decides whether to cut a release, picks the next version, and writes release notes.
#
# Usage: release-plan.sh [auto|patch|minor|major] [notes-file]
#
# Versions come from git tags (vX.Y.Z); Cargo.toml's [workspace.package] version is
# only the starting point before the first tag. With "auto", the bump follows
# Conventional Commit subjects since the last tag:
#   - breaking (`type!:` or a `BREAKING CHANGE` footer) -> major (minor while 0.x)
#   - feat                                              -> minor
#   - fix, perf                                         -> patch
#   - anything else (docs, chore, ci, ...)              -> no release
# The first release (no tags yet) uses the Cargo.toml version as-is.
#
# Writes `release`, `version`, `tag` and `previous_tag` to $GITHUB_OUTPUT when set,
# and always prints them.
set -euo pipefail

force="${1:-auto}"
notes_file="${2:-release-notes.md}"
repo_url="${GITHUB_SERVER_URL:-https://github.com}/${GITHUB_REPOSITORY:-}"

case "$force" in auto|patch|minor|major) ;; *)
  echo "unknown bump '$force' (expected auto, patch, minor or major)" >&2; exit 2 ;;
esac

previous_tag="$(git describe --tags --abbrev=0 --match 'v[0-9]*.[0-9]*.[0-9]*' 2>/dev/null || true)"
if [[ -n "$previous_tag" ]]; then
  base="${previous_tag#v}"
  range="${previous_tag}..HEAD"
else
  base="$(awk '/^\[workspace\.package\]/{s=1;next} /^\[/{s=0} s && /^version *=/{gsub(/.*= *"|".*/,""); print; exit}' Cargo.toml)"
  range="HEAD"
fi
if [[ ! "$base" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)$ ]]; then
  echo "cannot read a base version (got '$base')" >&2; exit 1
fi
major="${BASH_REMATCH[1]}"; minor="${BASH_REMATCH[2]}"; patch="${BASH_REMATCH[3]}"

# One record per commit: sha, subject, body; fields split by \x1f, records by \x1e.
mapfile -d $'\x1e' -t commits < <(git log --no-merges --format='%H%x1f%s%x1f%b%x1e' "$range")

declare -a breaking=() features=() fixes=() perf=() docs=() other=()
level=0 # 0 none, 1 patch, 2 minor, 3 major
conv='^([a-zA-Z]+)(\(([^)]*)\))?(!)?: (.+)$'

for rec in "${commits[@]}"; do
  rec="${rec#$'\n'}"
  [[ -z "$rec" ]] && continue
  IFS=$'\x1f' read -r -d '' sha subject body <<<"$rec" || true
  short="${sha:0:7}"
  link="$short"
  [[ -n "${GITHUB_REPOSITORY:-}" ]] && link="[$short]($repo_url/commit/$sha)"

  type=""; scope=""; bang=""; desc="$subject"
  if [[ "$subject" =~ $conv ]]; then
    type="${BASH_REMATCH[1],,}"; scope="${BASH_REMATCH[3]}"; bang="${BASH_REMATCH[4]}"; desc="${BASH_REMATCH[5]}"
  fi
  line="- ${scope:+**$scope:** }$desc ($link)"

  if [[ -n "$bang" || "$body" == *"BREAKING CHANGE"* || "$body" == *"BREAKING-CHANGE"* ]]; then
    breaking+=("$line"); level=3
    continue # listed once, under breaking changes
  fi
  case "$type" in
    feat)      features+=("$line"); (( level < 2 )) && level=2 ;;
    fix)       fixes+=("$line");    (( level < 1 )) && level=1 ;;
    perf)      perf+=("$line");     (( level < 1 )) && level=1 ;;
    docs)      docs+=("$line") ;;
    *)         other+=("$line") ;;
  esac
done

case "$force" in
  patch) level=1 ;;
  minor) level=2 ;;
  major) level=3 ;;
esac

release=true
if (( level == 0 )); then
  release=false
  version="$base"
elif [[ -z "$previous_tag" ]]; then
  version="$base" # first release: ship the version Cargo.toml already declares
else
  # While 0.x, a breaking change bumps minor rather than major.
  if (( level == 3 && major == 0 )); then level=2; fi
  case "$level" in
    3) version="$((major + 1)).0.0" ;;
    2) version="${major}.$((minor + 1)).0" ;;
    1) version="${major}.${minor}.$((patch + 1))" ;;
  esac
fi
tag="v$version"

if [[ "$release" == true ]] && git rev-parse -q --verify "refs/tags/$tag" >/dev/null; then
  echo "tag $tag already exists" >&2; exit 1
fi

section() {
  local title="$1"; shift
  (( $# == 0 )) && return 0
  printf '### %s\n\n' "$title"
  printf '%s\n' "$@"
  printf '\n'
}

{
  printf '## %s\n\n' "$tag"
  section "Breaking changes" "${breaking[@]}"
  section "Features" "${features[@]}"
  section "Fixes" "${fixes[@]}"
  section "Performance" "${perf[@]}"
  section "Documentation" "${docs[@]}"
  section "Other changes" "${other[@]}"
  if [[ -n "$previous_tag" && -n "${GITHUB_REPOSITORY:-}" ]]; then
    printf '**Full changelog:** %s/compare/%s...%s\n' "$repo_url" "$previous_tag" "$tag"
  fi
} >"$notes_file"

{
  echo "release=$release"
  echo "version=$version"
  echo "tag=$tag"
  echo "previous_tag=$previous_tag"
} | tee -a "${GITHUB_OUTPUT:-/dev/null}"

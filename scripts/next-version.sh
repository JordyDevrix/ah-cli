#!/bin/sh
# Prints the next version (without "v") from the commits since the last vX.Y.Z tag, or nothing when there is
# nothing to release. Used by .forgejo/workflows/release.yml; run it locally to see what a push would release.
#
#   major  a commit says "BREAKING CHANGE", has a "type!:" subject (feat!: …), or contains [major]
#   minor  a commit subject starts with "feat:" / "feat(scope):", or a commit contains [minor]
#   patch  anything else
#
# Without any tag yet, the version in Cargo.toml is released as it is.
set -eu

cargo_version() {
    sed -n 's/^version = "\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)"$/\1/p' Cargo.toml | head -n 1
}

last_tag=$(git describe --tags --abbrev=0 --match 'v[0-9]*.[0-9]*.[0-9]*' 2>/dev/null || true)
if [ -z "$last_tag" ]; then
    cargo_version
    exit 0
fi

range="$last_tag..HEAD"
if [ -z "$(git rev-list "$range")" ]; then
    exit 0 # nothing new since the last release
fi

# full messages of the commits since the last tag, leaving out release commits
messages=$(git log --format='%B%n--end--' "$range" | grep -v '^Release v[0-9]' || true)

bump=patch
if printf '%s\n' "$messages" | grep -Eq 'BREAKING CHANGE|^[a-z]+(\([^)]*\))?!:|\[major\]'; then
    bump=major
elif printf '%s\n' "$messages" | grep -Eq '^feat(\([^)]*\))?:|\[minor\]'; then
    bump=minor
fi

version=${last_tag#v}
major=${version%%.*}
rest=${version#*.}
minor=${rest%%.*}
patch=${rest#*.}

case $bump in
    major) echo "$((major + 1)).0.0" ;;
    minor) echo "$major.$((minor + 1)).0" ;;
    patch) echo "$major.$minor.$((patch + 1))" ;;
esac

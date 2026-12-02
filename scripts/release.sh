#!/bin/bash
# Bump the version, commit, tag and push: GitHub Actions then builds the app
# and publishes the release (.github/workflows/release.yml).
#
#   scripts/release.sh patch          # 0.3.1 -> 0.3.2 (the default)
#   scripts/release.sh minor          # 0.3.1 -> 0.4.0
#   scripts/release.sh major          # 0.3.1 -> 1.0.0
#   scripts/release.sh 0.4.0-beta.1   # exactly this (a hyphen: a pre-release)
#
# Options:
#   --dry-run     say what would happen, change nothing
#   --yes         don't ask before pushing
#   --skip-tests  don't run cargo test first
#   --watch       follow the release build until it finishes (needs gh)
#
# It refuses when there are uncommitted changes, when the branch is behind
# its remote, or when the tag already exists.
set -euo pipefail

cd "$(dirname "$0")/.."

BUMP="patch"
DRY=false
YES=false
TESTS=true
WATCH=false
REMOTE="${ZERO_RELEASE_REMOTE:-origin}"

for arg in "$@"; do
    case "$arg" in
        --dry-run) DRY=true ;;
        --yes | -y) YES=true ;;
        --skip-tests) TESTS=false ;;
        --watch) WATCH=true ;;
        -h | --help)
            sed -n '2,19p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        -*) echo "Unknown option $arg (see --help)" >&2; exit 2 ;;
        *) BUMP="$arg" ;;
    esac
done

BUMPED=false
die() {
    echo "error: $*" >&2
    if $BUMPED; then
        echo "Putting Cargo.toml and Cargo.lock back." >&2
        git checkout -- Cargo.toml Cargo.lock 2>/dev/null || true
    fi
    exit 1
}
say() { echo "==> $*"; }

# ---- where things stand ------------------------------------------------------

CURRENT="$(sed -n '/^\[package\]/,/^\[/{s/^version = "\(.*\)"$/\1/p;}' Cargo.toml | head -1)"
[[ -n "$CURRENT" ]] || die "could not read the version from Cargo.toml"

BASE="${CURRENT%%-*}"
IFS=. read -r MAJOR MINOR PATCH <<<"$BASE"
[[ "$MAJOR" =~ ^[0-9]+$ && "$MINOR" =~ ^[0-9]+$ && "$PATCH" =~ ^[0-9]+$ ]] || die "Cargo.toml's version $CURRENT is not X.Y.Z"

case "$BUMP" in
    patch)
        # 0.4.0-beta.1 -> 0.4.0: a pre-release's patch bump is its release.
        if [[ "$CURRENT" == *-* ]]; then NEXT="$BASE"; else NEXT="$MAJOR.$MINOR.$((PATCH + 1))"; fi
        ;;
    minor) NEXT="$MAJOR.$((MINOR + 1)).0" ;;
    major) NEXT="$((MAJOR + 1)).0.0" ;;
    *)
        NEXT="${BUMP#v}"
        [[ "$NEXT" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || die "$BUMP is not patch, minor, major or a version like 1.2.3"
        ;;
esac
[[ "$NEXT" != "$CURRENT" ]] || die "the version is already $CURRENT"
TAG="v$NEXT"

BRANCH="$(git symbolic-ref --short HEAD 2>/dev/null)" || die "not on a branch"

[[ -z "$(git status --porcelain)" ]] || die "there are uncommitted changes; commit or stash them first:
$(git status --short)"

say "Checking $REMOTE"
git fetch --quiet --tags "$REMOTE" "$BRANCH" || die "could not fetch $BRANCH from $REMOTE"
BEHIND="$(git rev-list --count "HEAD..$REMOTE/$BRANCH" 2>/dev/null || echo 0)"
[[ "$BEHIND" == 0 ]] || die "$BRANCH is $BEHIND commit(s) behind $REMOTE/$BRANCH; pull first"
if git rev-parse -q --verify "refs/tags/$TAG" >/dev/null || git ls-remote --exit-code --tags "$REMOTE" "refs/tags/$TAG" >/dev/null; then
    die "the tag $TAG already exists"
fi

PRE=""
[[ "$NEXT" == *-* ]] && PRE=" (a pre-release)"
echo
echo "  $CURRENT -> $NEXT$PRE"
echo "  commit \"Release $NEXT\" on $BRANCH, tag $TAG, push both to $REMOTE"
echo

if $DRY; then
    say "Dry run: nothing changed."
    exit 0
fi

# ---- bump --------------------------------------------------------------------

BUMPED=true
trap 'die "a step failed"' ERR

say "Setting the version to $NEXT"
# Only [package]'s version line, not a dependency's.
sed -i.bak "/^\[package\]/,/^\[/s/^version = \"$CURRENT\"$/version = \"$NEXT\"/" Cargo.toml
rm -f Cargo.toml.bak
grep -q "^version = \"$NEXT\"$" Cargo.toml || die "could not change the version in Cargo.toml"
# Cargo.lock follows (offline is enough: only Zero's own entry changes).
cargo metadata --format-version 1 --offline >/dev/null 2>&1 || cargo metadata --format-version 1 >/dev/null
grep -A1 '^name = "zero"$' Cargo.lock | grep -q "^version = \"$NEXT\"$" || die "Cargo.lock did not pick up $NEXT"

if $TESTS; then
    say "Running the tests"
    cargo test --locked --offline --quiet || die "the tests failed"
fi

git add Cargo.toml Cargo.lock
git commit --quiet -m "Release $NEXT"
git tag -a "$TAG" -m "Zero $NEXT"
trap - ERR
BUMPED=false

if ! $YES; then
    read -r -p "Push $BRANCH and $TAG to $REMOTE, starting the release? [y/N] " answer
    if [[ ! "$answer" =~ ^[Yy] ]]; then
        echo "Not pushed. The commit and tag are local; to undo them:"
        echo "  git tag -d $TAG && git reset --hard HEAD~1"
        exit 1
    fi
fi

say "Pushing"
# Both or neither, so a tag never points at a commit the branch lacks.
git push --atomic "$REMOTE" "$BRANCH" "$TAG"

URL="$(git remote get-url "$REMOTE" | sed -E 's#^git@github.com:#https://github.com/#; s#\.git$##')"
echo
say "Released $TAG. The build takes about 10 minutes:"
echo "  $URL/actions"
echo "  $URL/releases/tag/$TAG"

if $WATCH && command -v gh >/dev/null; then
    sleep 5
    RUN="$(gh run list --workflow release.yml --branch "$TAG" --limit 1 --json databaseId --jq '.[0].databaseId' 2>/dev/null || true)"
    [[ -n "$RUN" ]] && gh run watch "$RUN" --exit-status
fi

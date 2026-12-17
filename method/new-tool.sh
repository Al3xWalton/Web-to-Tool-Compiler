#!/bin/sh
# Starts a new tool from method/templates/tool/.
#
#   method/new-tool.sh <target-dir> <name> "<App>" <base-url> ["<owner>"]
#
# Copies the template to <target-dir> (which must not exist), renames paths
# and fills in the placeholders:
#   __name__   the tool's binary name, e.g. cvs    (lowercase, letters, digits, -)
#   __App__    the app's display name              __url__    the app's base URL
#   __kit__    the clone of this repository the script is in  __year__   this year
#   __owner__  the author (default: git config user.name)
# Then runs `git init -q -b main` there (no commit, no author), so the first
# build already stamps a git checkout; without git it says so and carries on.
# Plain sh, no sed -i, so it runs the same on macOS and Linux.
set -eu

die() {
  echo "new-tool: $*" >&2
  exit 1
}

[ $# -ge 4 ] && [ $# -le 5 ] || die 'usage: new-tool.sh <target-dir> <name> "<App>" <base-url> ["<owner>"]'
TARGET=$1
NAME=$2
APP=$3
URL=$4
OWNER=${5:-$(git config user.name 2>/dev/null || true)}

HERE=$(cd "$(dirname "$0")" && pwd -P)
KIT=$(cd "$HERE/.." && pwd -P)
TEMPLATE="$HERE/templates/tool"
[ -d "$TEMPLATE" ] || die "no template at $TEMPLATE"

[ ! -e "$TARGET" ] || die "$TARGET already exists; pick a new folder"
printf '%s' "$NAME" | grep -Eq '^[a-z][a-z0-9-]*$' || die "the name must match ^[a-z][a-z0-9-]*\$ (e.g. cvs), not '$NAME'"
case $URL in http://* | https://*) ;; *) die "the base URL must start with http:// or https://" ;; esac
[ -n "$OWNER" ] || die 'no owner: pass it as the fifth argument, or set `git config user.name`'

# The values go inside Rust and TOML strings and a sed script: keep them plain.
for value in "$APP" "$URL" "$OWNER" "$KIT"; do
  case $value in
    *'"'* | *'\'* | *'|'*) die "values must not contain a double quote, backslash or |: $value" ;;
  esac
  [ "$(printf '%s' "$value" | tr -d '\n\r' | wc -c)" -eq "$(printf '%s' "$value" | wc -c)" ] \
    || die "values must be a single line"
done

# Escape what sed treats as special in a replacement (here & only; \ and | are refused above).
esc() { printf '%s' "$1" | sed 's/&/\\&/g'; }

mkdir -p "$TARGET"
TARGET=$(cd "$TARGET" && pwd -P)
cp -R "$TEMPLATE/." "$TARGET/"

# Rename paths holding __name__, children first.
find "$TARGET" -depth -name '*__name__*' | while IFS= read -r path; do
  base=$(basename "$path")
  mv "$path" "$(dirname "$path")/$(printf '%s' "$base" | sed "s/__name__/$NAME/g")"
done

# Fill in the placeholders. Through a temp file and `cat >`, so the file keeps its mode.
YEAR=$(date +%Y)
find "$TARGET" -type f | while IFS= read -r file; do
  LC_ALL=C sed \
    -e "s|__name__|$NAME|g" \
    -e "s|__App__|$(esc "$APP")|g" \
    -e "s|__url__|$(esc "$URL")|g" \
    -e "s|__kit__|$(esc "$KIT")|g" \
    -e "s|__owner__|$(esc "$OWNER")|g" \
    -e "s|__year__|$YEAR|g" \
    "$file" > "$file.new"
  cat "$file.new" > "$file"
  rm "$file.new"
done

if command -v git >/dev/null 2>&1; then
  git init -q -b main "$TARGET" || echo "new-tool: git init failed; run it yourself before the first build" >&2
else
  echo "new-tool: git is not installed, so $TARGET is not a repository; run git init there before the first build" >&2
fi

cat <<NEXT
Created $NAME in $TARGET

Next:
  1. cd "$TARGET"
  2. List what to fill in:   grep -rn FILL .
  3. Replace the example read (whoami) with the app's real reads, then check:
       cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
  4. After the first good build, commit Cargo.lock alone as build(lock): ...
     (make install needs it: --locked).
NEXT

#!/usr/bin/env bash
# The oldest app that the server says it supports (MIN_APP in
# crates/velvet-server/src/accounts/api.rs) must work with it: that release's
# `velvet` and this one sync tasks both ways, on one account, through this
# velvet-server. Builds all three.
set -euo pipefail
cd "$(dirname "$0")/.."

fail() { echo "FAIL: $1" >&2; exit 1; }

MIN="$(sed -n 's/^const MIN_APP: &str = "\(.*\)";$/\1/p' crates/velvet-server/src/accounts/api.rs)"
NOW="$(sed -n 's/^version = "\(.*\)"$/\1/p' crates/velvet-server/Cargo.toml)"
[ -n "$MIN" ] && [ -n "$NOW" ] || fail "can't read the versions"
if ! git rev-parse -q --verify "refs/tags/v$MIN" > /dev/null; then
  asked=0
  git ls-remote --exit-code --tags origin "refs/tags/v$MIN" > /dev/null || asked=$?
  # 2: there is no such tag. Anything else is a failure to ask.
  if [ "$asked" = 2 ] && [ "$MIN" = "$NOW" ]; then
    echo "min app: $MIN isn't released yet, so there is nothing older to check"
    exit 0
  fi
  [ "$asked" = 0 ] || fail "no tag v$MIN (git ls-remote: $asked)"
  git fetch -q --depth 1 origin tag "v$MIN"
fi

WORK="$(mktemp -d)"
WORK="$(cygpath -m "$WORK" 2> /dev/null || echo "$WORK")"
SERVER_PID=
cleanup() {
  if [ -n "$SERVER_PID" ]; then
    kill "$SERVER_PID" 2> /dev/null || true
    wait "$SERVER_PID" 2> /dev/null || true
  fi
  git worktree remove --force "$WORK/src" 2> /dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT

EXE=
case "$(uname -s)" in MINGW* | MSYS*) EXE=.exe ;; esac
export CARGO_TARGET_DIR="$PWD/target"
git worktree add -q --detach "$WORK/src" "v$MIN"
# The same target folder: most dependencies are built already.
(cd "$WORK/src" && cargo build -q --locked -p velvet-cli)
cp "$CARGO_TARGET_DIR/debug/velvet$EXE" "$WORK/old$EXE"
cargo build -q --locked -p velvet-cli -p velvet-server
cp "$CARGO_TARGET_DIR/debug/velvet$EXE" "$WORK/new$EXE"

unset VELVET_KEY VELVET_TOKEN VELVET_SERVER VELVET_CLIENT_ID
old() { "$WORK/old$EXE" --data "$WORK/a" "$@"; }
new() { "$WORK/new$EXE" --data "$WORK/b" "$@"; }
[ "$(old --version)" = "velvet $MIN" ] || fail "built $(old --version), not $MIN"

PORT="${PORT:-8097}"
URL="http://127.0.0.1:$PORT"
LISTEN="127.0.0.1:$PORT" DATA_DIR="$WORK/server" WEB_URL=http://web.test SIGNUP=open \
  "$CARGO_TARGET_DIR/debug/velvet-server$EXE" > "$WORK/server.log" 2>&1 &
SERVER_PID=$!
for _ in $(seq 50); do
  kill -0 "$SERVER_PID" 2> /dev/null || { cat "$WORK/server.log" >&2; fail "the server stopped"; }
  curl -s "$URL/" | grep -q "^Velvet server v$NOW" && break
  sleep 0.2
done

PASSWORD='min-app-correct-horse-battery-7'
curl -sf -X POST "$URL/account/api/signup" -H 'content-type: application/json' \
  -d "{\"email\":\"min@example.test\",\"password\":\"$PASSWORD\",\"device_name\":\"signup\"}" > /dev/null || fail "sign-up"

old add "From the old one" > /dev/null
printf '%s\n\n' "$PASSWORD" | old login --server "$URL" --email min@example.test > /dev/null || fail "$MIN can't sign in"
KEY="$(old key show --raw --yes-show-key)"
printf '%s\n%s\n' "$PASSWORD" "$KEY" | new login --server "$URL" --email min@example.test > /dev/null || fail "$NOW can't sign in"
grep -q "From the old one" <<< "$(new show)" || fail "$NOW doesn't have the task of $MIN"
new add "From the new one" > /dev/null
new sync > /dev/null || fail "$NOW can't sync"
old sync > /dev/null || fail "$MIN can't sync"
grep -q "From the new one" <<< "$(old show)" || fail "$MIN doesn't have the task of $NOW"
echo "min app: $MIN works with $NOW"

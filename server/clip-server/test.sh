#!/bin/sh
# Starts a throwaway PostgreSQL and S3 server, runs every test, removes both.
# With COMMAND set, runs that instead, with a server for tests at http://127.0.0.1:54331.
# There, MODERATOR=1 makes the first person who signs in the one who reads the reports.
# CLIP=file.mp4 uses that clip instead of a made-up one.
# Needs PostgreSQL 16, ffmpeg and `cargo install s3s-fs --features binary`.
set -eu
cd "$(dirname "$0")"
PG=${PG_BIN:-/usr/lib/postgresql/16/bin}
DIR=$(mktemp -d)
chmod 755 "$DIR"
mkdir -p "$DIR/pg" "$DIR/s3/clips"
as() { if [ "$(id -u)" = 0 ]; then su postgres -s /bin/sh -c "$1"; else sh -c "$1"; fi; }
if [ "$(id -u)" = 0 ]; then chown postgres "$DIR/pg"; fi
SERVER=
S3=
stop() {
    if [ -n "$S3" ]; then kill "$S3" || true; fi
    if [ -n "$SERVER" ]; then kill "$SERVER" || true; fi
    as "$PG/pg_ctl -D $DIR/pg -m immediate stop" >/dev/null 2>&1 || true
    rm -rf "$DIR"
}
trap stop EXIT
as "$PG/initdb -D $DIR/pg -U postgres -A trust" >/dev/null
as "$PG/pg_ctl -D $DIR/pg -w -l $DIR/pg/log -o '-p 54329 -k $DIR/pg -c fsync=off -c max_connections=400 -c listen_addresses=127.0.0.1' start" >/dev/null
"$PG/psql" -q -h 127.0.0.1 -p 54329 -U postgres -c "CREATE ROLE clip_owner LOGIN" -c "CREATE ROLE clip_app LOGIN"
s3s-fs --host 127.0.0.1 --port 54330 --access-key testkey --secret-key testsecret "$DIR/s3" >"$DIR/s3.log" 2>&1 &
S3=$!
if [ -n "${CLIP:-}" ]; then cp "$CLIP" "$DIR/clip.mp4"; else
    ffmpeg -loglevel error -f lavfi -i testsrc=s=320x180:d=1 -f lavfi -i sine=d=1 -c:v libx264 -pix_fmt yuv420p -c:a aac "$DIR/clip.mp4"
fi
ffmpeg -loglevel error -f lavfi -i testsrc=s=640x360 -frames:v 1 "$DIR/picture.jpg"
export TEST_DATABASE=127.0.0.1:54329 TEST_S3=http://127.0.0.1:54330 TEST_VIDEO="$DIR/clip.mp4" TEST_PICTURE="$DIR/picture.jpg"
if [ -z "${COMMAND:-}" ]; then
    cargo test "$@"
else
    BINARY=$(cargo test --no-run --message-format=json --test server 2>/dev/null | sed -n 's/.*"executable":"\([^"]*\/server-[^"]*\)".*/\1/p' | tail -1)
    STAY_UP=127.0.0.1:54331 "$BINARY" --ignored --exact stay_up >"$DIR/server.log" 2>&1 &
    SERVER=$!
    for _ in $(seq 50); do curl -s --noproxy '*' -o /dev/null http://127.0.0.1:54331/health && break; sleep 0.2; done
    export TEST_SERVER=http://127.0.0.1:54331
    sh -c "$COMMAND"
fi

-- Prepares an empty Neon database from its SQL Editor, instead of `clip-server migrate`.
-- A test keeps this file equal to the migrations. Afterwards run, on its own,
--     SELECT clip_app_url('...');
-- with the connection string that Neon shows. It answers with DATABASE_URL for Render, with a
-- new random password. Running it again replaces the password.

CREATE ROLE clip_app NOLOGIN;

-- Run by the owner role. The server itself connects as clip_app, which can only
-- read and write rows (see the grants at the end).

CREATE TABLE users (
    id           uuid PRIMARY KEY,
    handle       text NOT NULL UNIQUE CHECK (handle ~ '^[a-z0-9_]{3,20}$'),
    display_name text NOT NULL CHECK (char_length(display_name) BETWEEN 1 AND 32),
    bio          text NOT NULL DEFAULT '' CHECK (char_length(bio) <= 200),
    avatar_url   text CHECK (avatar_url ~ '^https://cdn\.discordapp\.com/avatars/[0-9]+/[a-z0-9_]+\.(png|webp)$'),
    created_at   timestamptz NOT NULL DEFAULT now(),
    banned_at    timestamptz
);

-- The only thing kept about a Discord or Steam account is its public number.
CREATE TABLE identities (
    provider    text NOT NULL CHECK (provider IN ('discord', 'steam')),
    provider_id text NOT NULL CHECK (provider_id ~ '^[0-9]{5,20}$'),
    user_id     uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    created_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (provider, provider_id),
    UNIQUE (user_id, provider)
);

-- Secrets are stored as SHA-256: reading this table does not let anyone sign in.
CREATE TABLE sessions (
    id           uuid PRIMARY KEY,
    token_hash   bytea NOT NULL UNIQUE CHECK (octet_length(token_hash) = 32),
    user_id      uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    device       text NOT NULL CHECK (char_length(device) <= 60),
    created_at   timestamptz NOT NULL DEFAULT now(),
    last_seen_at timestamptz NOT NULL DEFAULT now(),
    expires_at   timestamptz NOT NULL
);
CREATE INDEX ON sessions (user_id);

CREATE TABLE login_attempts (
    state_hash   bytea PRIMARY KEY,
    browser_hash bytea NOT NULL,
    provider     text NOT NULL,
    pkce         text NOT NULL,
    challenge    bytea NOT NULL CHECK (octet_length(challenge) = 32),
    port         integer NOT NULL CHECK (port BETWEEN 1024 AND 65535),
    expires_at   timestamptz NOT NULL
);

CREATE TABLE login_codes (
    code_hash   bytea PRIMARY KEY,
    provider    text NOT NULL,
    provider_id text NOT NULL,
    name        text NOT NULL,
    avatar_url  text,
    challenge   bytea NOT NULL,
    expires_at  timestamptz NOT NULL
);

-- One row per pair, whoever asked first.
CREATE TABLE friendships (
    low          uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    high         uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    requested_by uuid NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT now(),
    accepted_at  timestamptz,
    PRIMARY KEY (low, high),
    CHECK (low < high),
    CHECK (requested_by IN (low, high))
);
CREATE INDEX ON friendships (high);

CREATE TABLE blocks (
    blocker    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    blocked    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (blocker, blocked),
    CHECK (blocker <> blocked)
);
CREATE INDEX ON blocks (blocked);

-- The programs that share clips. The key is the public half of one made on that PC.
CREATE TABLE pcs (
    key        bytea PRIMARY KEY CHECK (octet_length(key) = 32),
    user_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX ON pcs (user_id);

-- A card about a clip. The original stays on its owner's PC. `pc`, `sha256` and `bytes`
-- are there only if friends may also download it from that PC.
CREATE TABLE clips (
    id          uuid PRIMARY KEY,
    owner       uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    pc          bytea REFERENCES pcs ON DELETE CASCADE,
    title       text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 100),
    game        text NOT NULL DEFAULT '' CHECK (char_length(game) <= 100),
    visibility  text NOT NULL CHECK (visibility IN ('private', 'friends', 'link')),
    -- False until there is a video to watch.
    shown       boolean NOT NULL DEFAULT false,
    sha256      bytea CHECK (octet_length(sha256) = 32),
    bytes       bigint CHECK (bytes > 0),
    duration_ms bigint NOT NULL CHECK (duration_ms > 0),
    width       integer NOT NULL CHECK (width BETWEEN 16 AND 8192),
    height      integer NOT NULL CHECK (height BETWEEN 16 AND 8192),
    thumbnail   bytea CHECK (octet_length(thumbnail) <= 65536),
    created_at  timestamptz NOT NULL DEFAULT now(),
    UNIQUE (owner, sha256),
    CHECK (num_nulls(pc, sha256, bytes) IN (0, 3))
);
CREATE INDEX ON clips (owner, created_at DESC, id DESC);
CREATE INDEX ON clips (pc);

-- The light copy online. A clip has at most one ready, and one on its way.
CREATE TABLE copies (
    id         uuid PRIMARY KEY,
    clip_id    uuid NOT NULL REFERENCES clips ON DELETE CASCADE,
    status     text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'checking', 'ready')),
    upload_key text NOT NULL UNIQUE,
    object_key text NOT NULL UNIQUE,
    bytes      bigint NOT NULL CHECK (bytes > 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz,
    CHECK ((status = 'ready') = (expires_at IS NOT NULL))
);
CREATE UNIQUE INDEX ON copies (clip_id, (status = 'ready'));

-- Files to remove from the storage. Whatever deletes a copy, its files end up here.
CREATE TABLE deleted_files (
    key        text PRIMARY KEY,
    bytes      bigint NOT NULL,
    not_before timestamptz NOT NULL
);

CREATE FUNCTION queue_copy_files() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    -- An upload link lasts 15 minutes, and a check in progress may still write its file.
    IF OLD.status = 'ready' THEN
        INSERT INTO deleted_files VALUES (OLD.object_key, OLD.bytes, now()) ON CONFLICT DO NOTHING;
    ELSE
        INSERT INTO deleted_files VALUES
            (OLD.upload_key, OLD.bytes, now() + interval '20 minutes'),
            (OLD.object_key, OLD.bytes, now() + interval '20 minutes') ON CONFLICT DO NOTHING;
    END IF;
    RETURN OLD;
END $$;
CREATE TRIGGER copy_files BEFORE DELETE ON copies FOR EACH ROW EXECUTE FUNCTION queue_copy_files();

-- Uploads and views of today and yesterday, to stay inside the free plan. `who` is a
-- person, `link` for everybody without an account, or `all`.
CREATE TABLE daily (
    day  date NOT NULL,
    who  text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('upload', 'view')),
    n    bigint NOT NULL,
    PRIMARY KEY (day, who, kind)
);

-- Permission for one PC to download one clip, for ten minutes. The owner's PC asks
-- about it here before sending anything.
CREATE TABLE tickets (
    ticket_hash bytea PRIMARY KEY,
    clip_id     uuid NOT NULL REFERENCES clips ON DELETE CASCADE,
    user_id     uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    key         bytea NOT NULL CHECK (octet_length(key) = 32),
    expires_at  timestamptz NOT NULL
);

CREATE TABLE likes (
    clip_id    uuid NOT NULL REFERENCES clips ON DELETE CASCADE,
    user_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (clip_id, user_id)
);
CREATE INDEX ON likes (user_id);

CREATE TABLE comments (
    id         uuid PRIMARY KEY,
    clip_id    uuid NOT NULL REFERENCES clips ON DELETE CASCADE,
    author     uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    body       text NOT NULL CHECK (char_length(body) BETWEEN 1 AND 500),
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX ON comments (clip_id, created_at, id);
CREATE INDEX ON comments (author);

-- No foreign key on the target: the report outlives what was reported.
CREATE TABLE reports (
    id          uuid PRIMARY KEY,
    reporter    uuid REFERENCES users ON DELETE SET NULL,
    kind        text NOT NULL CHECK (kind IN ('clip', 'comment', 'user')),
    target      uuid NOT NULL,
    reason      text NOT NULL CHECK (reason IN ('illegal', 'minor_safety', 'harassment', 'copyright', 'spam', 'other')),
    note        text NOT NULL DEFAULT '' CHECK (char_length(note) <= 500),
    created_at  timestamptz NOT NULL DEFAULT now(),
    resolved_at timestamptz,
    UNIQUE (reporter, kind, target)
);

CREATE FUNCTION is_blocked(a uuid, b uuid) RETURNS boolean LANGUAGE sql STABLE AS $$
    SELECT EXISTS (SELECT 1 FROM blocks WHERE (blocker = a AND blocked = b) OR (blocker = b AND blocked = a))
$$;

CREATE FUNCTION are_friends(a uuid, b uuid) RETURNS boolean LANGUAGE sql STABLE AS $$
    SELECT EXISTS (SELECT 1 FROM friendships
                   WHERE low = least(a, b) AND high = greatest(a, b) AND accepted_at IS NOT NULL)
$$;

-- The single rule for who may see and download a clip. A null viewer has no account.
CREATE FUNCTION can_see(viewer uuid, c clips) RETURNS boolean LANGUAGE sql STABLE AS $$
    SELECT coalesce(
        coalesce(c.owner = viewer, false)
        OR (c.shown
            AND (c.visibility = 'link'
                 OR (c.visibility = 'friends' AND coalesce(are_friends(viewer, c.owner), false)))
            AND NOT coalesce(is_blocked(viewer, c.owner), false)
            AND NOT EXISTS (SELECT 1 FROM users u WHERE u.id = c.owner AND u.banned_at IS NOT NULL)),
        false)
$$;

-- Least privilege: rows only, no tables, no functions, no roles.
REVOKE ALL ON SCHEMA public FROM PUBLIC;
GRANT USAGE ON SCHEMA public TO clip_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON
    users, identities, sessions, login_attempts, login_codes, friendships, blocks,
    pcs, clips, copies, deleted_files, daily, tickets, likes, comments, reports
TO clip_app;

-- What `clip-server migrate` would have noted, so that later migrations continue from here.
CREATE TABLE _sqlx_migrations (
    version        bigint PRIMARY KEY,
    description    text NOT NULL,
    installed_on   timestamptz NOT NULL DEFAULT now(),
    success        boolean NOT NULL,
    checksum       bytea NOT NULL,
    execution_time bigint NOT NULL
);
INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
VALUES (1, 'init', true, '\xd1840ac0b06362a73ee5f4dc33d9a48e76f4e777f3d2137b9747e9de2e4771cda99ab38ec1749fb163d8a7109f0c30ca', 0);

-- Only the host is taken from the text. The pooler is avoided: the server sets its own time limits,
-- which need a direct connection.
CREATE FUNCTION clip_app_url(connection text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    host   text := replace(substring(connection FROM 'ep-[a-z0-9.-]+\.neon\.tech'), '-pooler', '');
    secret text := replace(gen_random_uuid()::text || gen_random_uuid()::text, '-', '');
BEGIN
    IF host IS NULL THEN
        RAISE EXCEPTION 'This is not a Neon connection string';
    END IF;
    EXECUTE format('ALTER ROLE clip_app LOGIN PASSWORD %L', secret);
    RETURN format('postgresql://clip_app:%s@%s/%s?sslmode=verify-full', secret, host, current_database());
END $$;
REVOKE ALL ON FUNCTION clip_app_url(text) FROM PUBLIC;

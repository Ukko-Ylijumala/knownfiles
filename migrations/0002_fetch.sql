-- Step C: what has been asked of the upstreams, and what their published checksums
-- say about a release that was read.

CREATE TYPE fetch_state AS ENUM ('pending', 'fetching', 'done', 'unpublished', 'failed');

-- The queue and the negative cache: one row per release ever asked for. `release` only
-- holds what was really read; whatever is asked for lands here first.
CREATE TABLE fetch_job (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    ecosystem   ecosystem NOT NULL,
    kind        text NOT NULL,
    slug        text COLLATE "C" NOT NULL,
    version     text COLLATE "C" NOT NULL,
    variant     text COLLATE "C" NOT NULL DEFAULT '',
    state       fetch_state NOT NULL DEFAULT 'pending',
    attempts    integer NOT NULL DEFAULT 0,
    -- when a pending job is due; for a job being fetched, when it is taken as abandoned
    next_try    timestamptz NOT NULL DEFAULT now(),
    last_error  text,
    first_asked timestamptz NOT NULL DEFAULT now(),
    last_asked  timestamptz NOT NULL DEFAULT now(),
    UNIQUE (ecosystem, kind, slug, version, variant)
);
CREATE INDEX fetch_job_due ON fetch_job (next_try) WHERE state IN ('pending', 'fetching');

-- A release against the checksums its upstream publishes for it: 'unchecked', 'matched',
-- 'differed', or 'unpublished' where the upstream has none for this release.
ALTER TABLE release
    ADD COLUMN checked    text NOT NULL DEFAULT 'unchecked',
    ADD COLUMN check_note text,
    ADD COLUMN checked_at timestamptz;

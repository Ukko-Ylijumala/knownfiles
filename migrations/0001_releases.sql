-- Releases and what they hold: the vendor data itself. The queue of what has been asked
-- for and the API's tokens come with the steps that use them.
--
-- Slugs, versions and paths are compared and sorted as bytes (COLLATE "C"): they are
-- names, not prose, and the order must not depend on the database's locale.

CREATE TYPE ecosystem AS ENUM ('wordpress', 'joomla', 'drupal', 'composer', 'app');

-- One row per distinct content the service has read.
CREATE TABLE blob (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    blake3      bytea NOT NULL UNIQUE CHECK (octet_length(blake3) = 32),
    sha256      bytea NOT NULL CHECK (octet_length(sha256) = 32),
    md5         bytea NOT NULL CHECK (octet_length(md5) = 16),
    size        bigint NOT NULL CHECK (size >= 0),
    -- the content is in the blob store
    stored      boolean NOT NULL DEFAULT false,
    first_seen  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX blob_sha256 ON blob (sha256);
CREATE INDEX blob_md5 ON blob (md5);

-- A thing that has releases: WordPress core, one plugin, one theme, one package.
CREATE TABLE component (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    ecosystem   ecosystem NOT NULL,
    -- which kinds an ecosystem has is the model crate's to say
    kind        text COLLATE "C" NOT NULL,
    slug        text COLLATE "C" NOT NULL,
    UNIQUE (ecosystem, kind, slug)
);

-- One release as one archive had it. Another archive under the same name (a tag
-- released again) is a new revision; the newest is the release's current form.
CREATE TABLE release (
    id              bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    component_id    bigint NOT NULL REFERENCES component (id),
    version         text COLLATE "C" NOT NULL,
    -- the locale of a localized build, empty otherwise
    variant         text COLLATE "C" NOT NULL DEFAULT '',
    revision        integer NOT NULL DEFAULT 1 CHECK (revision >= 1),
    -- where the archive came from: the model crate's Source
    source          text NOT NULL,
    -- the archive as it was read: its name, its format, and its digests in the
    -- algorithms upstreams publish
    archive_name    text NOT NULL,
    archive_format  text NOT NULL,
    archive_size    bigint NOT NULL CHECK (archive_size >= 0),
    archive_blake3  bytea NOT NULL CHECK (octet_length(archive_blake3) = 32),
    archive_sha256  bytea NOT NULL CHECK (octet_length(archive_sha256) = 32),
    archive_sha1    bytea NOT NULL CHECK (octet_length(archive_sha1) = 20),
    archive_md5     bytea NOT NULL CHECK (octet_length(archive_md5) = 16),
    -- the archive's leading directory, which the files' paths are without; empty if none
    archive_root    text NOT NULL DEFAULT '',
    file_count      integer NOT NULL CHECK (file_count >= 0),
    -- entries that are no part of the release's files: links, devices, names not UTF-8
    skipped_count   integer NOT NULL DEFAULT 0 CHECK (skipped_count >= 0),
    ingested_at     timestamptz NOT NULL DEFAULT now(),
    UNIQUE (component_id, version, variant, revision)
);
CREATE INDEX release_archive_blake3 ON release (archive_blake3);

CREATE TABLE path (
    id      bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    path    text COLLATE "C" NOT NULL UNIQUE
);

CREATE TABLE release_file (
    release_id  bigint NOT NULL REFERENCES release (id) ON DELETE CASCADE,
    path_id     bigint NOT NULL REFERENCES path (id),
    blob_id     bigint NOT NULL REFERENCES blob (id),
    PRIMARY KEY (release_id, path_id)
);
CREATE INDEX release_file_blob ON release_file (blob_id);
CREATE INDEX release_file_path ON release_file (path_id);

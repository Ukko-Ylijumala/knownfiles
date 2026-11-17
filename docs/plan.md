# knownfiles — plan

Phase 1: the first end-to-end slice. `ideas.md` holds the background
and the wider list of ideas; this document is what is agreed for the
start, and a sketch of the rest of phase 1 that is still to be scoped.
Steps A to E of the order of work are built.

## Agreed (2026-11-15)

- **PostgreSQL** holds the metadata.
- **Contents and archives are plain files on disk**, keyed by digest,
  behind a small trait: S3 will likely replace the directory later.
- **A Cargo workspace**: a model crate without I/O that the scanners
  can depend on, and the server binary. Ingest is a part of the server
  binary, not a second daemon.
- **Vendor data only** to begin with. Fleet observations (who runs
  what, which paths were added) stay out of the first schema.
- **A static token per client over TLS** for the first API.

## The slice

WordPress only, the ecosystem a field from the start:

1. The schema and its migrations.
2. Ingest: given `(ecosystem, kind, slug, version)`, fetch the release
   archive, stream every entry through BLAKE3, SHA-256 and MD5, store
   the blobs and the archive, cross-check against the published
   checksums where they exist.
3. The manifest endpoints: one manifest, and a bundle for a list of
   releases, misses queued and answered `pending`.
4. A lookup by digest, JSON.
5. Fixtures: a handful of small real archives with their checksum
   JSON, so ingest and the endpoints run offline in `cargo test`.

The visible gain: wp-scanner's `--fetch` can point at the service, and
themes become verifiable.

Not in phase 1: the allow-file export (phase 2, built: see "Phase 2"
below), malware verdicts, the web UI, diffs, signing, pre-warming,
noise learning, platform overlays, fleet observations.

## Sketch, to be scoped

Everything below is proposed, not agreed.

### Workspace

```
Cargo.toml              the workspace and the server package
src/                    the server: knownfiles
model/                  knownfiles-model
migrations/             sqlx migrations
sql/                    queries shared across modules
tests/fixtures/         archives and checksum JSON
```

- **`knownfiles-model`**: `Ecosystem`, `Kind`, the release key and its
  validation (what makes a plain slug and version), `Digests`, the
  manifest text format (parse and write), the bundle format. No I/O,
  no async, few dependencies: `strum`, `serde`.
- **`knownfiles`**: subcommands `serve`, `ingest` (one release, from
  the upstream or from a local archive), `migrate`, `token` (add,
  list, revoke).

Dependencies of the server: `tokio`, `axum`, `sqlx` (postgres),
`reqwest` (the server may carry TLS; the scanners still may not),
`zip`, `blake3`, `sha2`, `md-5`, `zstd`, `clap`, `serde`, `strum`,
`tracing`.

### Schema

```sql
CREATE TYPE ecosystem AS ENUM ('wordpress', 'joomla', 'drupal', 'composer', 'app');
CREATE TYPE fetch_state AS ENUM ('pending', 'fetching', 'done', 'unpublished', 'failed');

-- One row per distinct content the service has read.
CREATE TABLE blob (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    blake3      bytea NOT NULL UNIQUE CHECK (octet_length(blake3) = 32),
    sha256      bytea NOT NULL CHECK (octet_length(sha256) = 32),
    md5         bytea NOT NULL CHECK (octet_length(md5) = 16),
    size        bigint NOT NULL CHECK (size >= 0),
    stored      boolean NOT NULL DEFAULT false,
    first_seen  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX blob_sha256 ON blob (sha256);
CREATE INDEX blob_md5 ON blob (md5);

-- A thing that has releases: WordPress core, one plugin, one theme.
CREATE TABLE component (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    ecosystem   ecosystem NOT NULL,
    kind        text NOT NULL,
    slug        text NOT NULL,
    UNIQUE (ecosystem, kind, slug)
);

-- One release as one upstream published it. A re-released tag is a new revision.
CREATE TABLE release (
    id              bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    component_id    bigint NOT NULL REFERENCES component (id),
    version         text NOT NULL,
    variant         text NOT NULL DEFAULT '',
    revision        integer NOT NULL DEFAULT 1,
    source          text NOT NULL,
    archive_blake3  bytea NOT NULL,
    archive_size    bigint NOT NULL,
    file_count      integer NOT NULL,
    ingested_at     timestamptz NOT NULL DEFAULT now(),
    UNIQUE (component_id, version, variant, revision)
);

CREATE TABLE path (
    id      bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    path    text NOT NULL UNIQUE
);

CREATE TABLE release_file (
    release_id  bigint NOT NULL REFERENCES release (id) ON DELETE CASCADE,
    path_id     bigint NOT NULL REFERENCES path (id),
    blob_id     bigint NOT NULL REFERENCES blob (id),
    PRIMARY KEY (release_id, path_id)
);
CREATE INDEX release_file_blob ON release_file (blob_id);

-- What has been asked for: the queue, and the negative cache.
CREATE TABLE fetch_job (
    id              bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    ecosystem       ecosystem NOT NULL,
    kind            text NOT NULL,
    slug            text NOT NULL,
    version         text NOT NULL,
    variant         text NOT NULL DEFAULT '',
    state           fetch_state NOT NULL DEFAULT 'pending',
    attempts        integer NOT NULL DEFAULT 0,
    next_try        timestamptz NOT NULL DEFAULT now(),
    last_error      text,
    first_asked     timestamptz NOT NULL DEFAULT now(),
    last_asked      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (ecosystem, kind, slug, version, variant)
);

CREATE TABLE api_token (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    label       text NOT NULL UNIQUE,
    token_hash  bytea NOT NULL UNIQUE,
    created_at  timestamptz NOT NULL DEFAULT now(),
    revoked_at  timestamptz
);
```

**As built** (`migrations/0001_releases.sql`), the first migration
differs from the sketch above in this:

- It holds `blob`, `component`, `release`, `path` and `release_file`
  only. `fetch_job` came with step C (`migrations/0002_fetch.sql`,
  as sketched, with an index on the jobs that are due); `api_token`
  came with step D (`migrations/0003_tokens.sql`): as sketched, with
  `last_used_at` besides, and a label unique among the tokens in use
  only, so a revoked token stays as its record and its label can be
  given a new one.
- The second migration also gives `release` the verdict of the
  cross-check: `checked` (`unchecked`, `matched`, `subset`,
  `differed`, `unpublished`), `check_note` and `checked_at`.
- `release` records the archive it was read from: `archive_name`,
  `archive_format`, the digests upstreams publish (`archive_sha256`,
  `archive_sha1`, `archive_md5`) beside `archive_blake3`, and
  `archive_root`, the leading directory the paths are stored without.
  `skipped_count` counts the entries that are no files of the release
  (links, names that cannot be a path).
- Slugs, versions, variants and paths are `COLLATE "C"`.
- `release_file` has an index on `path_id` as well.
- A revision is made by content: the same archive under the same key
  is recorded once, a different archive under that key is its next
  revision.

The choices in it worth a second look:

- **A blob needs its content.** All three digests are `NOT NULL`, so a
  release known only from published checksums (no archive to be had)
  cannot be stored. If such releases turn out to matter (closed
  plugins whose zips are gone but whose checksum JSON remains), the
  digests become nullable and the identity rule changes. Depends on
  the source research below.
- **Paths are a table of their own.** The same paths repeat across the
  versions of a component, `release_file` is the table with tens of
  millions of rows, and three integers per row keep it and its indexes
  small. It also makes "where does this path occur" an index lookup.
- **Paths are `text`.** An archive entry whose name is not UTF-8 is
  recorded as a warning on the ingest and left out. `bytea` would hold
  anything, at the price of every query and every manifest line.
- **`kind` is `text`, `ecosystem` an enum type.** The kinds differ per
  ecosystem (Joomla has eight or so); the model crate's enums validate
  the pair, the database does not.
- **A core is kind `core` under its ecosystem's own name as slug**:
  `wordpress/core/wordpress`, as wp-scanner files it, and
  `joomla/core/joomla`, `drupal/core/drupal` after it. Other systems
  name WordPress core differently (type `wordpress`, slug `core`, in
  the vulnerability data that may be incorporated later); the model
  crate holds that mapping in one place.
- **WordPress slugs are lowercase.** wordpress.org's always are, and a
  directory found as `Avada` is the same product as `avada`
  everywhere else in the ecosystem's tooling. The model crate's key
  lowercases a WordPress slug when it is made, so the database only
  ever sees one form and needs no case-insensitive index. Other
  ecosystems keep their slugs as given until their own rules are
  known.
- **`variant`** is the locale for a localized core build, empty
  otherwise.
- **The ecosystems go past the two CMSes from the start**, because the
  existing archive does (see "The existing archive"): Drupal, Composer
  packages (slug `vendor/package`, kind `package`) and `app` for
  standalone applications and libraries that belong to no ecosystem
  (a forum, a file manager, a thumbnail script).
- **`fetch_job` is separate from `release`**, so that `release` only
  ever holds what was really ingested, and whatever a host's faked
  header asks for lands in the queue and its negative cache instead.
- **`stored`** says the content is in the blob store, so contents can
  be left out per source (premium uploads) without a second table.
- **Trust tiers, verdicts and revocation are not here yet.** Each is
  a column or a small table added by its own migration when its phase
  comes.
- **Vulnerabilities are not here yet either**, and nothing above is in
  their way. When they come: they attach to `component`; their key is
  an id of this database's own plus `(source, source_id)`, since one
  feed's integer does not survive a second feed; and because an
  advisory is a version range and a release an exact version, the
  link from an advisory to the releases it covers is computed with a
  lenient version comparison when either side is ingested, not joined
  in SQL.

### The blob store

A trait with `put(digest, reader)`, `get(digest)`, `has(digest)`. The
directory implementation writes `blobs/ab/cd/<blake3>.zst` and
`archives/ab/cd/<blake3>.zip` under one root, through a temporary file
and a rename. Archives are kept as fetched, so everything is
re-derivable.

### Ingest

- The archive is fetched to a temporary file, never unpacked to disk:
  entries are read one at a time into the three hashers and the store,
  on the blocking pool.
- Zip and gzipped tar are both read: the existing archive is about
  two thirds zip, one third `.tar.gz`. One entry iterator over the
  two, so everything after it is format-blind.
- Limits per archive: entry count, total uncompressed size, one
  entry's size, compression ratio. Past a limit the job fails with the
  reason.
- The leading directory of a plugin or theme zip (`akismet/`) is
  stripped, so paths are relative to the component, as in wp-scanner's
  manifests; core's `wordpress/` likewise.
- Where the upstream publishes checksums, they are compared with what
  the archive gave. A disagreement is recorded on the job and does not
  stop the ingest: wordpress.org lists several digests for a path when
  a tag was re-released.
- One transaction per release: blobs, paths, the release and its
  files, the job's state.
- The worker inside `serve` takes jobs with
  `FOR UPDATE SKIP LOCKED`, a few at a time, with a delay between
  requests to one upstream and a backoff on failure.

**As built** (step C: `src/upstream.rs`, `src/fetch.rs`,
`src/queue.rs`, `src/check.rs`):

- **wordpress.org is the one upstream so far**: core (a locale's
  build as the variant), plugins and themes. The base URLs are in the
  configuration (`fetch:`), for a mirror or a test, as are the
  `User-Agent` and the pause between requests (two seconds).
- **The queue.** `knownfiles queue add` asks for a release, `queue
  run` fetches what is due and stops, `queue list` shows what is not
  done. `serve` will run the same worker without stopping. A job is
  taken with `FOR UPDATE SKIP LOCKED` and held for thirty minutes; one
  whose worker died comes due again by itself. A 404 for the archive
  makes the job `unpublished`, and it stays so: the negative cache. A
  failure waits one minute, then four times longer each time, and the
  fifth is the last (`failed`). Asking again for a release that is
  known in either way queues nothing.
- **Trying again is the operator's word.** `knownfiles queue retry`
  with a release makes its job due again, from its first attempt, if
  it was given up on or found not published (a release asked for
  before its archive was up); `queue retry --failed` does so for
  every job that was given up on, which is what follows an upstream's
  outage that outlasted the five attempts (about an hour and a half).
  A running server's worker takes them up within its idle poll.
  Nothing comes due again by itself: a client asking does not retry.
- **`knownfiles ingest` without `--file`** fetches one release the
  same way, without the queue.
- **The cross-check.** After a release is recorded, its files are
  compared from the database with the checksums published for it
  (plugins: MD5 and SHA-256, several per path where a tag was
  re-released; core: MD5). It matches only with the same paths and
  listed contents; a file the upstream does not list is a difference.
  The note names how many differ, are missing and are not listed,
  with a few paths of each. Themes have no published checksums and
  stay `unchecked`. `knownfiles check` does the same for every
  unchecked release, which is how the imported ones are settled;
  `--again` also takes those that did not match.
- **A subset is not a difference.** A release whose every file is as
  listed, but which lacks files the upstream lists, is `subset`:
  wordpress.org's lists are often made from more than the zip holds
  (build and CI files, sources). Of the 513 imported WordPress
  releases, 460 matched on 2026-11-17 and 47 plugin releases did not:
  some twenty of them subsets, eleven with only readme or changelog
  text changed, five with unlisted files, ten with other contents.
  Six cores before 3.6 have no published checksums.
- **The limits per archive** (`src/archive.rs`, `ingest:` in the
  configuration): its entries (100,000), what its files unpack to
  together (2 GiB) and one of them does (256 MiB), and how many times
  its own size it unpacks to (100, not held against an archive that
  unpacks to 32 MiB or less). Several times the largest release in
  the development database (25,409 entries, 245 MiB, a file of
  22 MiB, a ratio of 9.6). The reading stops at the limit, counted on
  what really comes out of the archive, not on what its headers say;
  a tar is counted as a stream too, since an entry nobody reads is
  inflated all the same. A fetched archive past a limit is given up
  on at its first attempt (the same archive would be past it again),
  with the limit as the job's error; raise the limit and `queue
  retry` it. `ingest --file` and `import` are held to the same
  limits, `sidecar` to none. Contents stored before the limit was met
  stay in the store, named by nothing. A zip's directory is read
  whole before its entries can be counted: the fetch's 1 GiB cap is
  what bounds that.
- **Not built:** core's `.md5`/`.sha1` files for the zip itself, and
  no identification of a fetched archive's contents against its key
  beyond the leading directory.

### The existing archive

The malware scanner's vendor corpus already has its release archives
kept in one directory: 739 files, 3.0 GB (2026-11-15), as

- `wp-core/wordpress-<version>.zip` (52),
- `wp-plugins/<slug>.<version>.zip` (460, wordpress.org's own naming),
- `wp-themes/` (empty),
- `composer/<vendor>-<package>.<version>.tar.gz` (220),
- `drupal/` (Drupal 7 core, drush) and `apps/` (elFinder, Moodle, SMF,
  timthumb, Zenphoto) as `<name>-<version>.tar.gz`.

`knownfiles sidecar PATH...` (built) writes
`<archive>.manifest.json` beside each archive: the archive's own
digests (md5, sha1, sha256, sha512, blake3) and, per file, the path as
the archive has it, the size, md5, sha256 and blake3; links and other
entries listed apart. With those, what an archive holds is readable
without opening it. Over this archive: 479,141 files, 9.1 GB unpacked,
of which 259,987 distinct contents in 5.0 GB; the manifests are
159 MB.

`knownfiles import DIR` (built) reads such a tree into the database
and the store: the first real data, and the test of ingest before any
fetching exists. It reads the archives themselves, not the manifests
beside them (the whole collection takes some twenty seconds), and
passes over an archive a release was read from already. A trial over
this archive into the test database: 727 releases of 323 components,
476,782 files on 218,994 distinct paths, 258,506 contents (4.7 GB,
2.1 GB in the store), each release equal to its manifest; the
database is 212 MB. Twelve archives were refused then, when the key
was read off the file name alone: nine Composer packages whose
`composer.json` gives another name than the file (renamed since:
`guzzle/guzzle`, `rhumsaa/uuid`, `endroid/qrcode`; or filed as
`phpseclib-<version>`), drush under `drupal/`, and two plugin zips not
named `<slug>.<version>.zip`. What it has to decide per file:

- **The key, from the archive itself** (`src/identify.rs`). A release
  says what it is: WordPress core in `wp-includes/version.php` (its
  locale too), Drupal core in `core/lib/Drupal.php` or
  `includes/bootstrap.inc`, a plugin in the header of its main file
  and a theme in `style.css` (the slug is the archive's directory), a
  Composer package in `composer.json` (the version from there, from
  the file name after the package's name, or last from a directory
  `<package>-<version>`). The file name is a second witness: where it
  gives a version as well, the two must agree, or the archive is
  refused. The section it is filed in is the hint between two
  readings (a plugin with a `composer.json`); a hint the contents do
  not bear out falls back on the upstream's naming of the file
  (`<slug>.<version>`, `wordpress-<version>`, `drupal-<version>`), and
  then on whatever else the archive says it is, so a package filed
  under `drupal/` is still a package. `apps/` has no marker: it stays
  `<name>-<version>` by file name. Joomla has no reading yet.
- **A header against a file name.** Over this archive nine plugin
  zips are refused this way (`w3-total-cache.1.2.zip` says 2.10.6
  inside, `wordpress-seo.28.4.zip` says 28.5-RC2, `megamenu.3.10.7.zip`
  says 3.10.7.1, and six more). Checked against wordpress.org's
  checksums on 2026-11-17: there is no w3-total-cache 1.2, the
  wordpress-seo zip differs from the published 28.4 in 103 of 1,964
  files, megamenu's in 5 of 149. These are not the releases their
  names say; step C's cross-check is what settles such a case. The nine
  went into the development database under their file names before
  this was built; on 2026-11-17 they were removed from it, from the
  store and from the archive directory, which leaves 730 releases.
- **The leading directory.** A WordPress archive's must be the
  component's own (`akismet/`, core's `wordpress/`) and is stripped;
  four plugin zips here have none and are taken as they are. Any
  other ecosystem's single leading directory is the archive's
  wrapping, whatever its name, and is stripped.
- **The source.** These were fetched from the official hosts, but
  nothing in the file says so; they go in as `source = 'import'`, and
  the cross-check against published checksums, where there are any,
  is what can promote them later.

### API

All under `/v1`, a bearer token on every request, TLS terminated in
front of the service (a reverse proxy) unless it turns out simpler to
do in-process.

- **`GET /v1/manifest/{ecosystem}/{kind}/{slug}/{version}`**: the
  manifest as text. `200` with the manifest, `202` when the fetch is
  queued or running, `404` when the upstream has no such release.
  `?format=1` is wp-scanner's existing format (path, md5, sha256);
  the default adds the BLAKE3 column and the size.
- **`POST /v1/manifests`**: a body of
  `ecosystem<TAB>kind<TAB>slug<TAB>version` lines; the answer is one
  stream, a status line per release followed by its manifest when
  there is one. A release the caller already has is skipped by an
  optional fifth column, the digest of the manifest it holds.
- **`GET /v1/digest/{hex}`**: the blob's digests and size, and the
  releases and paths it occurs in, capped. The length tells MD5 from
  the others but not SHA-256 from BLAKE3 (both 64 hex digits), so a
  64-digit lookup tries both columns unless `?algo=` names one.
- **`GET /v1/health`**: no token.

**As built** (step D: `src/serve.rs`, `src/lookup.rs`, `src/token.rs`;
the wire formats in the model crate's `bundle` and `lookup`):

- **`knownfiles serve`** listens on `serve.listen` (default
  `127.0.0.1:8437`), plain HTTP: TLS is a reverse proxy's in front of
  it. One line per request goes to standard error: the client's label,
  the request, the status, the time. SIGTERM or SIGINT stops it; the
  worker ends the job it holds first, within twenty seconds.
- **Tokens.** `knownfiles token add LABEL` prints a token once
  (`kf_` and 64 hex digits); the database keeps its SHA-256. `token
  list` shows every label with when it was made, last used (noted at
  most once a minute) and revoked; `token revoke LABEL` ends it. A
  request carries it as `Authorization: Bearer`, and gets a 401
  without one in use.
- **`GET /v1/manifest?ecosystem=&kind=&slug=&version=[&variant=][&format=]`**:
  the key as query parameters, as "Sources" found it has to be. `200`
  with the manifest (format 2 unless `format=1`), and the headers
  `X-Knownfiles-Revision` and `X-Knownfiles-Checked`. Otherwise the
  body is one word: `202 pending` (queued by this very request, or
  being fetched), `404 unpublished` (the upstream has no such
  release), `404 unknown` (not here, and no upstream to ask), `502
  failed` (fetching was given up on). A key that is none is a `400`.
- **Which revision is served.** Of the archives seen under one name,
  the one that stands best against the upstream's checksums (matched,
  then subset, then unchecked or without published checksums, then
  differed), and of equals the newest. So a refetched release
  replaces the stale import it differed from, and a doubtful archive
  imported later does not displace one that matched.
- **The source a manifest names.** A WordPress release that matched
  (or is a subset) is served as `source=wordpress.org` even if its
  archive was imported: that is the promotion "The existing archive"
  speaks of, done where the manifest is written, not in the database.
- **`POST /v1/manifests[?format=]`**: the body is a key's line per
  release (`ReleaseKey::to_line`, the variant as an optional fifth
  field), 5,000 at most. The answer is a text stream:

  ```
  # knownfiles bundle 1
  release<TAB>status<TAB>lines<TAB>revision<TAB>verdict<TAB>the key's fields
  ...that many lines: the manifest, its header first...
  end<TAB>the number of releases
  ```

  in the order asked, status one of `found`, `pending`, `unpublished`,
  `unknown`, `failed`; revision and verdict are `-` unless found. The
  last line is how a reader knows the answer was not cut short. The
  model crate writes and parses both sides (`bundle::request`,
  `bundle::parse`). Not built: the column for the digest of a manifest
  the caller already holds.
- **`GET /v1/digest/{hex}[?algo=][&limit=]`**: JSON, `Lookup` in the
  model crate: the contents the digest names (a list: an MD5 may name
  two, and 64 digits are looked up as SHA-256 and as BLAKE3 unless
  `algo` says which), each with its three digests, its size, how many
  files of releases are it, and the first `limit` of them (100 unless
  given, 1,000 at most) with key, revision, source, verdict and path.
  `404` with an empty list for a digest that is not known.
- **The worker** runs inside `serve`: woken when a request queues
  something, and looking every thirty seconds besides, for retries
  coming due. The pause between fetches is `fetch.delay_seconds`, as
  for `queue run`.
- **Tried on the development database** (2026-11-17, 750 releases): a
  1,964-file plugin manifest in 50 ms, a bundle of three releases
  (637 KB) in 47 ms, a digest in 5 to 20 ms; a core that was not there
  (6.4.3) was queued by the request, fetched and served matched a few
  seconds later.

### Configuration

`config.yaml` (git-ignored already): the database URL, the store's
root, the listen address, the ingest limits and delays. Tokens live in
the database, hashed. `config.example.yaml` spells every key out with
its default, and `docs/deploy.md` has what a host running the service
needs around it.

### Tests

- Model crate: plain unit tests.
- Server: against a local PostgreSQL, two databases. `knownfiles` is
  the development database, filled from real archives; its dump is
  the seed of the production one. `knownfiles-test` belongs to the
  tests: they run when `KNOWNFILES_TEST_DATABASE_URL` names it and
  are skipped otherwise, and they may empty it at will. Ingest tests
  read the fixture
  archives from disk and serve them from an in-process HTTP stub, so
  nothing reaches the network.
- Queries are runtime-checked statics and `sql/` files, not `query!`
  macros, so the build needs no database.

### Order of work

- **A** (built): the workspace split; the model crate (keys, digests, the
  manifest format in both versions, with wp-scanner's fixtures).
- **B** (built): migrations, the blob store, `ingest` from a local
  archive, `import` over the existing archive directory. The
  development database was filled from the archive directory on
  2026-11-17 (739 releases: the twelve refused archives above were
  renamed to the expected shape and went in on the second run).
- **C** (built): fetching from wordpress.org, the checksum
  cross-check, the job queue and the worker.
- **D** (built): `serve`: tokens, the manifest endpoints, the digest
  lookup, the worker running beside them.
- **E** (built, in wp-scanner's repository): `--fetch --service URL`
  asks the service for the manifests its cache lacks, in bundles of
  250, through curl with the token on curl's standard input. It
  depends on the model crate for the key and the bundle. Tried on
  2026-11-17 against a service on the test database: a 6.4.6 install
  with Akismet, Yoast SEO and the three bundled themes was all
  pending on the first run, and on the second, twenty polls of the
  queue later, verified in full, the themes too, with two planted
  files reported.
- **After E** (built, 2026-11-17): what the five steps left loose.
  Here: `queue retry`, the limits per archive, `docs/deploy.md`. In
  wp-scanner: `--service-wait` (ask again for what the service is
  still fetching), a run without a cache directory, `--refresh`, and
  the hash mode (`--verify=hash`), which is the first use of the
  digests a manifest carries. Tried together against a service on the
  test database: a 7.1 install scanned with `--verify=hash --fetch
  --service-wait 120` and no cache waited 28 seconds for five
  releases the service fetched meanwhile, and reported a line
  appended to `wp-includes/load.php` and a file added to a plugin.

## Phase 2: the digest export

Built 2026-11-17 (`src/export.rs`, `model/src/list.rs`). The malware
scanner's allowlist is a set of BLAKE3 digests of whole files, and
every content here has one, so the list is a query. The allowlist's
own file format stays the scanner's: this service writes the digests
as text, and the scanner's builder takes that text beside the trees it
hashes itself.

- **`knownfiles digests [--out FILE]`** writes the BLAKE3 of every
  content the releases hold, each once, ascending. `--ecosystem` and
  `--kind` (repeatable) narrow the releases, for a list per corpus.
  With `--out` the file is written beside its name and renamed, whole
  or not at all. The last line on standard error says how many digests
  of how many releases.
- **The digest list** (the model crate's `list`): a first line
  `# knownfiles digests 1 blake3`, a digest per line in lowercase hex,
  a last line `# end <count>`. Ascending hex is ascending bytes, so a
  reader that wants a sorted array has one. A list without its last
  line, or with another count, is cut short and is not a list.
- **A release that differed is left out.** A release whose files
  differed from the checksums its upstream publishes holds, beyond
  the published, exactly what nothing vouches for; `--with-differed`
  takes them too. A content such a release shares with one that did
  not differ is on the list through that one. Releases with nothing
  to be held against (themes, old cores, everything that is not
  WordPress) are on it: they are archives somebody chose to import,
  or wordpress.org's own.
- **The scanner's side**: `zoner-malware-scan --hash-list FILE...`,
  with or instead of `--hash-tree DIR...`, into one `--allowlist-out`.
  It holds a list in this form to its header and count, and refuses
  one of another algorithm: a SHA-256 is 64 hex digits too.
- **Measured on the development database** (751 releases, 258,947
  contents): 243,347 digests of 725 releases in 1.4 seconds; the 26
  that differed hold 15,600 contents nothing else has. The scanner's
  list over the unpacked corpus (`--hash-tree`, 479,612 files) has
  313,011 digests. 252,501 are common to both; 6,446 are only here
  (releases fetched or imported since the corpus was unpacked); and
  60,510 are only in the corpus: PrestaShop, Joomla, MODX and Grav
  (some 46,000 between them), premium plugins, loose files, none of
  which has an archive in the archive directory. Built from both, the
  list has 319,454.
- **So the unpacked corpus is not yet done without.** What it would
  take: the archives of those systems imported (`ingest --file`, or
  an upstream for them), and the premium components likewise.
- **Not built:** an endpoint serving the list (the report store
  serves the merged allowlist to the fleet; this export feeds its
  input), a subset per host or platform, and a mark that keeps a
  shipped but dangerous file (a file manager, a database tool) off
  the list.

Who can put a content on the list is a question this raises: any
client with a token can have a wordpress.org release fetched by asking
for it, and its files are then exported. They are wordpress.org's
bytes and no others, and the allowlist skips content detection only,
but it is one more reason for the mark above.

## Sources

Checked by fetching on 2026-11-15, unless a line says otherwise. This
replaces the unverified notes in `ideas.md`.

### wordpress.org

- **Archives.**
  `https://downloads.wordpress.org/plugin/<slug>.<version>.zip`,
  `https://downloads.wordpress.org/theme/<slug>.<version>.zip`,
  `https://downloads.wordpress.org/release/wordpress-<version>.zip`
  and, localized,
  `https://downloads.wordpress.org/release/<locale>/wordpress-<version>.zip`.
  `<slug>.zip` without a version is trunk and is never fetched. Core
  zips have `.md5` and `.sha1` sidecars; plugin and theme zips were
  not checked for them.
- **Per-file checksums.** Plugins:
  `https://downloads.wordpress.org/plugin-checksums/<slug>/<version>.json`
  (md5 and sha256). Core:
  `https://api.wordpress.org/core/checksums/1.0/?version=<v>&locale=<l>`
  (md5). Themes: nothing, the URL one would guess is a 404.
- **The locale is part of a core release.** 6.4.3 has 2,961 files as
  `en_US` and 3,036 as `fi` (the language files), and
  `wp-includes/version.php` differs. That is what `variant` is for.
- **Version lists.**
  `https://api.wordpress.org/plugins/info/1.2/?action=plugin_information&request[slug]=<slug>&request[fields][versions]=1`
  and the same under `themes/info/1.2` with `theme_information`: a
  map of version to zip URL. Core:
  `https://api.wordpress.org/core/stable-check/1.0/`, every version
  with `latest`, `outdated` or `insecure`.
- **Closed plugins keep their files.** The info API answers
  `{"error":"closed", ...}` with a date and a reason and no versions,
  but the zips and the checksum JSON of two closed plugins were still
  served, and `https://plugins.svn.wordpress.org/<slug>/tags/` still
  lists the tags. A zip can outlive its tag. Only a slug that never
  existed gives a 404 for the zip.
- **Language packs.**
  `https://api.wordpress.org/translations/{core,plugins,themes}/1.0/`
  with `version` and, for the latter two, `slug`; the packages are at
  `https://downloads.wordpress.org/translation/core/<version>/<locale>.zip`
  and `.../translation/plugin/<slug>/<version>/<locale>.zip`.
- **Rate limits.** No published policy found, no rate-limit headers,
  `robots.txt` on the API host disallows everything. The fetcher is
  slow and identifies itself.

### Joomla

- **Core archives.**
  `https://update.joomla.org/releases/<version>/Joomla_<version>-Stable-Full_Package.zip`
  (also on GitHub's release page and behind downloads.joomla.org).
  `Full_Package` is the complete install; `Update_Package` and the
  3.x patch packages are not ingested.
- **Core versions and archive digests.**
  `https://downloads.joomla.org/api/v1/releases/cms/` lists every
  release; `https://downloads.joomla.org/api/v1/signatures/cms/<x-y-z>`
  (dashes, not dots) gives md5 to sha512 per archive.
- **No per-file checksums for core** were found anywhere. The archive
  is the only source, which is what ingest does anyway.
- **The core version on disk** is in `libraries/src/Version.php`
  (3.8 and later; `MAJOR_VERSION`, `MINOR_VERSION`, `PATCH_VERSION`)
  or `libraries/cms/version/version.php` (before; `RELEASE` and
  `DEV_LEVEL`), and in `administrator/manifests/files/joomla.xml`.
  A scanner's concern, noted here for whoever writes one.
- **Extensions** come in eight types: component, module, plugin,
  template, library, language, package, file. Joomla identifies an
  installed one by type, element, folder (the plugin group) and
  client (site or administrator); the XML manifest carries the type,
  the version and the rest.
- **No central host for third-party extensions.** The extensions
  directory links out; the vendors host the archives. An extension's
  manifest may name an update server, whose XML gives download URLs
  and optionally sha256, sha384 or sha512 of the archive, usually for
  the latest version only.
- **Core language packs** are listed per major at
  `https://update.joomla.org/language/translationlist_<major>.xml`,
  with four-part versions (the core version and a pack revision) and
  archive digests; the download URLs are irregular and are taken from
  the XML.

### What this does to the sketch

- **The release key holds**, with the slug carrying what Joomla needs:
  `com_x` for a component, `<group>/<element>` for a plugin,
  `site/mod_x` or `administrator/mod_x` for a module and likewise for
  a template, `pkg_x` for a package. Composer's `vendor/package` has a
  slash as well, so a slug is not one URL path segment: the manifest
  endpoint takes the key as query parameters instead of the path
  shown above.
- **A blob may keep requiring its content.** Closed plugins keep both
  zips and checksums, so a release known from checksums alone is not
  a case worth a nullable identity.
- **A Joomla archive is not laid out as it installs.** A component's
  files end up under `components/`, `administrator/components/`,
  `media/` and `language/`, as its manifest directs, and a package
  holds several extensions. `release_file` stores the paths as the
  archive has them; mapping them to install paths is a step per
  ecosystem, needed before a Joomla install can be compared, and not
  part of phase 1. WordPress needs only the leading directory
  stripped.
- **Third-party Joomla extensions will mostly arrive by upload** or
  from update servers seen in the fleet, not from a crawl. Core and
  its language packs can be fetched like WordPress's.

## Open

- TLS in front of the service or in it: built as in front (plain
  HTTP on this host only; `docs/deploy.md` has a proxy for it), which
  can still change.
- Whether a job that was given up on, or a release found not
  published, should come due again by itself after a time. Built as
  the operator's command only (`queue retry`).
- Non-UTF-8 archive paths: left out with a warning, as proposed, or
  kept.
- How Joomla archive paths map to install paths (see "Sources");
  after phase 1.
- The bundle answer is as wp-scanner reads it since step E. It asks
  for format 1 and keeps neither the revision nor the verdict; its
  hash mode compares by SHA-256 and MD5, which format 1 carries.

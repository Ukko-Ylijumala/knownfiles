# knownfiles

A central database of what vendors ship: every release of a CMS core,
plugin, theme or package, with every file it holds, that file's size
and its BLAKE3, SHA-256 and MD5, and the contents themselves. Scanners
on the hosts ask it over an HTTP API instead of keeping caches of their
own: [wp-scanner](https://github.com/Ukko-Ylijumala/wp-scanner) fetches
the manifests it verifies installs against, and a malware scanner's
allowlist of known files is built from the digests it exports.

A release the service has not read yet is fetched from its upstream
when a client first asks for it, and checked against the checksums the
upstream publishes. A digest can be looked up the other way too: which
releases, at which paths, hold this file.

> [!WARNING]
> **Work in progress.** Phase 1 (the schema, ingest, the fetch queue,
> the API and wp-scanner's use of it) and phase 2 (the digest export)
> are built and run against a development database of some 750
> releases; nothing runs in production yet. wordpress.org is the only
> upstream so far; other ecosystems go in from local archives. The plan
> is in [`docs/plan.md`](docs/plan.md), the background and the ideas
> not yet agreed in [`docs/ideas.md`](docs/ideas.md), and running the
> service in [`docs/deploy.md`](docs/deploy.md). Linux and PostgreSQL.

## What it holds

A release is named by its key: `ecosystem kind slug version`, and a
variant for a localized build (a WordPress core's locale).

- **Ecosystems**: `wordpress`, `joomla`, `drupal`, `composer`, `app`.
- **Kinds**: `core`, `plugin`, `theme`, `component`, `module`,
  `template`, `library`, `language`, `package`, `file`.

PostgreSQL holds the releases, their files (path, size, digests) and
the fetch queue; the contents and the archives are files under one
directory, named by their BLAKE3, the contents zstd-compressed. The
archives are kept as fetched, so everything in the database can be
derived again from the store.

Each release carries a verdict against its upstream's published
checksums: `matched`, `subset` (every file as listed, but the list
names files the archive does not have, as wordpress.org's often do),
`differed`, `unpublished` where the upstream lists none for this
release (cores before 3.6), or `unchecked` where it has not been held
against anything, or nothing publishes checksums for its kind (themes,
everything not from wordpress.org). Where one name
has been seen with more than one archive, the one that stands best is
served.

## The API

All under `/v1`, plain HTTP on `127.0.0.1:8437` behind a reverse proxy
that carries the TLS, and a bearer token on every request but the
health check.

| Request | Answer |
|---|---|
| `GET /v1/manifest?ecosystem=&kind=&slug=&version=[&variant=][&format=1]` | One release's manifest as text. `202 pending` when it is being fetched (this request may have queued it), `404 unpublished` when the upstream has no such release, `404 unknown` when there is no upstream to ask, `502 failed` when fetching it was given up on. |
| `POST /v1/manifests[?format=1]` | A bundle: a key's line per release in the body (tab-separated, 5,000 at most), the answer one text stream with a status line per release followed by its manifest when found, and an end line with the count. |
| `GET /v1/digest/{hex}[?algo=][&limit=]` | JSON: the contents an MD5, SHA-256 or BLAKE3 names, with their digests, size, and the releases and paths they occur in. |
| `GET /v1/health` | `ok` when the database answers; no token. |

A manifest is a header line naming the format and the source, then a
tab-separated line per file, the path relative to the component:

- format 2 (the default): `path`, `size`, `blake3`, `sha256`, `md5`;
- format 1, wp-scanner's own: `path`, `md5`, `sha256`.

`-` stands for what the source does not give, and a path the upstream
re-released under the same version may carry several digests, comma
separated.

## The command line

```
knownfiles [-c FILE] <command>
```

The configuration is the file `-c` names, else `config.yaml` in the
current directory if there is one, else `/etc/knownfiles/config.yaml`
(where the package installs it); [`config.example.yaml`](config.example.yaml) has
every key with its default.

| Command | What it does |
|---|---|
| `serve` | The API, and the fetch worker beside it |
| `migrate` | Brings the database's schema up to date; `serve` never does |
| `token add LABEL` / `list` / `revoke LABEL` | The clients' tokens: a token is printed once, only its SHA-256 is kept |
| `ingest ECOSYSTEM KIND SLUG VERSION [--variant LOCALE] [--file ARCHIVE]` | Reads one release, from its upstream or from a local archive |
| `import DIR` | Reads a directory of release archives (`wp-core/`, `wp-plugins/`, `wp-themes/`, `composer/`, `drupal/`, `apps/`), the key of each read from the archive itself |
| `queue add KEY` / `list` / `run` / `retry [KEY \| --failed]` | The releases asked of the upstreams: ask for one, see what is not done, fetch what is due and stop, make due again what was given up on (`retry --failed` for all of them) |
| `check [--again]` | Holds every unchecked release against its upstream's checksums; `--again` also those that differed |
| `digests [--out FILE] [--ecosystem E]… [--kind K]… [--with-differed]` | The BLAKE3 of every content the releases hold, ascending, one per line between a header and a count: the input of an allowlist. Releases that differed from their upstream are left out unless asked for |
| `sidecar PATH… [--force] [--compact]` | Writes `<archive>.manifest.json` beside each release archive: its files, sizes and digests, readable without opening it. Needs no database |

Archives are zip or gzipped tar, read entry by entry and never unpacked
to disk, and held to limits (entries, unpacked size in all and per
file, compression ratio) set under `ingest:` in the configuration.

## Getting started

Against a local PostgreSQL (16 is what it is built against), over its
socket as yourself:

```
createdb knownfiles
cp config.example.yaml config.yaml       # set database.url and store.root
cargo build --release
target/release/knownfiles migrate
target/release/knownfiles ingest wordpress plugin akismet 5.3
target/release/knownfiles token add laptop
target/release/knownfiles serve
```

and from another terminal:

```
curl -H "Authorization: Bearer kf_…" \
    'http://127.0.0.1:8437/v1/manifest?ecosystem=wordpress&kind=plugin&slug=akismet&version=5.3'
```

A host serving other hosts needs an account of its own, a systemd unit
and a TLS proxy in front. The Debian package makes the first two, the
PostgreSQL role and database, and migrates it on every upgrade:
[`docs/deploy.md`](docs/deploy.md) has what it does, the same by hand,
the proxy, and what tending the queue looks like.

## The model crate

`knownfiles-model` (in [`model/`](model)) is what the server and its
clients share: the ecosystems and kinds, the release key and its
validation, the digests, the manifest formats, the bundle, the digest
lookup and the digest list, each written and parsed on both sides. It
has no I/O, no async and no TLS, so a scanner built for musl can
depend on it alone:

```toml
[dependencies.knownfiles-model]
git = "https://github.com/Ukko-Ylijumala/knownfiles"
version = "0.2.5"
```

With the feature `wporg` it also knows wordpress.org as an upstream,
short of the request: where a release's archive and its published
checksums are (`wporg::Urls`), and the checksum JSON read into a
manifest (`wporg::checksums`). The server and wp-scanner both read it
through this; it pulls in serde_json.

The workspace has one version for both crates, so one tag is one
release of each.

## Building and testing

`cargo build --release`, or `cargo deb` (with
[cargo-deb](https://github.com/kornelski/cargo-deb)) for the Debian
package in `target/debian/`: the binary, the unit, the configuration
under `/etc/knownfiles` and the manual page
[`docs/knownfiles.8`](docs/knownfiles.8); its maintainer scripts and
changelog are under [`debian/`](debian). The queries are plain SQL (under [`sql/`](sql)
and in the code), checked when they run, so the build needs no
database; the migrations are under [`migrations/`](migrations).

`cargo test` runs the model crate's tests and the server's offline
ones. The tests that need PostgreSQL run when
`KNOWNFILES_TEST_DATABASE_URL` names a database, and are skipped
otherwise. They empty it and migrate it afresh, so its name must end in
`_test` or they refuse it:

```
createdb knownfiles_test
KNOWNFILES_TEST_DATABASE_URL='postgres:///knownfiles_test?host=/var/run/postgresql' cargo test
```

Fetching is tested against an in-process stub; nothing reaches the
network.

## License

MIT OR Apache-2.0

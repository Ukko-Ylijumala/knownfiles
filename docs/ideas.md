# knownfiles — where it comes from, and the ideas so far

Carried over from the wp-scanner session of 2026-11-15, where the idea
started because wp-scanner's checksum verification plan
(`docs/checksum-verification-plan.md` in that repository) is where the
need showed up. This is not a design: the section "Decided" is what
Mikko has stated, everything under "Ideas" is a proposal nobody has
agreed to yet, and "Open decisions" is what a design has to settle
first.

## Decided

- **A central service, not per-host caches.** For integrity
  verification to work over a wide and varied hosting fleet
  (DirectAdmin, cPanel, WP.one and others), the checksums, paths and
  file contents are not to be stored locally on each host. A local
  cache is fine for a solo run and that is about it.
- **A proxying cache database.** The service holds the authoritative
  (vendor) data: checksums, paths, path contents. Each local run of a
  scanner queries it over an API. Cache misses have to be handled in
  some manner.
- **One place to generate allow files.** With the vendor data in one
  place, the malware scanner's allow files are generated there.
- **A web UI for customer support staff**, to query the database by
  hash, by uploaded file and so on.
- **Known malware hashes too**, as a small addition to the same store.
- **Not only WordPress.** The vendor data has to cover, at the very
  least, Joomla with its extensions and templates.
- **A crate and repository of its own**, named `knownfiles`: neutral on
  purpose, since the database may end up used elsewhere in the
  organisation, beyond the one brand it starts with.

## Background: what exists in wp-scanner

wp-scanner inventories WordPress installs: every core, plugin and theme
with its slug and version. Phase 4 of it compares an install against
the release its headers claim. Step A of that is built; the rest was
planned around a local cache and a workstation tool, which is the part
this service replaces.

- **`--verify`** (built): for every component with a manifest, the
  files `added` (present, not in the manifest) and `missing` (in the
  manifest, absent). It reads no content: the listing is enough.
- **`--manifests DIR`** (built): the cache, one file per release at
  `core/<version>`, `plugin/<slug>/<version>` and
  `theme/<slug>/<version>`. A manifest is a header line
  `# wp-scanner manifest 1 source=<source>`, then one tab-separated
  line per file: the path relative to the component (the install root
  for core), its md5 and its sha256, `-` for a digest the source does
  not give, alternatives separated by commas (wordpress.org lists
  several when a tag was re-released). An unpublished release is a
  header alone. The lookup refuses a slug or version that would not
  make a plain file name.
- **`--fetch`** (built): fills the cache's gaps from wordpress.org
  through a curl subprocess, so the binary carries no TLS dependency
  and the musl build stays simple. The two sources it knows:
  `https://downloads.wordpress.org/plugin-checksums/<slug>/<version>.json`
  (md5 and sha256) and
  `https://api.wordpress.org/core/checksums/1.0/?locale=en_US&version=<version>`
  (md5 only). Themes have no checksum API, only release zips. A 404 is
  recorded as `unpublished`.
- **`--wanted FILE`** (built): the components without a manifest, as
  `kind<TAB>slug<TAB>version`, deduplicated.
- **`--verify=hash`** (planned, step B): hashes the files a manifest
  lists and reports `modified`.
- **`wp-vendor`** (planned, step C): a workstation tool that takes the
  wanted lists of many hosts, fetches checksum JSON and zips, unpacks
  them into the vendor corpus and derives manifests from zips where
  there are no published checksums. **This is the role knownfiles
  takes over.**

Three facts from a production host shaped that plan, and they carry
over:

- **The allowlist cannot be built from published checksums.**
  wordpress.org publishes md5 for core and md5 + sha256 for plugins;
  the malware scanner's allowlist (`ZMSALLOW`) is a sorted set of
  BLAKE3 digests over whole files. Building it always needs the release
  files themselves.
- **The corpus covered little of the fleet.** One host alone ran 2,260
  distinct plugin/version pairs (1,040 slugs across 3,820 plugin
  directories), 630 theme pairs and 101 core versions. The vendor
  corpus had 108 of the plugin pairs, none of the themes and 14 of the
  core versions. wordpress.org has checksum manifests for about three
  quarters of the plugin pairs (the rest are premium or retired) and
  release zips for most themes.
- **Listing beats hashing.** Every real finding the malware scanner
  made inside an install on that host was a file *added* to a
  component, none a modified original.

Constraints the consumers bring:

- **wp-scanner on a production host** reads its cache and nothing else;
  network access is curl as a subprocess, never a TLS stack in the
  binary. A manifest is about 80 bytes per file, so that one host's
  full set is roughly 85 MB uncompressed.
- **The malware scanner owns `ZMSALLOW`**: the format, its trailer and
  the tool that writes it (`--hash-tree` over the unpacked corpus). The
  wp-scanner plan's rule was "not a second `ZMSALLOW` writer".
- **Division of labour.** wp-scanner says whether an install matches
  its release; the malware scanner judges content. knownfiles serves
  both and replaces neither.

## Ideas

Proposals from the 2026-11-15 discussion. None is agreed.

### Data model

- **Content-addressed, three tables.** `blob` (one row per distinct
  content: BLAKE3, SHA-256, MD5, size), `release` (ecosystem, kind,
  slug, version, locale, source, revision) and `release_file` (release,
  path, blob).
- **The ecosystem is part of the key from the first schema**:
  `wordpress/plugin/<slug>/<version>`, `joomla/component/...`. Joomla
  is required; phpMyAdmin, Roundcube and Composer packages are the
  obvious next sources, so neither "wp" nor "cms" belongs in a name.
- **Ingest the zips, not just the checksum JSON.** One read of a zip
  yields all three digests, which answers "the allowlist cannot be
  built from published checksums". The published JSON becomes a
  cross-check on the ingest.
- **Keep the raw zips; stream entries into the hasher.** Everything
  stays re-derivable, and nothing is unpacked to disk, so zip bombs and
  path traversal are not a concern.
- **Store contents, compressed, keyed by BLAKE3.** Dedup across
  versions is large, and contents are what make diffs possible.
- **A trust tier per release**: the ecosystem's official host, a vendor
  zip uploaded by staff (premium), fleet consensus, unknown.
  Fleet-observed data never becomes authoritative without a human,
  otherwise one mass compromise poisons the database.

### Cache misses

- **A query is the wanted list.** A miss answers `pending`, queues the
  fetch, and the host reports the component as unknown, as it does now.
- **One re-poll at the end of the run.** wp-scanner's verification is
  already a pass after the inventory, so a host can ask for everything
  up front and ask again for the pending ones, with a bounded wait.
- **Pre-warming.** The service knows which slugs the fleet runs, so it
  can poll the upstream for their new releases before hosts
  auto-update. Misses then become rare.
- **A negative cache with a TTL** for unpublished releases, so premium
  plugins are not asked for every night.
- **Manifests immutable per revision.** A re-released tag gets a new
  revision; hosts learn of it from a small "changed since cursor" feed.
- **Service down means a stale cache, never a blocked scan.**

### The host side

- **`--manifests DIR` stays, as the client-side cache**, and `--fetch`
  is pointed at the service, which serves the existing manifest format.
  Solo runs against wordpress.org keep working, and themes simply start
  to appear.
- **One bundle request per host**, not one curl per release: POST the
  tuples as TSV, get back the manifests the host lacks. Still curl as a
  subprocess.
- **Signed bundles.** A host trusts a manifest to say "this file is
  fine", so a compromised proxy would blind every host at once. The
  same key can sign the allow file.

### What only a central place can do

- **Hash lookup for added and modified files.** A host sends the
  digests of the few added PHP files and learns: belongs to another
  release, known malware, seen on N installs, or never seen.
- **Identifying a release by content.** For a component whose files do
  not match the version its header claims, find the release they match
  best. Catches faked headers and hand upgrades.
- **Learning the noise.** A path that is "added" in nearly every
  install of a slug is the plugin writing its own cache or licence
  file. Per-slug expected extras, served as data instead of compiled
  into the scanner.
- **Platform overlays.** What DirectAdmin, cPanel, WP.one or an
  installer legitimately adds (drop-ins, must-use plugins) as a
  manifest per platform.
- **Language packs.** Translations are the largest class of harmless
  added files, and wordpress.org publishes them as versioned packs.
- **Revoking a release.** When an official release is itself
  compromised, mark it: its unique blobs leave the allowlist, and an
  install that matches reports "matches a release known to be
  compromised".

### Allow files

- **The allow file as a sorted query over authoritative blobs.** That
  needs the malware scanner to build from a digest list as well as from
  a tree, which keeps it the only writer of the format. The unpacked
  corpus on disk is then no longer needed.
- **Per-host or per-platform subsets**, since the service knows what
  each host runs.
- **A "legitimate but dangerous" tag** (old file managers, Adminer)
  that keeps a file off the allowlist although a vendor shipped it.

### Malware hashes

- **A verdict, family, source and first-seen date on `blob`.**
- **Exact hashes are low-yield against PHP malware**, which is mostly
  obfuscated per site. The value is in mass campaigns that drop
  identical files, in support lookups and in retro-hunting ("where else
  is this hash").
- **A blob both vendor-good and malicious is an alert for a human**,
  not something to resolve by rule.
- **Later:** a normalised-content or fuzzy hash for near-duplicates.

### Support UI

- **Lookup by any digest, by path, by slug and version.**
- **A diff against the closest known file.** Staff upload a customer's
  file and see the injected lines; the main reason to store contents.
- **Hash in the browser first**, upload content only on a miss:
  uploaded files will include configuration files with credentials.
- **A release browser**: listings, version-to-version diffs, closed or
  retired status.
- **An audit log and read-only roles.**

### Joomla

Not researched yet; the points below are from memory and need
checking before anything is built on them.

- Joomla's extension types are wider than WordPress's three:
  component, module, plugin, template, library, language, package,
  file.
- An extension is identified by its XML manifest (type, element name,
  version), not by a header comment in a PHP file.
- There is no central download host for third-party extensions the way
  wordpress.org is one: the extensions directory lists them, the
  vendors host them. An extension's update server (an XML document it
  names in its manifest) can give download URLs and digests.
- Whether core has published per-file checksums, or only release
  archives to derive them from, is to be found out.

## Open decisions

1. **Vendor data only, or fleet observations too?** Vendor data is
   nearly public. Observations (who runs what, which paths were added)
   are customer data and need authentication, retention rules and
   pseudonymous host identities. Proposed: both, kept as two separate
   concerns in the one service.
2. **Contents of premium components.** Storing their hashes is safe;
   storing and showing their contents depends on the licences held.
3. **Reachability.** Whether every host on every platform can reach one
   internal endpoint decides the authentication model (a token per
   host, or mTLS).
4. **The database and the blob store.** Not discussed yet.
5. **Who writes the allow file**: the malware scanner fed a digest
   list, or its format moved to a shared crate.
6. **The workspace's shape.** A server, an ingest worker, and a small
   client or format crate that wp-scanner and the malware scanner can
   depend on.

## A possible order of work

1. The schema, the wordpress.org ingest, the manifest and bundle
   endpoints; wp-scanner's `--fetch` pointed at the service.
2. Digest export into the allow file.
3. The hash lookup API, a minimal UI, malware verdicts.
4. The content store with diffs, premium uploads.
5. Noise learning, language packs, platform overlays.

Joomla's place in that order depends on what its sources turn out to
be; the schema carries the ecosystem from step 1 either way.

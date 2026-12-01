// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
wordpress.org as an upstream, without the request (feature `wporg`):
where a release's archive and the checksums published for it are
([Urls]), and what the checksum JSON says, as a [Manifest]
([checksums]). Core (a locale's build too), plugins and themes have
archives; core publishes an MD5 per file, plugins MD5 and SHA-256,
themes nothing.

What a list gives is taken strictly: only what is a digest of its
algorithm is kept, in lowercase, so nothing else reaches a comparison;
a file listed with none that is has an entry without digests.
*/

use std::collections::BTreeMap;

use serde::Deserialize;
use thiserror::Error;

use crate::digest::{Algo, Digests};
use crate::ecosystem::Ecosystem;
use crate::key::{Kind, ReleaseKey};
use crate::manifest::{Entry, Manifest, Source};

/// Where wordpress.org serves archives and the plugins' checksums, and where its API is.
pub const DOWNLOADS: &str = "https://downloads.wordpress.org";
pub const API: &str = "https://api.wordpress.org";
/// The locale of a core release as such, which a key has no variant for.
pub const DEFAULT_LOCALE: &str = "en_US";
/// The format wordpress.org's archives come in.
const ARCHIVE_SUFFIX: &str = ".zip";

/// Why a text is not a checksum list.
#[derive(Debug, Error)]
pub enum ChecksumsError {
    #[error("not the checksum JSON expected: {0}")]
    Json(#[from] serde_json::Error),
    #[error("not the checksum JSON expected: no list of files in it")]
    NoList,
    #[error("no checksums are published for a {0}")]
    Kind(Kind),
}

/// The two hosts of an upstream that serves what wordpress.org does, without a trailing `/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Urls<'a> {
    downloads: &'a str,
    api: &'a str,
}

/// `plugin-checksums/<slug>/<version>.json`.
#[derive(Debug, Deserialize)]
struct PluginChecksums {
    files: BTreeMap<String, PluginDigests>,
}

/// One file of a plugin: either kind may be left out.
#[derive(Debug, Deserialize)]
struct PluginDigests {
    #[serde(default)]
    md5: Option<OneOrMany>,
    #[serde(default)]
    sha256: Option<OneOrMany>,
}

/// A digest, or the several a re-released tag accepts.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

/// `core/checksums/1.0/`: the MD5 per path, or `false` for a version it lacks.
#[derive(Debug, Deserialize)]
struct CoreChecksums {
    checksums: CoreFiles,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum CoreFiles {
    Files(BTreeMap<String, String>),
    Absent(bool),
}

impl OneOrMany {
    /// Those that are digests of `algo`, as this crate keeps them.
    fn digests(self, algo: Algo) -> Vec<String> {
        let many: Vec<String> = match self {
            OneOrMany::One(one) => vec![one],
            OneOrMany::Many(many) => many,
        };
        many.iter().filter_map(|digest| algo.normalize(digest)).collect()
    }
}

impl Urls<'static> {
    /// wordpress.org itself.
    pub const WORDPRESS_ORG: Self = Self { downloads: DOWNLOADS, api: API };
}

impl<'a> Urls<'a> {
    /// An upstream at these two bases (a mirror, a test's stub); a trailing `/` is dropped.
    pub fn new(downloads: &'a str, api: &'a str) -> Self {
        Self { downloads: downloads.trim_end_matches('/'), api: api.trim_end_matches('/') }
    }

    /// Where the archive of `key` is; [None] for a release wordpress.org has no archive of.
    pub fn archive(&self, key: &ReleaseKey) -> Option<String> {
        let (base, slug, version) = (self.downloads, key.slug(), key.version());
        let url: String = match (key.ecosystem(), key.kind(), key.variant()) {
            (Ecosystem::Wordpress, Kind::Core, "") => {
                format!("{base}/release/wordpress-{version}{ARCHIVE_SUFFIX}")
            }
            (Ecosystem::Wordpress, Kind::Core, locale) => {
                format!("{base}/release/{locale}/wordpress-{version}{ARCHIVE_SUFFIX}")
            }
            (Ecosystem::Wordpress, Kind::Plugin, "") => {
                format!("{base}/plugin/{slug}.{version}{ARCHIVE_SUFFIX}")
            }
            (Ecosystem::Wordpress, Kind::Theme, "") => {
                format!("{base}/theme/{slug}.{version}{ARCHIVE_SUFFIX}")
            }
            _ => return None,
        };
        Some(url)
    }

    /**
    Where the checksums published for `key` are; [None] where none are
    published. A core is asked for in the key's locale, the release as
    such in [DEFAULT_LOCALE].
    */
    pub fn checksums(&self, key: &ReleaseKey) -> Option<String> {
        let (slug, version) = (key.slug(), key.version());
        let url: String = match (key.ecosystem(), key.kind(), key.variant()) {
            (Ecosystem::Wordpress, Kind::Core, locale) => {
                let locale: &str = if locale.is_empty() { DEFAULT_LOCALE } else { locale };
                format!("{}/core/checksums/1.0/?version={version}&locale={locale}", self.api)
            }
            (Ecosystem::Wordpress, Kind::Plugin, "") => {
                format!("{}/plugin-checksums/{slug}/{version}.json", self.downloads)
            }
            _ => return None,
        };
        Some(url)
    }
}

/// A file as a checksum list has it: no size, these digests.
fn listed(md5: Vec<String>, sha256: Vec<String>) -> Entry {
    Entry { size: None, digests: Digests { md5, sha256, blake3: Vec::new() } }
}

/// What a plugin's checksum JSON lists.
pub fn plugin_checksums(json: &[u8]) -> Result<Manifest, ChecksumsError> {
    let raw: PluginChecksums = serde_json::from_slice(json)?;
    let digests = |algo: Algo, given: Option<OneOrMany>| given.map(|d| d.digests(algo)).unwrap_or_default();
    let files = raw
        .files
        .into_iter()
        .map(|(path, d)| (path, listed(digests(Algo::Md5, d.md5), digests(Algo::Sha256, d.sha256))));
    Ok(Manifest { source: Source::WordpressOrg, files: files.collect() })
}

/**
What a core's checksum JSON lists: [Manifest::unpublished] when it says
`false`, which is wordpress.org's answer for a version (or a locale's
build of one) it does not have.
*/
pub fn core_checksums(json: &[u8]) -> Result<Manifest, ChecksumsError> {
    let raw: CoreChecksums = serde_json::from_slice(json)?;
    match raw.checksums {
        CoreFiles::Absent(true) => Err(ChecksumsError::NoList),
        CoreFiles::Absent(false) => Ok(Manifest::unpublished()),
        CoreFiles::Files(files) => {
            let files = files
                .into_iter()
                .map(|(path, md5)| (path, listed(OneOrMany::One(md5).digests(Algo::Md5), Vec::new())));
            Ok(Manifest { source: Source::WordpressOrg, files: files.collect() })
        }
    }
}

/// The checksum JSON of a release of `kind`, as [Urls::checksums] names it, read by that kind's reader.
pub fn checksums(kind: Kind, json: &[u8]) -> Result<Manifest, ChecksumsError> {
    match kind {
        Kind::Core => core_checksums(json),
        Kind::Plugin => plugin_checksums(json),
        other => Err(ChecksumsError::Kind(other)),
    }
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use super::*;

    fn key(kind: Kind, slug: &str, version: &str, variant: &str) -> ReleaseKey {
        ReleaseKey::new(Ecosystem::Wordpress, kind, slug, version, variant).unwrap()
    }

    #[test]
    fn a_release_has_its_urls_at_wordpress_org() {
        let org = Urls::WORDPRESS_ORG;
        let urls = |key: &ReleaseKey| (org.archive(key), org.checksums(key));
        let some = |url: &str| Some(url.to_string());
        assert_eq!(
            urls(&key(Kind::Plugin, "Akismet", "5.3", "")),
            (
                some("https://downloads.wordpress.org/plugin/akismet.5.3.zip"),
                some("https://downloads.wordpress.org/plugin-checksums/akismet/5.3.json")
            )
        );
        assert_eq!(
            urls(&key(Kind::Theme, "twentytwenty", "2.1", "")),
            (some("https://downloads.wordpress.org/theme/twentytwenty.2.1.zip"), None)
        );
        assert_eq!(
            urls(&key(Kind::Core, "wordpress", "6.4.3", "")),
            (
                some("https://downloads.wordpress.org/release/wordpress-6.4.3.zip"),
                some("https://api.wordpress.org/core/checksums/1.0/?version=6.4.3&locale=en_US")
            )
        );
        assert_eq!(
            urls(&key(Kind::Core, "wordpress", "6.4.3", "fi")),
            (
                some("https://downloads.wordpress.org/release/fi/wordpress-6.4.3.zip"),
                some("https://api.wordpress.org/core/checksums/1.0/?version=6.4.3&locale=fi")
            )
        );
        let package = ReleaseKey::new(Ecosystem::Composer, Kind::Package, "acme/demo", "1.0", "").unwrap();
        assert_eq!(urls(&package), (None, None));
        // a mirror's bases, with or without the slash
        let mirror = Urls::new("http://127.0.0.1:8080/", "http://127.0.0.1:8080/api/");
        assert_eq!(
            mirror.checksums(&key(Kind::Core, "wordpress", "6.4.3", "")),
            some("http://127.0.0.1:8080/api/core/checksums/1.0/?version=6.4.3&locale=en_US")
        );
        assert_eq!(mirror.archive(&key(Kind::Plugin, "demo", "1.0", "")), some("http://127.0.0.1:8080/plugin/demo.1.0.zip"));
    }

    #[test]
    fn a_plugins_list_in_every_shape() {
        let (m1, m2, s1, s2) = ("1".repeat(32), "2".repeat(32), "a".repeat(64), "b".repeat(64));
        let json: String = format!(
            r#"{{"plugin": "demo", "version": "1.0", "files": {{
            "demo.php": {{"md5": "{}", "sha256": "{}"}},
            "twice.php": {{"md5": ["{m1}", "{m2}", "3"], "sha256": ["{s1}", "{s2}"]}},
            "old.php": {{"md5": "{m2}"}},
            "new.php": {{"sha256": "{s2}"}},
            "odd.php": {{"md5": "not a digest"}}}}}}"#,
            m1.to_uppercase(),
            s1.to_uppercase()
        );
        let m: Manifest = plugin_checksums(json.as_bytes()).unwrap();
        assert_eq!(m.source, Source::WordpressOrg);
        let of = |path: &str| (m.files[path].digests.md5.clone(), m.files[path].digests.sha256.clone());
        // lowercase, as this crate keeps a digest
        assert_eq!(of("demo.php"), (vec![m1.clone()], vec![s1.clone()]));
        // a tag re-released lists every digest it had; what is no digest is not kept as one
        assert_eq!(of("twice.php"), (vec![m1, m2.clone()], vec![s1, s2.clone()]));
        assert_eq!(of("old.php"), (vec![m2], vec![]));
        assert_eq!(of("new.php"), (vec![], vec![s2]));
        assert_eq!(of("odd.php"), (vec![], vec![]));
        assert!(m.files.values().all(|entry| entry.size.is_none() && entry.digests.blake3.is_empty()));
        assert!(matches!(plugin_checksums(br#"{"checksums": false}"#), Err(ChecksumsError::Json(_))));
    }

    #[test]
    fn a_cores_list_and_a_version_it_lacks() {
        let md5: String = "ab".repeat(16);
        let json: String = format!(r#"{{"checksums": {{"index.php": "{md5}", "wp-admin/about.php": "{}"}}}}"#, md5.to_uppercase());
        let m: Manifest = core_checksums(json.as_bytes()).unwrap();
        assert_eq!((m.source, m.files.len()), (Source::WordpressOrg, 2));
        assert_eq!(m.files["wp-admin/about.php"].digests.md5, [md5]);
        assert!(m.files["index.php"].digests.sha256.is_empty());
        assert_eq!(core_checksums(br#"{"checksums": false}"#).unwrap(), Manifest::unpublished());
        assert!(matches!(core_checksums(br#"{"checksums": true}"#), Err(ChecksumsError::NoList)));
        assert!(matches!(core_checksums(b"<html>"), Err(ChecksumsError::Json(_))));
        // by kind, as a fetch has it
        assert_eq!(checksums(Kind::Core, json.as_bytes()).unwrap(), m);
        assert!(checksums(Kind::Plugin, br#"{"files": {}}"#).unwrap().files.is_empty());
        assert!(matches!(checksums(Kind::Theme, b"{}"), Err(ChecksumsError::Kind(Kind::Theme))));
    }
}

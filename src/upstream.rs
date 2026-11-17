// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
The upstreams: where a release's archive is fetched from and where the
checksums published for it are. wordpress.org only so far: core (a
locale's build too), plugins and themes have archives; core and plugins
have per-file checksums, themes have none. Every request is one of
these two kinds and names the fetcher in its `User-Agent`.
*/

use std::collections::BTreeMap;
use std::io::Write;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use knownfiles_model::{Ecosystem, Kind, ReleaseKey};
use reqwest::{Client, Response, StatusCode};
use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::config::FetchConfig;

/// How long a connection may take to open, and a whole request to finish.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(600);
/// The largest archive fetched. The largest known so far is a tenth of this.
const ARCHIVE_MAX: u64 = 1024 * 1024 * 1024;
/// The largest checksum list read.
const CHECKSUMS_MAX: usize = 64 * 1024 * 1024;
/// The locale of a core build that has no variant.
const WP_DEFAULT_LOCALE: &str = "en_US";
/// The format wordpress.org's archives come in.
const WP_ARCHIVE_SUFFIX: &str = ".zip";

/// The checksums an upstream publishes for one release: per path, every digest it lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Published {
    pub files: BTreeMap<String, Listed>,
}

/// The digests listed for one path, lowercase hex. A tag released twice has several of a kind.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listed {
    pub md5: Vec<String>,
    /// Empty where the upstream publishes MD5 only.
    pub sha256: Vec<String>,
}

/// A digest or a list of them, as wordpress.org writes either.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

/// `plugin-checksums/<slug>/<version>.json`.
#[derive(Debug, Deserialize)]
struct PluginChecksums {
    files: BTreeMap<String, PluginFile>,
}

#[derive(Debug, Deserialize)]
struct PluginFile {
    md5: OneOrMany,
    #[serde(default)]
    sha256: Option<OneOrMany>,
}

/// `core/checksums/1.0/`: a map of path to MD5, or `false` for a version it does not know.
#[derive(Debug, Deserialize)]
struct CoreChecksums {
    checksums: CoreMap,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum CoreMap {
    Known(BTreeMap<String, String>),
    /// `false`, as the API writes it.
    Unknown(IgnoredAny),
}

/// The upstreams as one client.
#[derive(Debug, Clone)]
pub struct Upstream {
    client: Client,
    wordpress_downloads: String,
    wordpress_api: String,
}

impl OneOrMany {
    fn lowercase(self) -> Vec<String> {
        let many: Vec<String> = match self {
            Self::One(one) => vec![one],
            Self::Many(many) => many,
        };
        many.into_iter().map(|digest| digest.to_ascii_lowercase()).collect()
    }
}

impl Published {
    /// A plugin's checksum list.
    fn of_plugin(json: &[u8]) -> Result<Self> {
        let parsed: PluginChecksums = serde_json::from_slice(json)?;
        let files = parsed.files.into_iter().map(|(path, file)| {
            let sha256: Vec<String> = file.sha256.map(OneOrMany::lowercase).unwrap_or_default();
            (path, Listed { md5: file.md5.lowercase(), sha256 })
        });
        Ok(Self { files: files.collect() })
    }

    /// A core's checksum list; [None] if the upstream does not know the version.
    fn of_core(json: &[u8]) -> Result<Option<Self>> {
        let parsed: CoreChecksums = serde_json::from_slice(json)?;
        let CoreMap::Known(map) = parsed.checksums else {
            return Ok(None);
        };
        let files = map
            .into_iter()
            .map(|(path, md5)| (path, Listed { md5: vec![md5.to_ascii_lowercase()], sha256: Vec::new() }));
        Ok(Some(Self { files: files.collect() }))
    }
}

impl Upstream {
    pub fn new(config: &FetchConfig) -> Result<Self> {
        let client: Client = Client::builder()
            .user_agent(config.user_agent.as_str())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .context("setting up the HTTP client")?;
        let base = |url: &str| url.trim_end_matches('/').to_string();
        Ok(Self {
            client,
            wordpress_downloads: base(&config.wordpress_downloads),
            wordpress_api: base(&config.wordpress_api),
        })
    }

    /// Where the archive of `key` is; [None] for a release no upstream here has.
    pub fn archive_url(&self, key: &ReleaseKey) -> Option<String> {
        let (base, slug, version) = (&self.wordpress_downloads, key.slug(), key.version());
        let url: String = match (key.ecosystem(), key.kind(), key.variant()) {
            (Ecosystem::Wordpress, Kind::Core, "") => {
                format!("{base}/release/wordpress-{version}{WP_ARCHIVE_SUFFIX}")
            }
            (Ecosystem::Wordpress, Kind::Core, locale) => {
                format!("{base}/release/{locale}/wordpress-{version}{WP_ARCHIVE_SUFFIX}")
            }
            (Ecosystem::Wordpress, Kind::Plugin, "") => {
                format!("{base}/plugin/{slug}.{version}{WP_ARCHIVE_SUFFIX}")
            }
            (Ecosystem::Wordpress, Kind::Theme, "") => {
                format!("{base}/theme/{slug}.{version}{WP_ARCHIVE_SUFFIX}")
            }
            _ => return None,
        };
        Some(url)
    }

    /// Where the checksums published for `key` are; [None] where none are published.
    pub fn checksums_url(&self, key: &ReleaseKey) -> Option<String> {
        let (slug, version) = (key.slug(), key.version());
        let url: String = match (key.ecosystem(), key.kind(), key.variant()) {
            (Ecosystem::Wordpress, Kind::Core, locale) => {
                let locale: &str = if locale.is_empty() { WP_DEFAULT_LOCALE } else { locale };
                let base: &str = &self.wordpress_api;
                format!("{base}/core/checksums/1.0/?version={version}&locale={locale}")
            }
            (Ecosystem::Wordpress, Kind::Plugin, "") => {
                format!("{}/plugin-checksums/{slug}/{version}.json", self.wordpress_downloads)
            }
            _ => return None,
        };
        Some(url)
    }

    /// The answer to a GET of `url`; [None] for a 404. Any other failure is an error.
    async fn get(&self, url: &str) -> Result<Option<Response>> {
        let response: Response = self.client.get(url).send().await.with_context(|| format!("GET {url}"))?;
        match response.status() {
            StatusCode::NOT_FOUND => Ok(None),
            status if status.is_success() => Ok(Some(response)),
            status => bail!("GET {url}: {status}"),
        }
    }

    /**
    Fetch the archive at `url` into `into`. `false` if the upstream has
    no such file, which for wordpress.org means no such release.
    */
    pub async fn archive(&self, url: &str, into: &mut (dyn Write + Send)) -> Result<bool> {
        let Some(mut response) = self.get(url).await? else {
            return Ok(false);
        };
        let mut size: u64 = 0;
        while let Some(chunk) = response.chunk().await.with_context(|| format!("reading {url}"))? {
            size += chunk.len() as u64;
            if size > ARCHIVE_MAX {
                bail!("{url}: larger than {ARCHIVE_MAX} bytes");
            }
            into.write_all(&chunk)?;
        }
        into.flush()?;
        Ok(true)
    }

    /// The checksums published for `key`; [None] if the upstream publishes none for it.
    pub async fn checksums(&self, key: &ReleaseKey) -> Result<Option<Published>> {
        let Some(url) = self.checksums_url(key) else {
            return Ok(None);
        };
        let Some(mut response) = self.get(&url).await? else {
            return Ok(None);
        };
        let mut json: Vec<u8> = Vec::new();
        while let Some(chunk) = response.chunk().await.with_context(|| format!("reading {url}"))? {
            if json.len() + chunk.len() > CHECKSUMS_MAX {
                bail!("{url}: larger than {CHECKSUMS_MAX} bytes");
            }
            json.extend_from_slice(&chunk);
        }
        let published: Option<Published> = match key.kind() {
            Kind::Core => Published::of_core(&json),
            _ => Published::of_plugin(&json).map(Some),
        }
        .with_context(|| format!("the checksums at {url}"))?;
        Ok(published)
    }
}

/* ===== tests ===== */

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::task::JoinHandle;

    use super::*;

    /// An upstream in this process: what it serves by path (and query), a 404 for the rest.
    pub(crate) struct Stub {
        pub(crate) base: String,
        server: JoinHandle<()>,
    }

    impl Stub {
        /// Serve `pages`; a page whose content is [None] answers 500.
        pub(crate) async fn serve(pages: Vec<(&str, Option<Vec<u8>>)>) -> Self {
            let pages: Arc<HashMap<String, Option<Vec<u8>>>> =
                Arc::new(pages.into_iter().map(|(path, body)| (path.to_string(), body)).collect());
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base: String = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    tokio::spawn(Self::answer(stream, Arc::clone(&pages)));
                }
            });
            Self { base, server }
        }

        async fn answer(stream: TcpStream, pages: Arc<HashMap<String, Option<Vec<u8>>>>) {
            let mut stream = BufReader::new(stream);
            let mut request = String::new();
            let mut line = String::new();
            stream.read_line(&mut request).await.unwrap();
            while stream.read_line(&mut line).await.unwrap() > 2 {
                line.clear();
            }
            let path: &str = request.split(' ').nth(1).unwrap_or_default();
            let (status, body): (&str, &[u8]) = match pages.get(path) {
                Some(Some(body)) => ("200 OK", body),
                Some(None) => ("500 Internal Server Error", b"broken"),
                None => ("404 Not Found", b"not here"),
            };
            let head: String =
                format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(body).await.unwrap();
            stream.shutdown().await.unwrap();
        }

        /// A client of this upstream.
        pub(crate) fn upstream(&self) -> Upstream {
            let config = FetchConfig {
                wordpress_downloads: self.base.clone(),
                wordpress_api: format!("{}/api/", self.base),
                ..FetchConfig::default()
            };
            Upstream::new(&config).unwrap()
        }
    }

    impl Drop for Stub {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    fn key(kind: Kind, slug: &str, version: &str, variant: &str) -> ReleaseKey {
        ReleaseKey::new(Ecosystem::Wordpress, kind, slug, version, variant).unwrap()
    }

    #[test]
    fn a_release_has_its_urls_at_wordpress_org() {
        let upstream = Upstream::new(&FetchConfig::default()).unwrap();
        let urls = |key: &ReleaseKey| (upstream.archive_url(key), upstream.checksums_url(key));
        let some = |url: &str| Some(url.to_string());
        assert_eq!(
            urls(&key(Kind::Plugin, "akismet", "5.3", "")),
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
    }

    #[test]
    fn published_checksums_are_read_in_both_shapes() {
        let plugin = br#"{"plugin": "demo", "version": "1.0", "files": {
            "demo.php": {"md5": "AA", "sha256": "bb"},
            "twice.php": {"md5": ["01", "02"], "sha256": ["03", "04"]},
            "old.php": {"md5": "05"}}}"#;
        let published = Published::of_plugin(plugin).unwrap();
        let listed = |md5: &[&str], sha256: &[&str]| Listed {
            md5: md5.iter().map(|d| d.to_string()).collect(),
            sha256: sha256.iter().map(|d| d.to_string()).collect(),
        };
        assert_eq!(published.files["demo.php"], listed(&["aa"], &["bb"]));
        assert_eq!(published.files["twice.php"], listed(&["01", "02"], &["03", "04"]));
        assert_eq!(published.files["old.php"], listed(&["05"], &[]));

        let core = br#"{"checksums": {"index.php": "aa", "wp-admin/about.php": "bb"}}"#;
        let published = Published::of_core(core).unwrap().unwrap();
        assert_eq!(published.files.len(), 2);
        assert_eq!(published.files["wp-admin/about.php"], listed(&["bb"], &[]));
        assert_eq!(Published::of_core(br#"{"checksums": false}"#).unwrap(), None);
        assert!(Published::of_core(b"<html>").is_err());
    }

    #[tokio::test]
    async fn an_archive_and_its_checksums_are_fetched_and_a_404_is_no_release() {
        let stub = Stub::serve(vec![
            ("/plugin/demo.1.0.zip", Some(b"zip bytes".to_vec())),
            ("/plugin-checksums/demo/1.0.json", Some(br#"{"files": {"a": {"md5": "aa"}}}"#.to_vec())),
            ("/api/core/checksums/1.0/?version=9.9&locale=en_US", Some(br#"{"checksums": false}"#.to_vec())),
            ("/plugin/broken.1.0.zip", None),
        ])
        .await;
        let upstream: Upstream = stub.upstream();
        let demo = key(Kind::Plugin, "demo", "1.0", "");
        let mut got: Vec<u8> = Vec::new();
        assert!(upstream.archive(&upstream.archive_url(&demo).unwrap(), &mut got).await.unwrap());
        assert_eq!(got, b"zip bytes");
        assert_eq!(upstream.checksums(&demo).await.unwrap().unwrap().files.len(), 1);

        let ghost = key(Kind::Plugin, "ghost", "1.0", "");
        assert!(!upstream.archive(&upstream.archive_url(&ghost).unwrap(), &mut got).await.unwrap());
        assert_eq!(upstream.checksums(&ghost).await.unwrap(), None);
        assert_eq!(upstream.checksums(&key(Kind::Core, "wordpress", "9.9", "")).await.unwrap(), None);
        let broken = key(Kind::Plugin, "broken", "1.0", "");
        let failed = upstream.archive(&upstream.archive_url(&broken).unwrap(), &mut got).await.unwrap_err();
        assert!(failed.to_string().contains("500"), "{failed}");
    }
}

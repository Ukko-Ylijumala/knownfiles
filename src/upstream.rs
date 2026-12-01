// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
The upstreams: where a release's archive is fetched from and where the
checksums published for it are. wordpress.org only so far: core (a
locale's build too), plugins and themes have archives; core and plugins
have per-file checksums, themes have none. Every request is one of
these two kinds and names the fetcher in its `User-Agent`.
*/

use std::io::Write;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use knownfiles_model::wporg::{Urls, checksums};
use knownfiles_model::{Manifest, ReleaseKey, Source};
use reqwest::{Client, Response, StatusCode};

use crate::config::FetchConfig;

/// How long a connection may take to open, and a whole request to finish.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(600);
/// The largest archive fetched. The largest known so far is a tenth of this.
const ARCHIVE_MAX: u64 = 1024 * 1024 * 1024;
/// The largest checksum list read.
const CHECKSUMS_MAX: usize = 64 * 1024 * 1024;

/// The upstreams as one client.
#[derive(Debug, Clone)]
pub struct Upstream {
    client: Client,
    wordpress_downloads: String,
    wordpress_api: String,
}

impl Upstream {
    pub fn new(config: &FetchConfig) -> Result<Self> {
        let client: Client = Client::builder()
            .user_agent(config.user_agent.as_str())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .context("setting up the HTTP client")?;
        Ok(Self {
            client,
            wordpress_downloads: config.wordpress_downloads.clone(),
            wordpress_api: config.wordpress_api.clone(),
        })
    }

    /// wordpress.org's URLs, at the configured bases.
    fn wordpress(&self) -> Urls<'_> {
        Urls::new(&self.wordpress_downloads, &self.wordpress_api)
    }

    /// Where the archive of `key` is; [None] for a release no upstream here has.
    pub fn archive_url(&self, key: &ReleaseKey) -> Option<String> {
        self.wordpress().archive(key)
    }

    /// Where the checksums published for `key` are; [None] where none are published.
    pub fn checksums_url(&self, key: &ReleaseKey) -> Option<String> {
        self.wordpress().checksums(key)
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

    /**
    The checksums published for `key`, as the model crate reads them
    (only what is a digest is kept); [None] if the upstream publishes
    none for it.
    */
    pub async fn checksums(&self, key: &ReleaseKey) -> Result<Option<Manifest>> {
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
        let published: Manifest =
            checksums(key.kind(), &json).with_context(|| format!("the checksums at {url}"))?;
        // a core version the upstream does not know
        Ok((published.source != Source::Unpublished).then_some(published))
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

    use knownfiles_model::{Ecosystem, Kind};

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

    #[tokio::test]
    async fn an_archive_and_its_checksums_are_fetched_and_a_404_is_no_release() {
        let stub = Stub::serve(vec![
            ("/plugin/demo.1.0.zip", Some(b"zip bytes".to_vec())),
            ("/plugin-checksums/demo/1.0.json", Some(br#"{"files": {"a": {"md5": "0123456789abcdef0123456789ABCDEF"}}}"#.to_vec())),
            ("/api/core/checksums/1.0/?version=9.9&locale=en_US", Some(br#"{"checksums": false}"#.to_vec())),
            ("/plugin/broken.1.0.zip", None),
        ])
        .await;
        let upstream: Upstream = stub.upstream();
        let demo = key(Kind::Plugin, "demo", "1.0", "");
        let mut got: Vec<u8> = Vec::new();
        assert!(upstream.archive(&upstream.archive_url(&demo).unwrap(), &mut got).await.unwrap());
        assert_eq!(got, b"zip bytes");
        let published: Manifest = upstream.checksums(&demo).await.unwrap().unwrap();
        assert_eq!(published.files["a"].digests.md5, ["0123456789abcdef0123456789abcdef"]);

        let ghost = key(Kind::Plugin, "ghost", "1.0", "");
        assert!(!upstream.archive(&upstream.archive_url(&ghost).unwrap(), &mut got).await.unwrap());
        assert_eq!(upstream.checksums(&ghost).await.unwrap(), None);
        assert_eq!(upstream.checksums(&key(Kind::Core, "wordpress", "9.9", "")).await.unwrap(), None);
        let broken = key(Kind::Plugin, "broken", "1.0", "");
        let failed = upstream.archive(&upstream.archive_url(&broken).unwrap(), &mut got).await.unwrap_err();
        assert!(failed.to_string().contains("500"), "{failed}");
    }
}

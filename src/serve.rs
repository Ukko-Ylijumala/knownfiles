// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
The API and the worker beside it. Everything is under `/v1`, and
everything but the health check wants a client's token as a bearer:

- `GET /v1/manifest?ecosystem=&kind=&slug=&version=[&variant=][&format=]`:
  one release's manifest as text. 200 with it, 202 while it is being
  fetched, 404 when it is not to be had, 502 when fetching was given up.
- `POST /v1/manifests[?format=]`: a bundle, many releases in one answer;
  the model crate has its format.
- `GET /v1/digest/{hex}[?algo=][&limit=]`: what a digest is known as,
  JSON.
- `GET /v1/health`: whether the database answers.

Plain HTTP: TLS is a proxy's in front of this. The worker fetches what
the answers queue, one release at a time, for as long as the server runs.
*/

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Error, Result};
use axum::body::Body;
use axum::extract::{OriginalUri, Path, Query, Request, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, WWW_AUTHENTICATE};
use axum::http::{HeaderName, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::{self, StreamExt};
use knownfiles_model::{Algo, Answer, Ecosystem, Format, Kind, Lookup, ReleaseKey, Served, Status, bundle};
use serde::Deserialize;
use sqlx::PgPool;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use tokio::time;

use crate::archive::Limits;
use crate::store::Store;
use crate::upstream::Upstream;
use crate::{fetch, lookup, token};

/// The scheme a token comes under in the `Authorization` header.
const BEARER: &str = "Bearer";
/// What every answer but the lookup's JSON is.
const TEXT: &str = "text/plain; charset=utf-8";
/// The headers a manifest comes with: which revision it is, and how it stands against its upstream.
const REVISION_HEADER: HeaderName = HeaderName::from_static("x-knownfiles-revision");
const CHECKED_HEADER: HeaderName = HeaderName::from_static("x-knownfiles-checked");
/// The most releases one bundle may ask for.
const BUNDLE_MAX: usize = 5000;
/// How many of the places a content occurs in a lookup shows: unless asked, and at most.
const OCCURRENCES_DEFAULT: i64 = 100;
const OCCURRENCES_MAX: i64 = 1000;
/// How long the worker waits for something to come due when nothing wakes it.
const IDLE_POLL: Duration = Duration::from_secs(30);
/// How long the worker gets to end the job it holds when the server stops.
const WORKER_GRACE: Duration = Duration::from_secs(20);

static SEL_ALIVE: &str = "SELECT 1";

/// What the handlers work with.
#[derive(Clone)]
pub struct App {
    pub pool: PgPool,
    pub upstream: Upstream,
    /// Tells the worker something was queued.
    pub wake: Arc<Notify>,
}

/// A request that is not answered: the client's doing, or ours.
#[derive(Debug)]
enum Refusal {
    Bad(String),
    Broken(Error),
}

/// A release's key and the manifest format, as a query.
#[derive(Debug, Deserialize)]
struct ManifestQuery {
    ecosystem: Ecosystem,
    kind: Kind,
    slug: String,
    version: String,
    #[serde(default)]
    variant: String,
    format: Option<u8>,
}

#[derive(Debug, Deserialize)]
struct BundleQuery {
    format: Option<u8>,
}

#[derive(Debug, Deserialize)]
struct DigestQuery {
    /// Which algorithm the digest is of, where its length does not tell.
    algo: Option<Algo>,
    /// How many of the places each content occurs in to show.
    limit: Option<i64>,
}

impl From<Error> for Refusal {
    fn from(e: Error) -> Self {
        Self::Broken(e)
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        match self {
            Self::Bad(why) => text(StatusCode::BAD_REQUEST, format!("{why}\n")),
            Self::Broken(e) => {
                eprintln!("failed: {e:#}");
                text(StatusCode::INTERNAL_SERVER_ERROR, "internal error\n".to_string())
            }
        }
    }
}

impl App {
    /// The answer for `key`; a release queued by it has the worker woken.
    async fn answer(&self, key: &ReleaseKey) -> Result<Answer> {
        let answer: Answer = lookup::release(&self.pool, &self.upstream, key).await?;
        if answer.status() == Status::Pending {
            self.wake.notify_one();
        }
        Ok(answer)
    }
}

fn text(status: StatusCode, body: String) -> Response {
    (status, [(CONTENT_TYPE, TEXT)], body).into_response()
}

/// How an answer's status reads as HTTP.
fn http_status(status: Status) -> StatusCode {
    match status {
        Status::Found => StatusCode::OK,
        Status::Pending => StatusCode::ACCEPTED,
        Status::Unpublished | Status::Unknown => StatusCode::NOT_FOUND,
        Status::Failed => StatusCode::BAD_GATEWAY,
    }
}

/// The manifest format a request names; the newest unless it names one.
fn format_of(number: Option<u8>) -> Result<Format, Refusal> {
    match number {
        None => Ok(Format::default()),
        Some(n) => Format::of_number(n)
            .ok_or_else(|| Refusal::Bad(format!("format={n}: no such manifest format"))),
    }
}

/// The token a request carries as a bearer, if it does.
fn bearer(request: &Request) -> Option<&str> {
    let value: &str = request.headers().get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case(BEARER).then_some(token.trim())
}

/// Lets a request through if it carries a token in use, and writes the line of it either way.
async fn guard(State(app): State<App>, request: Request, next: Next) -> Response {
    let started = Instant::now();
    // the path as it was asked for: nested under /v1, the request's own has lost that
    let uri = request.extensions().get::<OriginalUri>().map_or(request.uri(), |original| &original.0);
    let asked: String = format!("{} {uri}", request.method());
    let client: Result<Option<String>> = match bearer(&request) {
        Some(token) => token::verify(&app.pool, token).await,
        None => Ok(None),
    };
    let (label, response): (String, Response) = match client {
        Ok(Some(label)) => (label, next.run(request).await),
        Ok(None) => {
            let challenge = [(WWW_AUTHENTICATE, BEARER)];
            let refused = (StatusCode::UNAUTHORIZED, challenge, "no token in use was given\n");
            ("-".to_string(), refused.into_response())
        }
        Err(e) => ("-".to_string(), Refusal::Broken(e.context("verifying a token")).into_response()),
    };
    eprintln!("{label} {asked} {} {}ms", response.status().as_u16(), started.elapsed().as_millis());
    response
}

async fn health(State(app): State<App>) -> Response {
    match sqlx::query_scalar::<_, i32>(SEL_ALIVE).fetch_one(&app.pool).await {
        Ok(_) => text(StatusCode::OK, "ok\n".to_string()),
        Err(e) => {
            eprintln!("failed: the database does not answer: {e}");
            text(StatusCode::SERVICE_UNAVAILABLE, "the database does not answer\n".to_string())
        }
    }
}

async fn manifest(State(app): State<App>, Query(query): Query<ManifestQuery>) -> Result<Response, Refusal> {
    let format: Format = format_of(query.format)?;
    let ManifestQuery { ecosystem, kind, slug, version, variant, .. } = query;
    let key = ReleaseKey::new(ecosystem, kind, &slug, &version, &variant)
        .map_err(|e| Refusal::Bad(e.to_string()))?;
    let response: Response = match app.answer(&key).await? {
        Answer::Found(Served { revision, checked, manifest }) => {
            let headers = [
                (CONTENT_TYPE, TEXT.to_string()),
                (REVISION_HEADER, revision.to_string()),
                (CHECKED_HEADER, checked.to_string()),
            ];
            (headers, manifest.to_text(format)).into_response()
        }
        other => text(http_status(other.status()), format!("{}\n", other.status())),
    };
    Ok(response)
}

/**
A bundle: the body is a key's line per release, the answer is streamed
a release at a time. If answering fails midway the answer ends there,
without its last line, which is how its reader knows.
*/
async fn manifests(
    State(app): State<App>,
    Query(query): Query<BundleQuery>,
    body: String,
) -> Result<Response, Refusal> {
    let format: Format = format_of(query.format)?;
    let keys: Vec<ReleaseKey> = bundle::parse_request(&body).map_err(|e| Refusal::Bad(e.to_string()))?;
    if keys.len() > BUNDLE_MAX {
        return Err(Refusal::Bad(format!("{} releases asked for, {BUNDLE_MAX} at most", keys.len())));
    }
    let count: usize = keys.len();
    let parts = stream::iter(keys).then(move |key| {
        let app: App = app.clone();
        async move {
            let answer: Answer = app
                .answer(&key)
                .await
                .inspect_err(|e| eprintln!("failed: {key}, and the bundle with it: {e:#}"))?;
            Ok::<String, Error>(bundle::part(&key, &answer, format))
        }
    });
    let whole = stream::once(async { Ok(bundle::head()) })
        .chain(parts)
        .chain(stream::once(async move { Ok(bundle::tail(count)) }));
    Ok(([(CONTENT_TYPE, TEXT)], Body::from_stream(whole)).into_response())
}

async fn digest(
    State(app): State<App>,
    Path(hex): Path<String>,
    Query(query): Query<DigestQuery>,
) -> Result<Response, Refusal> {
    let hex: String = hex.to_ascii_lowercase();
    let algos: &[Algo] = match &query.algo {
        Some(algo) => std::slice::from_ref(algo),
        None => Algo::of_hex_len(hex.len()),
    };
    if algos.is_empty() || algos.iter().any(|algo| algo.normalize(&hex).is_none()) {
        return Err(Refusal::Bad(format!("{hex:?}: not a digest of an algorithm known here")));
    }
    let limit: i64 = query.limit.unwrap_or(OCCURRENCES_DEFAULT).clamp(0, OCCURRENCES_MAX);
    let lookup: Lookup = lookup::digest(&app.pool, &hex, algos, limit).await?;
    let status = if lookup.contents.is_empty() { StatusCode::NOT_FOUND } else { StatusCode::OK };
    Ok((status, Json(lookup)).into_response())
}

/// The API's routes. The health check is the one that asks for no token.
pub fn router(app: App) -> Router {
    let api = Router::new()
        .route("/manifest", get(manifest))
        .route("/manifests", post(manifests))
        .route("/digest/{hex}", get(digest))
        .route_layer(middleware::from_fn_with_state(app.clone(), guard))
        .route("/health", get(health));
    Router::new().nest("/v1", api).with_state(app)
}

/**
The worker of a running server: the queue's due jobs one after
another, with `pause` after each, and a wait when none is due, which
`wake` or a job coming due ends. It returns when `stop` says so or is
gone, after the job it holds.
*/
pub async fn worker(
    pool: PgPool,
    store: Arc<dyn Store>,
    upstream: Upstream,
    limits: Limits,
    pause: Duration,
    wake: Arc<Notify>,
    mut stop: watch::Receiver<bool>,
) {
    while !*stop.borrow() {
        let fetched = fetch::next(&pool, Arc::clone(&store), &upstream, limits).await;
        let (wait, idle): (Duration, bool) = match fetched {
            Ok(Some(_)) => (pause, false),
            Ok(None) => (IDLE_POLL, true),
            Err(e) => {
                eprintln!("failed: the queue: {e:#}");
                (IDLE_POLL, false)
            }
        };
        // the pause after a fetch is the upstream's due and is not cut short by more work
        tokio::select! {
            _ = stop.changed() => return,
            _ = time::sleep(wait) => {}
            _ = wake.notified(), if idle => {}
        }
    }
}

/// The `serve` command: the API on `listen` and the worker, until the process is told to stop.
pub async fn run(
    listen: SocketAddr,
    pool: PgPool,
    store: Arc<dyn Store>,
    upstream: Upstream,
    limits: Limits,
    pause: Duration,
) -> Result<()> {
    let mut terminate = signal(SignalKind::terminate()).context("waiting for SIGTERM")?;
    let mut interrupt = signal(SignalKind::interrupt()).context("waiting for SIGINT")?;
    let listener = TcpListener::bind(listen).await.with_context(|| format!("listening on {listen}"))?;
    eprintln!("listening on {}", listener.local_addr()?);

    let wake = Arc::new(Notify::new());
    let (stopper, stop) = watch::channel(false);
    let working = worker(pool.clone(), store, upstream.clone(), limits, pause, Arc::clone(&wake), stop);
    let mut working: JoinHandle<()> = tokio::spawn(working);
    let app = App { pool, upstream, wake };
    axum::serve(listener, router(app))
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
            }
            eprintln!("stopping");
        })
        .await
        .context("serving")?;

    // the worker ends the job it holds; one that takes too long comes due again by itself
    let _ = stopper.send(true);
    if time::timeout(WORKER_GRACE, &mut working).await.is_err() {
        eprintln!("the worker's job did not end in {} seconds and was left", WORKER_GRACE.as_secs());
        working.abort();
    }
    Ok(())
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Cursor;
    use std::path::PathBuf;

    use knownfiles_model::{BundleError, Checked, Manifest, Source};
    use miniutils::ScratchDir;
    use reqwest::{Client, Response as Answered};

    use super::*;
    use crate::archive::tests::{sample_tar_gz, sample_zip};
    use crate::fetch::tests::checksums;
    use crate::hash::{self, Sums, Wanted};
    use crate::ingest::{self, Outcome};
    use crate::store::DirStore;
    use crate::upstream::tests::Stub;
    use crate::{check, db};

    /// How long a test waits for the worker to settle a release.
    const SETTLE: Duration = Duration::from_secs(10);
    const PHP: &[u8] = b"<?php // demo\n";

    /// A server of this test's own, and a client with or without a token.
    struct Served {
        base: String,
        client: Client,
        token: String,
    }

    impl Served {
        async fn get(&self, path: &str) -> Answered {
            self.client.get(format!("{}{path}", self.base)).bearer_auth(&self.token).send().await.unwrap()
        }

        /// The answer once it is no longer that the release is being fetched.
        async fn settled(&self, path: &str) -> Answered {
            let started = Instant::now();
            loop {
                let answered: Answered = self.get(path).await;
                if answered.status() != StatusCode::ACCEPTED {
                    return answered;
                }
                assert!(started.elapsed() < SETTLE, "{path}: still pending");
                time::sleep(Duration::from_millis(20)).await;
            }
        }

        async fn status_and_text(&self, path: &str) -> (u16, String) {
            let answered: Answered = self.get(path).await;
            (answered.status().as_u16(), answered.text().await.unwrap())
        }
    }

    fn plugin(version: &str) -> String {
        format!("/manifest?ecosystem=wordpress&kind=plugin&slug=demo&version={version}")
    }

    fn header<'a>(answered: &'a Answered, name: &HeaderName) -> &'a str {
        answered.headers().get(name).unwrap().to_str().unwrap()
    }

    #[tokio::test]
    async fn the_api_answers_from_the_database_and_the_worker_fetches_what_is_asked() {
        let Some((_turn, pool)) = db::tests::fresh().await else { return };
        let scratch = ScratchDir::new("knownfiles-serve");
        let store: Arc<dyn Store> = Arc::new(DirStore::open(&scratch.join("store")).unwrap());
        let listed: Vec<u8> = checksums(&[("demo.php", PHP), ("empty.txt", b"")]);
        let stub = Stub::serve(vec![
            ("/plugin/demo.1.0.zip", Some(sample_zip())),
            ("/plugin-checksums/demo/1.0.json", Some(listed.clone())),
            ("/plugin-checksums/demo/1.5.json", Some(listed)),
        ])
        .await;
        let upstream: Upstream = stub.upstream();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base: String = format!("http://{}/v1", listener.local_addr().unwrap());
        let wake = Arc::new(Notify::new());
        let (stopper, stop) = watch::channel(false);
        let working = tokio::spawn(worker(
            pool.clone(),
            Arc::clone(&store),
            upstream.clone(),
            Limits::NONE,
            Duration::ZERO,
            Arc::clone(&wake),
            stop,
        ));
        let app = App { pool: pool.clone(), upstream: upstream.clone(), wake };
        let serving = tokio::spawn(async move { axum::serve(listener, router(app)).await });
        let client = Client::new();

        // the health check is open, the rest wants a token that is in use
        let health = client.get(format!("{base}/health")).send().await.unwrap();
        assert_eq!((health.status().as_u16(), health.text().await.unwrap().as_str()), (200, "ok\n"));
        let unasked = client.get(format!("{base}{}", plugin("1.0"))).send().await.unwrap();
        assert_eq!(unasked.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(unasked.headers()[WWW_AUTHENTICATE], BEARER);
        let mut served = Served { base, client, token: format!("kf_{}", "0".repeat(64)) };
        assert_eq!(served.get(&plugin("1.0")).await.status(), StatusCode::UNAUTHORIZED);
        served.token = token::add(&pool, "scanner").await.unwrap();

        // a release not yet read is queued by being asked for, and is there when the worker has been
        assert_eq!(served.status_and_text(&plugin("1.0")).await, (202, "pending\n".to_string()));
        let found: Answered = served.settled(&plugin("1.0")).await;
        assert_eq!(found.status(), StatusCode::OK);
        assert_eq!((header(&found, &REVISION_HEADER), header(&found, &CHECKED_HEADER)), ("1", "matched"));
        let body: String = found.text().await.unwrap();
        assert!(body.starts_with("# knownfiles manifest 2 source=wordpress.org\n"), "{body}");
        let manifest: Manifest = Manifest::parse(&body).unwrap();
        let sums: Sums = hash::sums(&mut Cursor::new(PHP), Wanted::File).unwrap();
        assert_eq!(manifest.files.keys().collect::<Vec<_>>(), ["demo.php", "empty.txt"]);
        assert_eq!(manifest.files["demo.php"].size, Some(PHP.len() as u64));
        assert_eq!(manifest.files["demo.php"].digests.blake3, [sums.blake3.as_str()]);
        let (status, v1) = served.status_and_text(&format!("{}&format=1", plugin("1.0"))).await;
        assert_eq!(status, 200);
        let empty: Sums = hash::sums(&mut Cursor::new(b""), Wanted::File).unwrap();
        let lines: String = format!(
            "demo.php\t{}\t{}\nempty.txt\t{}\t{}\n",
            sums.md5, sums.sha256, empty.md5, empty.sha256
        );
        assert_eq!(v1, format!("# wp-scanner manifest 1 source=wordpress.org\n{lines}"));

        // what is not to be had says why, and what is no key or no format is refused
        assert_eq!(served.settled(&plugin("9.9")).await.status(), StatusCode::NOT_FOUND);
        assert_eq!(served.status_and_text(&plugin("9.9")).await, (404, "unpublished\n".to_string()));
        let package = "/manifest?ecosystem=composer&kind=package&slug=acme/demo&version=1.0";
        assert_eq!(served.status_and_text(package).await, (404, "unknown\n".to_string()));
        for bad in [
            plugin("1.0") + "&format=3",
            plugin("../1.0"),
            "/manifest?ecosystem=wordpress&kind=module&slug=demo&version=1.0".to_string(),
            "/manifest?ecosystem=wordpress&kind=plugin&slug=demo".to_string(),
        ] {
            assert_eq!(served.get(&bad).await.status(), StatusCode::BAD_REQUEST, "{bad}");
        }

        // an imported archive is its source's until the cross-check says whose it is
        let key = |version: &str| {
            ReleaseKey::new(Ecosystem::Wordpress, Kind::Plugin, "demo", version, "").unwrap()
        };
        let tar: PathBuf = scratch.join("demo.tar.gz");
        fs::write(&tar, sample_tar_gz()).unwrap();
        let (outcome, _) =
            ingest::ingest_file(&pool, Arc::clone(&store), &key("1.5"), Source::Import, &tar, Limits::NONE)
                .await
                .unwrap();
        let Outcome::Ingested(recorded) = outcome else { panic!("{outcome:?}") };
        let imported: Answered = served.get(&plugin("1.5")).await;
        assert_eq!(header(&imported, &CHECKED_HEADER), "unchecked");
        assert!(imported.text().await.unwrap().starts_with("# knownfiles manifest 2 source=import\n"));
        let verdict = check::release(&pool, &upstream, recorded.release_id, &key("1.5")).await.unwrap();
        assert_eq!(verdict.checked, Checked::Matched);
        let (_, promoted) = served.status_and_text(&plugin("1.5")).await;
        assert!(promoted.starts_with("# knownfiles manifest 2 source=wordpress.org\n"), "{promoted}");
        // another archive under a name that matched does not displace the one that did
        let (outcome, _) =
            ingest::ingest_file(&pool, Arc::clone(&store), &key("1.0"), Source::Import, &tar, Limits::NONE)
                .await
                .unwrap();
        assert!(matches!(outcome, Outcome::Ingested(second) if second.revision == 2), "{outcome:?}");
        let still: Answered = served.get(&plugin("1.0")).await;
        assert_eq!((header(&still, &REVISION_HEADER), header(&still, &CHECKED_HEADER)), ("1", "matched"));

        // a bundle answers every release it is asked for, in order
        let package = ReleaseKey::new(Ecosystem::Composer, Kind::Package, "acme/demo", "1.0", "").unwrap();
        let asked: Vec<ReleaseKey> = vec![key("1.0"), key("9.9"), package, key("2.0")];
        let post = |body: String| {
            let url: String = format!("{}/manifests?format=1", served.base);
            served.client.post(url).bearer_auth(&served.token).body(body).send()
        };
        let answered: Answered = post(bundle::request(&asked)).await.unwrap();
        assert_eq!(answered.status(), StatusCode::OK);
        let answers = bundle::parse(&answered.text().await.unwrap()).unwrap();
        assert_eq!(answers.iter().map(|(key, _)| key.clone()).collect::<Vec<_>>(), asked);
        let statuses: Vec<Status> = answers.iter().map(|(_, answer)| answer.status()).collect();
        assert_eq!(statuses, [Status::Found, Status::Unpublished, Status::Unknown, Status::Pending]);
        let Answer::Found(first) = &answers[0].1 else { panic!("{answers:?}") };
        assert_eq!((first.revision, first.checked), (1, Checked::Matched));
        assert_eq!(first.manifest.files["demo.php"].digests.md5, [sums.md5.as_str()]);
        assert!(first.manifest.files["demo.php"].digests.blake3.is_empty());
        let empty: Answered = post(String::new()).await.unwrap();
        assert_eq!(bundle::parse(&empty.text().await.unwrap()), Ok::<_, BundleError>(Vec::new()));
        let bad: Answered = post("wordpress\tplugin\tdemo\n".to_string()).await.unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
        assert!(bad.text().await.unwrap().starts_with("line 1: "));
        assert_eq!(served.settled(&plugin("2.0")).await.status(), StatusCode::NOT_FOUND);

        // a digest of any of the three kinds names the content and where it occurs
        for digest in [&sums.md5, &sums.sha256, &sums.blake3, &sums.blake3.to_uppercase()] {
            let lookup: Lookup = served.get(&format!("/digest/{digest}")).await.json().await.unwrap();
            assert_eq!(lookup.digest, digest.to_lowercase());
            let [content] = &lookup.contents[..] else { panic!("{lookup:?}") };
            assert_eq!((content.md5.as_str(), content.size, content.stored), (sums.md5.as_str(), 14, true));
            assert_eq!(content.occurrences, 3);
            let places: Vec<(&str, u32, Source, Checked, &str)> = content
                .releases
                .iter()
                .map(|o| (o.key.version(), o.revision, o.source, o.checked, o.path.as_str()))
                .collect();
            assert_eq!(
                places,
                [
                    ("1.0", 1, Source::WordpressOrg, Checked::Matched, "demo.php"),
                    ("1.0", 2, Source::Import, Checked::Unchecked, "demo.php"),
                    ("1.5", 1, Source::Import, Checked::Matched, "demo.php"),
                ]
            );
        }
        let capped: Lookup = served.get(&format!("/digest/{}?limit=1", sums.md5)).await.json().await.unwrap();
        assert_eq!((capped.contents[0].occurrences, capped.contents[0].releases.len()), (3, 1));
        // the algorithm named, a SHA-256 is not looked for among the BLAKE3 digests
        let other: Answered = served.get(&format!("/digest/{}?algo=blake3", sums.sha256)).await;
        assert_eq!(other.status(), StatusCode::NOT_FOUND);
        assert!(other.json::<Lookup>().await.unwrap().contents.is_empty());
        for bad in ["abc".to_string(), "g".repeat(32), format!("{}?algo=md5", sums.sha256)] {
            let refused: Answered = served.get(&format!("/digest/{bad}")).await;
            assert_eq!(refused.status(), StatusCode::BAD_REQUEST, "{bad}");
        }

        // a revoked token opens nothing more, and the worker stops when told
        assert!(token::revoke(&pool, "scanner").await.unwrap());
        assert_eq!(served.get(&plugin("1.0")).await.status(), StatusCode::UNAUTHORIZED);
        stopper.send(true).unwrap();
        time::timeout(SETTLE, working).await.unwrap().unwrap();
        serving.abort();
    }
}

# knownfiles — running the service

What a host needs to run `knownfiles serve` for clients on other
hosts. The design is in `plan.md`; this is the part around the binary.
Nothing here has been run in production yet: the unit and the proxy
below are the shape to start from, not a record of a deployment.

## What runs

One process, `knownfiles serve`: the API and the fetch worker beside
it. It needs

- a PostgreSQL database (16 is what it was built against),
- a directory for the store (contents and archives, by digest),
- a way out to the upstreams it fetches from (wordpress.org's
  `downloads.` and `api.` hosts, over HTTPS),
- and something in front of it that carries the TLS: it speaks plain
  HTTP and listens on `127.0.0.1:8437` unless told otherwise.

The database and the store belong together. The database names every
content by its digest and the store holds it; one without the other is
half a service, so they are moved, backed up and restored as a pair.

## Files and the account

A system account of its own, which owns the store and nothing else:

```
useradd --system --home-dir /var/lib/knownfiles --shell /usr/sbin/nologin knownfiles
install -d -o knownfiles -g knownfiles -m 0750 /var/lib/knownfiles/store
install -d -o root -g knownfiles -m 0750 /etc/knownfiles
install -o root -g knownfiles -m 0640 config.example.yaml /etc/knownfiles/config.yaml
install -m 0755 target/release/knownfiles /usr/local/bin/knownfiles
```

`config.example.yaml` has every key with its default. The two without
a default are the database URL and the store's root; with the account
above and a local server they are

```yaml
database:
  url: postgres:///knownfiles?host=/var/run/postgresql
store:
  root: /var/lib/knownfiles/store
```

The configuration holds no secret when the database is reached over
its socket as the account itself (peer authentication). A URL with a
password in it is why the file is not world-readable.

## The database

```
sudo -u postgres createuser knownfiles
sudo -u postgres createdb --owner knownfiles knownfiles
sudo -u knownfiles knownfiles -c /etc/knownfiles/config.yaml migrate
```

`migrate` is run by hand, before the first start and after an upgrade
that brings a migration: `serve` does not change the schema.

To start from a database filled elsewhere (the development one, say),
move both halves: a `pg_dump` of the database restored here, and the
store's directory copied to the root the configuration names. Tokens
come along with the dump; revoke the ones that should not work here.

## The unit

```ini
[Unit]
Description=knownfiles: vendor release data, API and fetch worker
After=network-online.target postgresql.service
Wants=network-online.target

[Service]
User=knownfiles
Group=knownfiles
ExecStart=/usr/local/bin/knownfiles --config /etc/knownfiles/config.yaml serve
Restart=on-failure
RestartSec=5
# the worker ends the job it holds within twenty seconds of a stop
TimeoutStopSec=30

NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6
RestrictNamespaces=yes
LockPersonality=yes
MemoryDenyWriteExecute=yes
SystemCallArchitectures=native
ReadWritePaths=/var/lib/knownfiles

[Install]
WantedBy=multi-user.target
```

A stop is a `SIGTERM`: the API finishes the requests it has, the
worker the release it is fetching. A job cut off anyway comes due
again by itself after half an hour.

An archive is fetched into the temporary directory before it is read
(`PrivateTmp` gives the service its own), up to 1 GiB, and a large
entry is spooled there on its way into the store: leave room for a few
gigabytes, or point `TMPDIR` at a directory that has it.

Everything the service says goes to its standard error, so to the
journal: a line per request (the client's label, the request, the
status, the milliseconds) and a line per release fetched or failed.

## TLS in front

Any reverse proxy that terminates TLS and passes the request on will
do. With nginx:

```nginx
server {
    listen 443 ssl;
    server_name knownfiles.example.org;
    ssl_certificate     /etc/ssl/knownfiles/fullchain.pem;
    ssl_certificate_key /etc/ssl/knownfiles/privkey.pem;

    location /v1/ {
        proxy_pass http://127.0.0.1:8437;
        proxy_http_version 1.1;
        # a bundle is streamed as it is answered, a release at a time
        proxy_buffering off;
        proxy_read_timeout 300s;
        client_max_body_size 1m;
    }
}
```

A bundle's request is a line per release, 5,000 at most, so well under
a megabyte. Its answer can be large (a core's manifest is several
hundred kilobytes, and a scan of a whole host asks for thousands of
releases, 250 to a request) and is written as the database answers,
which is what the unbuffered pass and the timeout are for.

The token is the only thing that tells clients apart, and it is sent
with every request: do not serve the API over plain HTTP beyond the
host itself, and do not log the `Authorization` header in the proxy.
Restricting the proxy to the fleet's addresses costs nothing and keeps
strangers from the health check too.

`GET /v1/health` asks for no token and answers `ok` when the database
does: the one URL for a monitor.

## Clients

A token per client host, so one can be revoked alone:

```
sudo -u knownfiles knownfiles -c /etc/knownfiles/config.yaml token add web01
sudo -u knownfiles knownfiles -c /etc/knownfiles/config.yaml token list
sudo -u knownfiles knownfiles -c /etc/knownfiles/config.yaml token revoke web01
```

`token add` prints the token once; only its SHA-256 is kept. On the
client it goes into a file only root reads, which wp-scanner is
pointed at:

```
wp-scanner --verify --manifests /var/cache/wp-scanner/manifests \
    --fetch --service https://knownfiles.example.org \
    --service-token-file /etc/wp-scanner/token /home
```

A request for a release the service has not read queues it, and the
worker fetches one release at a time with a pause between them (two
seconds unless configured). The first scan of a fleet therefore leaves
most of its releases pending: they are there on the next run, or on
the same one with wp-scanner's `--service-wait`. There is no limit on
how much a client may ask for beyond the 5,000 releases of one
request; a client that should not ask has its token revoked.

## Tending it

```
knownfiles -c /etc/knownfiles/config.yaml queue list
knownfiles -c /etc/knownfiles/config.yaml queue retry --failed
knownfiles -c /etc/knownfiles/config.yaml queue retry wordpress plugin akismet 5.3
knownfiles -c /etc/knownfiles/config.yaml check
```

- `queue list` shows what is not done: pending, being fetched, not
  published, given up on, each failure with its last error.
- A job is given up on after five attempts over about an hour and a
  half, and stays so. After an upstream's outage, `queue retry
  --failed` makes all of them due again. A single release, failed or
  recorded as not published, is retried by its key.
- An archive past one of the `ingest:` limits is given up on at once,
  with the limit as its error. If the release is what it should be,
  raise the limit in the configuration, restart, and retry it.
- `check` holds the releases that were never checked against their
  upstream's checksums; `check --again` also those that did not match.
- `digests --out FILE` writes the BLAKE3 of every content the releases
  hold, for the tool that builds an allowlist from it. Run `check`
  first: a release that was never checked is exported, one that
  differed is not.

Back up the database (`pg_dump`) and the store together. The store's
`archives/` holds every archive as it was fetched, so the contents and
the database's rows can be derived again from it; the reverse is not
true.

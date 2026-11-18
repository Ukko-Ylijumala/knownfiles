# knownfiles — running the service

What a host needs to run `knownfiles serve` for clients on other
hosts. The design is in `plan.md`; this is the part around the binary.
Nothing here has been run in production yet: the package and the unit
have been tried on a scratch Ubuntu 24.04 host, the proxy below not at
all.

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

## The Debian package

```
cargo deb            # target/debian/knownfiles_<version>_amd64.deb
apt install ./target/debian/knownfiles_<version>_amd64.deb
```

It depends on `postgresql` (16 or later) and does on the host what
the next section does by hand:

- a system account and group `knownfiles`, its home
  `/var/lib/knownfiles` (0750), which holds the store;
- `/etc/knownfiles/config.yaml`, a conffile, `root:knownfiles` 0640
  (a `dpkg-statoverride`): `config.example.yaml`, whose database URL
  and store root are already this layout;
- on the first install, the PostgreSQL role and database `knownfiles`
  when a server answers on `/var/run/postgresql`, port 5432, the one
  the configuration names. With none there it says what to run once
  there is, and the install goes on;
- `knownfiles migrate` as the account on every install and upgrade. A
  migration that fails leaves the package unconfigured and the service
  stopped: put right what it names, then `dpkg --configure knownfiles`;
- the unit `knownfiles.service`, installed but neither enabled nor
  started;
- `knownfiles(8)`, and this file and the README under
  `/usr/share/doc/knownfiles/`.

Then, once the clients have tokens:

```
systemctl enable --now knownfiles
```

An upgrade stops the service before the files are replaced, migrates,
and starts it again if it is enabled. A remove stops it; a purge also
drops the statoverride, and keeps the account, the database and
`/var/lib/knownfiles`, which are the data.

The commands beside the service run as its account, which the database
knows by peer authentication. They read `/etc/knownfiles/config.yaml`
unless `-c` names another or the current directory has a `config.yaml`
(a checkout's), which is looked for first:

```
sudo -u knownfiles knownfiles queue list
```

A store root elsewhere (a disk of its own) must be writable by the
account and named in the unit, which otherwise sees the whole file
system read-only:

```
systemctl edit knownfiles
    [Service]
    ReadWritePaths=/data/knownfiles
```

## By hand

### Files and the account

A system account of its own, which owns the store and nothing else:

```
useradd --system --home-dir /var/lib/knownfiles --shell /usr/sbin/nologin knownfiles
install -d -o knownfiles -g knownfiles -m 0750 /var/lib/knownfiles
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

### The database

```
sudo -u postgres createuser knownfiles
sudo -u postgres createdb --owner knownfiles --encoding UTF8 --template template0 knownfiles
sudo -u knownfiles knownfiles migrate
```

`migrate` is run by hand, before the first start and after an upgrade
that brings a migration: `serve` does not change the schema.

### The unit

The package's, [`debian/knownfiles.service`](../debian/knownfiles.service),
with `ExecStart=` pointed at `/usr/local/bin/knownfiles`, in
`/etc/systemd/system/`:

```
sed 's|/usr/bin/knownfiles|/usr/local/bin/knownfiles|' debian/knownfiles.service \
    >/etc/systemd/system/knownfiles.service
systemctl daemon-reload
systemctl enable --now knownfiles
```

## The service

`StateDirectory=` makes `/var/lib/knownfiles` the account's on every
start, and is the one directory the service may write besides its own
`/tmp`; the rest of the file system is read-only to it, and the unit
takes away what a server of HTTP and PostgreSQL has no use for.

A stop is a `SIGTERM`: the API finishes the requests it has, the
worker the release it is fetching. A job cut off anyway comes due
again by itself after half an hour.

An archive is fetched into the temporary directory before it is read
(`PrivateTmp` gives the service its own), up to 1 GiB, and a large
entry is spooled there on its way into the store: leave room for a few
gigabytes, or point `TMPDIR` at a directory that has it (where `/tmp`
is a tmpfs, as on Debian 13, it is memory).

Everything the service says goes to its standard error, so to the
journal: a line per request (the client's label, the request, the
status, the milliseconds) and a line per release fetched or failed.

## Starting from another host's database

The database and the store are moved as a pair: a dump of the one, a
copy of the other. The package has made an empty database by then,
which the dump replaces:

```
pg_dump -Fc knownfiles >knownfiles.dump             # on the source host

systemctl stop knownfiles
sudo -u postgres dropdb knownfiles
sudo -u postgres createdb --owner knownfiles --encoding UTF8 --template template0 knownfiles
sudo -u knownfiles pg_restore --no-owner --no-privileges -d knownfiles knownfiles.dump
rsync -a source:/path/to/store/ /var/lib/knownfiles/store/
chown -R knownfiles:knownfiles /var/lib/knownfiles/store
sudo -u knownfiles knownfiles migrate
systemctl start knownfiles
```

`--no-owner` makes the account the owner of what is restored, whatever
role owned it where the dump was made. Tokens come along with the
dump; revoke the ones that should not work here.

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
sudo -u knownfiles knownfiles token add web01
sudo -u knownfiles knownfiles token list
sudo -u knownfiles knownfiles token revoke web01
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
sudo -u knownfiles knownfiles queue list
sudo -u knownfiles knownfiles queue retry --failed
sudo -u knownfiles knownfiles queue retry wordpress plugin akismet 5.3
sudo -u knownfiles knownfiles check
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

// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
Identify: which release an archive is, by what is in it. A release
says what it is in a file of its own: WordPress core in
`wp-includes/version.php`, a plugin in the header of its main file, a
Composer package in `composer.json`. The archive's file name is a
second witness, not the key: where it gives a version too, the two must
agree, and where they do not the archive is refused, since nothing says
which is right.

Where the archive was filed (the hint) decides between readings: a
plugin with a `composer.json` is a plugin under `wp-plugins` and a
package under `composer`. A hint nothing in the archive bears out falls
back on the file name alone, as the upstream names its archives, and
only then on whatever else the archive says it is.
*/

use std::io::Read;

use anyhow::{Result, bail};
use knownfiles_model::{Ecosystem, Kind, ReleaseKey};
use serde::Deserialize;

use crate::ingest::Contents;
use crate::store::{Shelf, Store};

/// The most read of a file that is parsed whole (`composer.json`, `version.php`).
const TEXT_MAX: u64 = 4 * 1024 * 1024;
/// How far into a file WordPress itself looks for a plugin's or theme's header.
const HEADER_MAX: u64 = 8 * 1024;
/// What may stand before a header's field on its line: comment marks and blanks.
const HEADER_LEAD: &[char] = &[' ', '\t', '/', '*', '#', '@'];
/// What a header's value is cleared of at its end.
const HEADER_TAILS: &[&str] = &["*/", "?>"];
/// What may stand between a name and a version in an archive's file name.
const NAME_SEPS: &[char] = &['.', '-'];

const WP_CORE_NAME: &str = "wordpress";
const WP_VERSION_PHP: &str = "wp-includes/version.php";
const WP_VERSION_VAR: &str = "$wp_version";
const WP_LOCALE_VAR: &str = "$wp_local_package";
const WP_PLUGIN_FIELD: &str = "Plugin Name";
const WP_THEME_FIELD: &str = "Theme Name";
const WP_VERSION_FIELD: &str = "Version";
const WP_THEME_CSS: &str = "style.css";
const PHP_EXTENSION: &str = ".php";
const DRUPAL_CORE_NAME: &str = "drupal";
/// Drupal 8 and later, and the line its version is on.
const DRUPAL_PHP: &str = "core/lib/Drupal.php";
const DRUPAL_CONST: &str = "const VERSION";
/// Drupal 7 and earlier.
const DRUPAL7_INC: &str = "includes/bootstrap.inc";
const DRUPAL7_DEFINE: &str = "define('VERSION'";
const COMPOSER_JSON: &str = "composer.json";

/// Where a version was read, for the message when two disagree.
const FROM_NAME: &str = "the archive's file name";
const FROM_DIR: &str = "the archive's directory";

/// The readings in the order they are believed when no hint picks one.
static DETECTORS: &[Detector] = &[wp_core, drupal_core, wp_plugin, wp_theme, composer];

type Detector = fn(&Tree, &str) -> Result<Option<Claim>>;

/// The part of a `composer.json` that is read.
#[derive(Debug, Deserialize)]
struct ComposerJson {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    version: Option<String>,
}

/// One reading of what an archive is, with every version it was given and where each was read.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Claim {
    ecosystem: Ecosystem,
    kind: Kind,
    slug: String,
    variant: String,
    versions: Vec<(String, &'static str)>,
}

/// An archive's files, read from the store, under its leading directory if it has one.
struct Tree<'a> {
    contents: &'a Contents,
    store: &'a dyn Store,
    /// Empty, or the leading directory with its `/`.
    root: String,
}

impl Claim {
    fn new(ecosystem: Ecosystem, kind: Kind, slug: &str) -> Self {
        Self { ecosystem, kind, slug: slug.to_string(), variant: String::new(), versions: Vec::new() }
    }

    fn version(mut self, version: Option<&str>, from: &'static str) -> Self {
        if let Some(version) = version {
            self.versions.push((version.to_string(), from));
        }
        self
    }

    /// The key, if a version was given and no two given differ.
    fn key(self) -> Result<ReleaseKey> {
        let Self { ecosystem, kind, slug, variant, versions } = self;
        let Some((version, from)) = versions.first() else {
            bail!("it is {ecosystem}/{kind}/{slug}, but nothing in it or in its name gives a version");
        };
        if let Some((other, elsewhere)) = versions.iter().find(|(other, _)| other != version) {
            bail!("it is {ecosystem}/{kind}/{slug}, but {from} says version {version} and {elsewhere} says {other}");
        }
        Ok(ReleaseKey::new(ecosystem, kind, &slug, version, &variant)?)
    }
}

impl<'a> Tree<'a> {
    fn new(contents: &'a Contents, store: &'a dyn Store) -> Self {
        let root: String = contents.top().map(|top| format!("{top}/")).unwrap_or_default();
        Self { contents, store, root }
    }

    /// The leading directory's name.
    fn top(&self) -> Option<&str> {
        self.root.strip_suffix('/')
    }

    /// Up to `max` bytes of the file at `path` under the root, as text; [None] if it is not there.
    fn text(&self, path: &str, max: u64) -> Result<Option<String>> {
        let Some(sums) = self.contents.files.get(&format!("{}{path}", self.root)) else {
            return Ok(None);
        };
        let mut bytes: Vec<u8> = Vec::new();
        self.store.get(Shelf::Blob, &sums.blake3)?.take(max).read_to_end(&mut bytes)?;
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }

    /// The names of the files directly under the root.
    fn root_files(&self) -> impl Iterator<Item = &str> {
        self.contents
            .files
            .keys()
            .filter_map(|path| path.strip_prefix(self.root.as_str()))
            .filter(|name| !name.contains('/'))
    }
}

/// The value of `field` in a WordPress file header: `Version` of ` * Version: 5.3`.
fn header<'a>(text: &'a str, field: &str) -> Option<&'a str> {
    text.split(['\n', '\r']).find_map(|line| {
        let (name, value) = line.trim_start_matches(HEADER_LEAD).split_once(':')?;
        if !name.eq_ignore_ascii_case(field) {
            return None;
        }
        let mut value: &str = value.trim();
        for tail in HEADER_TAILS {
            value = value.strip_suffix(tail).unwrap_or(value).trim_end();
        }
        (!value.is_empty()).then_some(value)
    })
}

/// The quoted value on the line that begins with `lead`: `6.4.3` of `$wp_version = '6.4.3';`.
fn assigned<'a>(text: &'a str, lead: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let rest: &str = line.trim_start().strip_prefix(lead)?;
        let open: usize = rest.find(['\'', '"'])?;
        let (quote, value) = (rest[open..].chars().next()?, &rest[open + 1..]);
        Some(&value[..value.find(quote)?])
    })
}

/// What follows `name` and a separator in `stem`: `5.3` of `akismet.5.3` after `akismet`.
fn after<'a>(stem: &'a str, name: &str) -> Option<&'a str> {
    let rest: &str = match stem.get(..name.len()) {
        Some(begins) if begins.eq_ignore_ascii_case(name) => &stem[name.len()..],
        _ => return None,
    };
    rest.strip_prefix(NAME_SEPS).filter(|version| !version.is_empty())
}

fn wp_core(tree: &Tree, stem: &str) -> Result<Option<Claim>> {
    let Some(text) = tree.text(WP_VERSION_PHP, TEXT_MAX)? else {
        return Ok(None);
    };
    let mut claim = Claim::new(Ecosystem::Wordpress, Kind::Core, WP_CORE_NAME)
        .version(assigned(&text, WP_VERSION_VAR), WP_VERSION_PHP);
    claim.variant = assigned(&text, WP_LOCALE_VAR).unwrap_or_default().to_string();
    // a localized build's name ends with its locale, which is not the version's
    let named: Option<&str> = after(stem, WP_CORE_NAME).map(|version| {
        match version.strip_suffix(claim.variant.as_str()).and_then(|v| v.strip_suffix(NAME_SEPS)) {
            Some(plain) if !claim.variant.is_empty() => plain,
            _ => version,
        }
    });
    Ok(Some(claim.version(named, FROM_NAME)))
}

fn drupal_core(tree: &Tree, stem: &str) -> Result<Option<Claim>> {
    let (text, lead, from) = match tree.text(DRUPAL_PHP, TEXT_MAX)? {
        Some(text) => (text, DRUPAL_CONST, DRUPAL_PHP),
        None => match tree.text(DRUPAL7_INC, TEXT_MAX)? {
            Some(text) => (text, DRUPAL7_DEFINE, DRUPAL7_INC),
            None => return Ok(None),
        },
    };
    // other software has an includes/bootstrap.inc too: only the version's line makes it Drupal
    let Some(version) = assigned(&text, lead) else {
        return Ok(None);
    };
    let claim = Claim::new(Ecosystem::Drupal, Kind::Core, DRUPAL_CORE_NAME)
        .version(Some(version), from)
        .version(after(stem, DRUPAL_CORE_NAME), FROM_NAME);
    Ok(Some(claim))
}

/**
A plugin or a theme, whose header was found: named by the archive's
directory, as WordPress names it once installed. An archive without a
directory has only its file name to go by.
*/
fn wp_component(tree: &Tree, stem: &str, kind: Kind, versions: Vec<String>) -> Claim {
    let slug: &str = match tree.top() {
        Some(top) => top,
        None => stem.split_once('.').map_or(stem, |(slug, _)| slug),
    };
    let mut claim = Claim::new(Ecosystem::Wordpress, kind, slug);
    for version in &versions {
        claim = claim.version(Some(version), "its header");
    }
    claim.version(after(stem, slug), FROM_NAME)
}

fn wp_plugin(tree: &Tree, stem: &str) -> Result<Option<Claim>> {
    // every PHP file beside the main one may bear a header; the one named as the plugin is believed first
    let own: Option<String> = tree.top().map(|top| format!("{top}{PHP_EXTENSION}"));
    let mut found: Vec<(bool, Option<String>)> = Vec::new();
    for name in tree.root_files().filter(|name| name.ends_with(PHP_EXTENSION)) {
        let Some(text) = tree.text(name, HEADER_MAX)? else { continue };
        if header(&text, WP_PLUGIN_FIELD).is_some() {
            let is_own: bool = own.as_deref().is_some_and(|own| own.eq_ignore_ascii_case(name));
            found.push((is_own, header(&text, WP_VERSION_FIELD).map(str::to_string)));
        }
    }
    if found.is_empty() {
        return Ok(None);
    }
    if found.iter().any(|(is_own, _)| *is_own) {
        found.retain(|(is_own, _)| *is_own);
    }
    let versions: Vec<String> = found.into_iter().filter_map(|(_, version)| version).collect();
    Ok(Some(wp_component(tree, stem, Kind::Plugin, versions)))
}

fn wp_theme(tree: &Tree, stem: &str) -> Result<Option<Claim>> {
    let Some(text) = tree.text(WP_THEME_CSS, HEADER_MAX)? else {
        return Ok(None);
    };
    if header(&text, WP_THEME_FIELD).is_none() {
        return Ok(None);
    }
    let versions: Vec<String> = header(&text, WP_VERSION_FIELD).map(str::to_string).into_iter().collect();
    Ok(Some(wp_component(tree, stem, Kind::Theme, versions)))
}

/**
A Composer package: its `composer.json` has its name, and rarely its
version. The file name has the version after the name, written
`vendor-package` or `package` alone. The archive's directory is asked
last and only for something that begins as a version does, as an
upstream's is often named after a commit.
*/
fn composer(tree: &Tree, stem: &str) -> Result<Option<Claim>> {
    let Some(text) = tree.text(COMPOSER_JSON, TEXT_MAX)? else {
        return Ok(None);
    };
    let Ok(ComposerJson { name: Some(name), version }) = serde_json::from_str(&text) else {
        return Ok(None);
    };
    let package: &str = name.split_once('/').map_or(name.as_str(), |(_, package)| package);
    let named: Option<&str> = after(stem, &name.replace('/', "-")).or_else(|| after(stem, package));
    let mut claim = Claim::new(Ecosystem::Composer, Kind::Package, &name)
        .version(version.as_deref(), COMPOSER_JSON)
        .version(named, FROM_NAME);
    if claim.versions.is_empty() {
        let dir: Option<&str> = tree
            .top()
            .and_then(|top| after(top, package))
            .filter(|version| version.starts_with(|c: char| c.is_ascii_digit()));
        claim = claim.version(dir, FROM_DIR);
    }
    Ok(Some(claim))
}

/// What the file name alone says an archive filed as `kind` of `ecosystem` is, as its upstream names them.
fn by_name(ecosystem: Ecosystem, kind: Kind, stem: &str) -> Option<Claim> {
    let (slug, version) = match (ecosystem, kind) {
        (Ecosystem::Wordpress, Kind::Core) => (WP_CORE_NAME, after(stem, WP_CORE_NAME)?),
        (Ecosystem::Drupal, Kind::Core) => (DRUPAL_CORE_NAME, after(stem, DRUPAL_CORE_NAME)?),
        (Ecosystem::Wordpress, Kind::Plugin | Kind::Theme) => stem.split_once('.')?,
        (Ecosystem::App, Kind::Package) => stem.rsplit_once('-')?,
        _ => return None,
    };
    Some(Claim::new(ecosystem, kind, slug).version(Some(version), FROM_NAME))
}

/**
The release the archive read as `contents` is. `stem` is its file name
without the format's ending; `hint` is what it was filed as, if it was
filed as anything.
*/
pub fn identify(
    contents: &Contents,
    store: &dyn Store,
    stem: &str,
    hint: Option<(Ecosystem, Kind)>,
) -> Result<ReleaseKey> {
    let tree = Tree::new(contents, store);
    let mut claims: Vec<Claim> = Vec::new();
    for detect in DETECTORS {
        claims.extend(detect(&tree, stem)?);
    }
    if let Some((ecosystem, kind)) = hint {
        if let Some(at) = claims.iter().position(|c| (c.ecosystem, c.kind) == (ecosystem, kind)) {
            return claims.swap_remove(at).key();
        }
        if let Some(claim) = by_name(ecosystem, kind, stem) {
            return claim.key();
        }
    }
    match claims.into_iter().next() {
        Some(claim) => claim.key(),
        None => bail!("nothing in it says what it is, and its name {stem:?} does not either"),
    }
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use miniutils::ScratchDir;

    use super::*;
    use crate::archive::ArchiveFormat;
    use crate::hash::Sums;
    use crate::store::DirStore;

    const PLUGIN: &[u8] = b"<?php\n/**\n * Plugin Name: Demo\n * Version: 2.5.3\n */\n";
    const VERSION_PHP: &[u8] = b"<?php\n/**\n * @global string $wp_version\n */\n$wp_version = '6.4.3';\n";
    const COMPOSER: &[u8] = br#"{"name": "acme/demo-lib"}"#;

    /// Sets the tests' scratch directories apart: they run at once.
    static SCRATCH_SEQ: AtomicUsize = AtomicUsize::new(0);

    const WP_PLUGIN: Option<(Ecosystem, Kind)> = Some((Ecosystem::Wordpress, Kind::Plugin));
    const WP_CORE: Option<(Ecosystem, Kind)> = Some((Ecosystem::Wordpress, Kind::Core));
    const DRUPAL: Option<(Ecosystem, Kind)> = Some((Ecosystem::Drupal, Kind::Core));
    const PACKAGE: Option<(Ecosystem, Kind)> = Some((Ecosystem::Composer, Kind::Package));
    const APP: Option<(Ecosystem, Kind)> = Some((Ecosystem::App, Kind::Package));

    /// A store with `files` in it, and them as an archive's contents.
    fn read(scratch: &ScratchDir, files: &[(&str, &[u8])]) -> (DirStore, Contents) {
        let store = DirStore::open(&scratch.join("store")).unwrap();
        let sums = |data: &[u8]| Sums {
            size: data.len() as u64,
            md5: String::new(),
            sha256: String::new(),
            blake3: blake3::hash(data).to_hex().to_string(),
            sha1: None,
            sha512: None,
        };
        let mut map: BTreeMap<String, Sums> = BTreeMap::new();
        for (path, data) in files {
            let sums: Sums = sums(data);
            store.put(Shelf::Blob, &sums.blake3, &mut &data[..]).unwrap();
            map.insert(path.to_string(), sums);
        }
        let contents = Contents {
            name: "x.zip".to_string(),
            format: ArchiveFormat::Zip,
            whole: sums(b""),
            files: map,
            skipped: Vec::new(),
        };
        (store, contents)
    }

    /// The key `files` under the name `stem` and `hint` are identified as, or the refusal.
    fn id(files: &[(&str, &[u8])], stem: &str, hint: Option<(Ecosystem, Kind)>) -> Result<String, String> {
        let seq: usize = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let scratch = ScratchDir::new(&format!("knownfiles-identify-{seq}"));
        let (store, contents) = read(&scratch, files);
        identify(&contents, &store, stem, hint).map(|key| key.to_string()).map_err(|e| format!("{e:#}"))
    }

    fn ok(key: &str) -> Result<String, String> {
        Ok(key.to_string())
    }

    #[test]
    fn a_header_and_an_assignment_are_read() {
        let text = "<?php\r\n/*\r\nPlugin Name: Demo\r\n * Version: 1.2 */\n# Author:  \n";
        assert_eq!(header(text, "Plugin Name"), Some("Demo"));
        assert_eq!(header(text, "version"), Some("1.2"));
        assert_eq!(header(text, "Author"), None);
        assert_eq!(header(text, "Name"), None);
        let php = " * @global string $wp_version\n$wp_version = '6.4.3';\n$wp_local_package = \"fi\";\n";
        assert_eq!(assigned(php, "$wp_version"), Some("6.4.3"));
        assert_eq!(assigned(php, "$wp_local_package"), Some("fi"));
        assert_eq!(assigned("define('VERSION', '7.103');", DRUPAL7_DEFINE), Some("7.103"));
        assert_eq!(assigned("  const VERSION = '10.2.3';", DRUPAL_CONST), Some("10.2.3"));
        assert_eq!(assigned(php, "$wp_db_version"), None);
        assert_eq!(after("akismet.5.3", "akismet"), Some("5.3"));
        assert_eq!(after("Akismet-5.3", "akismet"), Some("5.3"));
        assert_eq!(after("akismet", "akismet"), None);
        assert_eq!(after("akismets.5.3", "akismet"), None);
    }

    #[test]
    fn the_contents_name_a_release_and_the_file_name_must_not_differ() {
        let plugin: &[(&str, &[u8])] = &[("demo/demo.php", PLUGIN), ("demo/readme.txt", b"")];
        // the name gives no version, gives it another way, or is something else altogether
        assert_eq!(id(plugin, "demo", WP_PLUGIN), ok("wordpress/plugin/demo/2.5.3"));
        assert_eq!(id(plugin, "demo-2.5.3", WP_PLUGIN), ok("wordpress/plugin/demo/2.5.3"));
        assert_eq!(id(plugin, "demo.2.5.3", WP_PLUGIN), ok("wordpress/plugin/demo/2.5.3"));
        assert_eq!(id(plugin, "download", None), ok("wordpress/plugin/demo/2.5.3"));
        let differs: String = id(plugin, "demo.2.5.4", WP_PLUGIN).unwrap_err();
        assert!(differs.contains("its header says version 2.5.3"), "{differs}");
        assert!(differs.contains("the archive's file name says 2.5.4"), "{differs}");
        // the file named as the plugin is its main file, whatever else has a header
        let two: &[(&str, &[u8])] =
            &[("demo/demo.php", PLUGIN), ("demo/other.php", b"<?php // Plugin Name: X\n// Version: 9\n")];
        assert_eq!(id(two, "demo", WP_PLUGIN), ok("wordpress/plugin/demo/2.5.3"));
        // no header: the name, as wordpress.org writes it
        let bare: &[(&str, &[u8])] = &[("demo/demo.php", b"<?php\n")];
        assert_eq!(id(bare, "demo.1.0", WP_PLUGIN), ok("wordpress/plugin/demo/1.0"));
        assert!(id(bare, "demo", WP_PLUGIN).is_err());
        assert!(id(bare, "demo.1.0", None).is_err());

        let theme: &[(&str, &[u8])] = &[("twenty/style.css", b"/*\nTheme Name: Twenty\nVersion: 2.1\n*/\n")];
        assert_eq!(id(theme, "twenty.2.1", None), ok("wordpress/theme/twenty/2.1"));
    }

    #[test]
    fn cores_say_their_version_themselves() {
        let wp: &[(&str, &[u8])] = &[("wordpress/wp-includes/version.php", VERSION_PHP)];
        assert_eq!(id(wp, "wordpress-6.4.3", WP_CORE), ok("wordpress/core/wordpress/6.4.3"));
        assert_eq!(id(wp, "latest", None), ok("wordpress/core/wordpress/6.4.3"));
        assert!(id(wp, "wordpress-6.4.2", WP_CORE).is_err());
        let fi: Vec<u8> = [VERSION_PHP, b"$wp_local_package = 'fi';\n"].concat();
        let localized: &[(&str, &[u8])] = &[("wordpress/wp-includes/version.php", &fi)];
        assert_eq!(id(localized, "wordpress-6.4.3-fi", WP_CORE), ok("wordpress/core/wordpress/6.4.3@fi"));

        let d10: &[(&str, &[u8])] =
            &[("drupal-10.2.3/core/lib/Drupal.php", b"<?php\nclass Drupal {\n  const VERSION = '10.2.3';\n}\n")];
        assert_eq!(id(d10, "drupal-10.2.3", DRUPAL), ok("drupal/core/drupal/10.2.3"));
        let d7: &[(&str, &[u8])] =
            &[("drupal-7.103/includes/bootstrap.inc", b"<?php\ndefine('VERSION', '7.103');\n")];
        assert_eq!(id(d7, "drupal-7.103", None), ok("drupal/core/drupal/7.103"));
        let not_drupal: &[(&str, &[u8])] = &[("x/includes/bootstrap.inc", b"<?php\n")];
        assert!(id(not_drupal, "x", None).is_err());
    }

    #[test]
    fn a_package_is_named_by_its_composer_json_and_filed_by_the_hint() {
        let package: &[(&str, &[u8])] = &[("demo-lib-2.0.1/composer.json", COMPOSER)];
        let key = ok("composer/package/acme/demo-lib/2.0.1");
        assert_eq!(id(package, "acme-demo-lib.2.0.1", PACKAGE), key);
        assert_eq!(id(package, "demo-lib-2.0.1", PACKAGE), key);
        // a name that is another package's says nothing: the directory does
        assert_eq!(id(package, "other-lib.9", PACKAGE), key);
        // filed where it is not what the hint says, it is still what it says itself
        assert_eq!(id(package, "demo-lib-2.0.1", DRUPAL), key);
        let unversioned: &[(&str, &[u8])] = &[("acme-demo-lib-0a1b2c3/composer.json", COMPOSER)];
        assert!(id(unversioned, "other-lib.9", PACKAGE).unwrap_err().contains("gives a version"));
        let own: &[(&str, &[u8])] = &[("composer.json", br#"{"name": "acme/demo-lib", "version": "2.0.1"}"#)];
        assert_eq!(id(own, "x", PACKAGE), key);
        assert!(id(own, "acme-demo-lib.2.0.2", PACKAGE).is_err());

        // a plugin that is a package too is whichever it was filed as, and a plugin if it was not filed
        let both: &[(&str, &[u8])] = &[("demo/demo.php", PLUGIN), ("demo/composer.json", COMPOSER)];
        assert_eq!(id(both, "demo.2.5.3", WP_PLUGIN), ok("wordpress/plugin/demo/2.5.3"));
        assert_eq!(id(both, "acme-demo-lib.2.5.3", PACKAGE), ok("composer/package/acme/demo-lib/2.5.3"));
        assert_eq!(id(both, "demo.2.5.3", None), ok("wordpress/plugin/demo/2.5.3"));
        // an application is what its file name says, whatever it bundles
        assert_eq!(id(both, "demo-1.0", APP), ok("app/package/demo/1.0"));
        assert!(id(&[("x/readme.txt", b"")], "x", None).unwrap_err().contains("nothing in it says"));
    }
}

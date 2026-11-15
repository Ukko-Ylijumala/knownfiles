// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
The release key: ecosystem, kind, slug, version and variant, which
together name one release everywhere, in the database, on the wire and
in a client's cache. A key exists only validated: its parts are plain
names that can be a file name, a column of a tab-separated line or a
query parameter without quoting, so nothing an install's headers claim
can steer a path or a request.
*/

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use strum::{Display, EnumIter, EnumString};
use thiserror::Error;

use crate::ecosystem::Ecosystem;

/// The longest one part of a key may be, a slug's segment counted as a part.
const MAX_PART_LEN: usize = 128;
/// What separates the fields of a key written as a line.
const FIELD_SEP: char = '\t';
/// What separates the segments of a slug that has two.
const SLUG_SEP: char = '/';
/// The fields a key's line has without and with a variant.
const LINE_FIELDS: usize = 4;
const LINE_FIELDS_VARIANT: usize = 5;

/**
What a component is within its ecosystem. One set for all of them,
since the names overlap (a plugin is one in WordPress and in Joomla);
[Ecosystem::kinds] says which an ecosystem has.
*/
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Display, EnumString, EnumIter,
    Serialize, Deserialize,
)]
#[strum(serialize_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// The system itself; its slug is the ecosystem's name.
    Core,
    Plugin,
    Theme,
    Component,
    Module,
    Template,
    Library,
    Language,
    /// A Joomla package of extensions, a Composer package, a standalone application.
    Package,
    /// Joomla's `file` extension type.
    File,
}

/// Why a key could not be made.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum KeyError {
    #[error("{0}: no such ecosystem")]
    Ecosystem(String),
    #[error("{0}: no such kind")]
    Kind(String),
    #[error("{ecosystem} has no kind {kind}")]
    KindOfEcosystem { ecosystem: Ecosystem, kind: Kind },
    #[error("{0:?}: not a slug for {1} {2}")]
    Slug(String, Ecosystem, Kind),
    #[error("{0:?}: not a version")]
    Version(String),
    #[error("{0:?}: not a variant")]
    Variant(String),
    #[error("a key is {LINE_FIELDS} or {LINE_FIELDS_VARIANT} tab-separated fields, not {0}")]
    Fields(usize),
}

/// One release's name. Made by [ReleaseKey::new] or parsed from a line; never unvalidated.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "RawKey")]
pub struct ReleaseKey {
    ecosystem: Ecosystem,
    kind: Kind,
    slug: String,
    version: String,
    variant: String,
}

/// A key as it arrives, before validation.
#[derive(Debug, Deserialize)]
struct RawKey {
    ecosystem: Ecosystem,
    kind: Kind,
    slug: String,
    version: String,
    #[serde(default)]
    variant: String,
}

impl Ecosystem {
    /// The kinds of component the ecosystem has.
    pub fn kinds(self) -> &'static [Kind] {
        match self {
            Ecosystem::Wordpress => &[Kind::Core, Kind::Plugin, Kind::Theme],
            Ecosystem::Joomla => &[
                Kind::Core, Kind::Component, Kind::Module, Kind::Plugin, Kind::Template,
                Kind::Library, Kind::Language, Kind::Package, Kind::File,
            ],
            Ecosystem::Drupal => &[Kind::Core, Kind::Module, Kind::Theme],
            Ecosystem::Composer | Ecosystem::App => &[Kind::Package],
        }
    }

    /**
    How many segments a slug of this kind has. Two where one name does
    not identify the component: a Composer package is `vendor/package`,
    a Joomla plugin `group/element`, a Joomla module or template
    `site/name` or `administrator/name`.
    */
    fn slug_segments(self, kind: Kind) -> usize {
        match (self, kind) {
            (Ecosystem::Composer, _) => 2,
            (Ecosystem::Joomla, Kind::Plugin | Kind::Module | Kind::Template) => 2,
            _ => 1,
        }
    }
}

impl ReleaseKey {
    /**
    The key of a release, or why these parts are not one. A WordPress
    slug is lowercased (wordpress.org's always are, and a directory
    found as `Avada` is the product `avada`); a core's slug must be its
    ecosystem's name. `variant` is the locale of a localized build,
    empty otherwise.
    */
    pub fn new(
        ecosystem: Ecosystem,
        kind: Kind,
        slug: &str,
        version: &str,
        variant: &str,
    ) -> Result<Self, KeyError> {
        if !ecosystem.kinds().contains(&kind) {
            return Err(KeyError::KindOfEcosystem { ecosystem, kind });
        }
        let slug: String = match ecosystem {
            Ecosystem::Wordpress => slug.to_ascii_lowercase(),
            _ => slug.to_string(),
        };
        let segments = slug.split(SLUG_SEP);
        let slug_ok: bool = segments.clone().count() == ecosystem.slug_segments(kind)
            && segments.clone().all(plain_part)
            && (kind != Kind::Core || slug == ecosystem.to_string());
        if !slug_ok {
            return Err(KeyError::Slug(slug, ecosystem, kind));
        }
        if !plain_part(version) {
            return Err(KeyError::Version(version.to_string()));
        }
        if !variant.is_empty() && !plain_part(variant) {
            return Err(KeyError::Variant(variant.to_string()));
        }
        Ok(Self {
            ecosystem,
            kind,
            slug,
            version: version.to_string(),
            variant: variant.to_string(),
        })
    }

    /// The key of a core release: the slug is the ecosystem's name.
    pub fn core(ecosystem: Ecosystem, version: &str, variant: &str) -> Result<Self, KeyError> {
        Self::new(ecosystem, Kind::Core, &ecosystem.to_string(), version, variant)
    }

    pub fn ecosystem(&self) -> Ecosystem {
        self.ecosystem
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn slug(&self) -> &str {
        &self.slug
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    /// The locale of a localized build; empty for the release as such.
    pub fn variant(&self) -> &str {
        &self.variant
    }

    /**
    The key as one tab-separated line without its line break:
    ecosystem, kind, slug, version, and the variant when there is one.
    What a client sends to ask for a release; [FromStr] reads it back.
    */
    pub fn to_line(&self) -> String {
        let Self { ecosystem, kind, slug, version, variant } = self;
        let mut line: String = format!("{ecosystem}{FIELD_SEP}{kind}{FIELD_SEP}{slug}{FIELD_SEP}{version}");
        if !variant.is_empty() {
            line.push(FIELD_SEP);
            line.push_str(variant);
        }
        line
    }
}

/// For a log line or a message: `wordpress/plugin/akismet/5.3`, a variant after `@`.
impl fmt::Display for ReleaseKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { ecosystem, kind, slug, version, variant } = self;
        write!(f, "{ecosystem}/{kind}/{slug}/{version}")?;
        match variant.is_empty() {
            true => Ok(()),
            false => write!(f, "@{variant}"),
        }
    }
}

impl FromStr for ReleaseKey {
    type Err = KeyError;

    /// A key from its line, as [ReleaseKey::to_line] writes it.
    fn from_str(line: &str) -> Result<Self, KeyError> {
        let fields: Vec<&str> = line.split(FIELD_SEP).collect();
        let (ecosystem, kind, slug, version, variant) = match fields[..] {
            [e, k, s, v] => (e, k, s, v, ""),
            [e, k, s, v, variant] => (e, k, s, v, variant),
            _ => return Err(KeyError::Fields(fields.len())),
        };
        let ecosystem: Ecosystem =
            ecosystem.parse().map_err(|_| KeyError::Ecosystem(ecosystem.to_string()))?;
        let kind: Kind = kind.parse().map_err(|_| KeyError::Kind(kind.to_string()))?;
        Self::new(ecosystem, kind, slug, version, variant)
    }
}

impl TryFrom<RawKey> for ReleaseKey {
    type Error = KeyError;

    fn try_from(raw: RawKey) -> Result<Self, KeyError> {
        Self::new(raw.ecosystem, raw.kind, &raw.slug, &raw.version, &raw.variant)
    }
}

/**
Whether a part of a key is a plain name: ASCII letters, digits and
`. _ + - ~`, not empty, not hidden, not long. The rule wp-scanner's
manifest cache files releases under, so a key that is one here is a
file name there.
*/
pub fn plain_part(part: &str) -> bool {
    !part.is_empty()
        && !part.starts_with('.')
        && part.len() <= MAX_PART_LEN
        && part
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-' | '~'))
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use strum::IntoEnumIterator;

    use super::*;

    fn key(e: Ecosystem, k: Kind, slug: &str, version: &str) -> Result<ReleaseKey, KeyError> {
        ReleaseKey::new(e, k, slug, version, "")
    }

    #[test]
    fn a_wordpress_slug_is_lowercase_and_a_core_is_named_for_its_ecosystem() {
        let avada = key(Ecosystem::Wordpress, Kind::Theme, "Avada", "7.15.3").unwrap();
        assert_eq!(avada.slug(), "avada");
        assert_eq!(avada, key(Ecosystem::Wordpress, Kind::Theme, "avada", "7.15.3").unwrap());
        assert_eq!(avada.to_string(), "wordpress/theme/avada/7.15.3");

        let core = ReleaseKey::core(Ecosystem::Wordpress, "6.4.3", "fi").unwrap();
        assert_eq!((core.slug(), core.variant()), ("wordpress", "fi"));
        assert_eq!(core.to_string(), "wordpress/core/wordpress/6.4.3@fi");
        assert_eq!(ReleaseKey::core(Ecosystem::Joomla, "5.2.0", "").unwrap().slug(), "joomla");
        assert!(matches!(
            key(Ecosystem::Wordpress, Kind::Core, "core", "6.4.3"),
            Err(KeyError::Slug(..))
        ));
        // other ecosystems keep a slug as given
        let joomla = key(Ecosystem::Joomla, Kind::Component, "com_Foo", "1.0").unwrap();
        assert_eq!(joomla.slug(), "com_Foo");
    }

    #[test]
    fn every_ecosystem_has_its_kinds_and_refuses_the_others() {
        for ecosystem in Ecosystem::iter() {
            assert!(!ecosystem.kinds().is_empty(), "{ecosystem}");
            for kind in Kind::iter() {
                let slug: String = match (kind, ecosystem.slug_segments(kind)) {
                    (Kind::Core, _) => ecosystem.to_string(),
                    (_, 2) => "a/b".to_string(),
                    _ => "a".to_string(),
                };
                let made = key(ecosystem, kind, &slug, "1.0");
                match ecosystem.kinds().contains(&kind) {
                    true => assert!(made.is_ok(), "{ecosystem} {kind}: {made:?}"),
                    false => assert_eq!(made, Err(KeyError::KindOfEcosystem { ecosystem, kind })),
                }
            }
        }
        assert!(ReleaseKey::core(Ecosystem::Composer, "1.0", "").is_err());
    }

    #[test]
    fn a_slug_has_the_segments_its_kind_needs() {
        assert!(key(Ecosystem::Composer, Kind::Package, "doctrine/dbal", "3.10.6").is_ok());
        assert!(key(Ecosystem::Joomla, Kind::Plugin, "system/cache", "5.2.0").is_ok());
        assert!(key(Ecosystem::Joomla, Kind::Module, "administrator/mod_menu", "5.2.0").is_ok());
        for (e, k, bad) in [
            (Ecosystem::Composer, Kind::Package, "dbal"),
            (Ecosystem::Composer, Kind::Package, "a/b/c"),
            (Ecosystem::Joomla, Kind::Plugin, "cache"),
            (Ecosystem::Joomla, Kind::Component, "site/com_x"),
            (Ecosystem::Wordpress, Kind::Plugin, "akismet/akismet"),
            (Ecosystem::Wordpress, Kind::Plugin, ""),
            (Ecosystem::Wordpress, Kind::Plugin, ".."),
            (Ecosystem::Wordpress, Kind::Plugin, ".hidden"),
            (Ecosystem::Wordpress, Kind::Plugin, "a b"),
            (Ecosystem::Wordpress, Kind::Plugin, "a\tb"),
            (Ecosystem::Composer, Kind::Package, "a/"),
            (Ecosystem::Composer, Kind::Package, "../b"),
        ] {
            assert!(matches!(key(e, k, bad, "1.0"), Err(KeyError::Slug(..))), "{e} {k} {bad:?}");
        }
        let long: String = "a".repeat(MAX_PART_LEN + 1);
        assert!(key(Ecosystem::Wordpress, Kind::Plugin, &long, "1.0").is_err());
        assert!(key(Ecosystem::Wordpress, Kind::Plugin, &long[1..], "1.0").is_ok());
    }

    #[test]
    fn a_version_and_a_variant_are_plain_names() {
        for bad in ["", "..", ".1", "1.0/x", "1.0 beta", "1\n"] {
            assert_eq!(
                key(Ecosystem::Wordpress, Kind::Plugin, "akismet", bad),
                Err(KeyError::Version(bad.to_string())),
            );
        }
        assert!(key(Ecosystem::Wordpress, Kind::Plugin, "akismet", "5.3-beta+1~rc").is_ok());
        assert!(ReleaseKey::core(Ecosystem::Wordpress, "6.4.3", "en_US").is_ok());
        assert_eq!(
            ReleaseKey::core(Ecosystem::Wordpress, "6.4.3", "fi/x"),
            Err(KeyError::Variant("fi/x".to_string())),
        );
    }

    #[test]
    fn json_goes_through_the_same_validation() {
        let k = ReleaseKey::core(Ecosystem::Wordpress, "6.4.3", "fi").unwrap();
        let json: String = serde_json::to_string(&k).unwrap();
        assert_eq!(
            json,
            r#"{"ecosystem":"wordpress","kind":"core","slug":"wordpress","version":"6.4.3","variant":"fi"}"#
        );
        assert_eq!(serde_json::from_str::<ReleaseKey>(&json).unwrap(), k);
        // the variant may be left out; the slug is normalised, and refused when it is no slug
        let theme: ReleaseKey = serde_json::from_str(
            r#"{"ecosystem":"wordpress","kind":"theme","slug":"Avada","version":"7.15.3"}"#,
        )
        .unwrap();
        assert_eq!((theme.slug(), theme.variant()), ("avada", ""));
        let bad = r#"{"ecosystem":"wordpress","kind":"plugin","slug":"../etc","version":"1"}"#;
        assert!(serde_json::from_str::<ReleaseKey>(bad).is_err());
    }

    #[test]
    fn the_line_round_trips() {
        let plain = key(Ecosystem::Wordpress, Kind::Plugin, "akismet", "5.3").unwrap();
        assert_eq!(plain.to_line(), "wordpress\tplugin\takismet\t5.3");
        let localized = ReleaseKey::core(Ecosystem::Wordpress, "6.4.3", "fi").unwrap();
        assert_eq!(localized.to_line(), "wordpress\tcore\twordpress\t6.4.3\tfi");
        let composer = key(Ecosystem::Composer, Kind::Package, "doctrine/dbal", "3.10.6").unwrap();
        for k in [plain, localized, composer] {
            assert_eq!(k.to_line().parse(), Ok(k));
        }
        // a line as a host writes it is normalised like any other key
        assert_eq!(
            "wordpress\ttheme\tAvada\t7.15.3".parse::<ReleaseKey>().unwrap().slug(),
            "avada"
        );
        assert_eq!("wordpress\tplugin\takismet".parse::<ReleaseKey>(), Err(KeyError::Fields(3)));
        assert_eq!("a\tb\tc\td\te\tf".parse::<ReleaseKey>(), Err(KeyError::Fields(6)));
        assert_eq!(
            "wp\tplugin\takismet\t5.3".parse::<ReleaseKey>(),
            Err(KeyError::Ecosystem("wp".to_string())),
        );
        assert_eq!(
            "wordpress\tdropin\tx\t1".parse::<ReleaseKey>(),
            Err(KeyError::Kind("dropin".to_string())),
        );
    }
}

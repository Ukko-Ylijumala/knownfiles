// Copyright (c) 2026 Mikko Tanner. All rights reserved.

//! The ecosystems a release can belong to: the first part of every release key.

use serde::{Deserialize, Serialize};
use strum::{Display, EnumIter, EnumString};

/**
Where a component comes from and whose rules name it. The names are
the database's `ecosystem` enum and the first field of a key on the
wire, so a variant is added with a migration and never renamed.
*/
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Display, EnumString, EnumIter,
    Serialize, Deserialize,
)]
#[strum(serialize_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum Ecosystem {
    Wordpress,
    Joomla,
    Drupal,
    /// A Composer package, its slug `vendor/package`.
    Composer,
    /// A standalone application or library that belongs to none of the others.
    App,
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use strum::IntoEnumIterator;

    use super::*;

    #[test]
    fn names_round_trip() {
        for ecosystem in Ecosystem::iter() {
            let name = ecosystem.to_string();
            assert_eq!(name, name.to_lowercase());
            assert_eq!(Ecosystem::from_str(&name), Ok(ecosystem));
        }
        assert!(Ecosystem::from_str("WordPress").is_err());
    }
}

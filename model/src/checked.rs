// Copyright (c) 2026 Mikko Tanner. All rights reserved.

//! The verdict of the cross-check: a release held against the checksums its upstream
//! publishes for it. Recorded with the release and told with everything served of it.

use serde::{Deserialize, Serialize};
use strum::{Display, EnumIter, EnumString};

/// A release against its upstream's checksums, as the database's `release.checked` has it.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Display, EnumString, EnumIter, Serialize,
    Deserialize,
)]
#[strum(serialize_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum Checked {
    /// Not held against anything yet, or nothing publishes checksums for its kind.
    #[default]
    Unchecked,
    /// The same files with the same contents.
    Matched,
    /**
    Every file it has is as listed, but the upstream lists files it
    does not have: a published list made from more than went into the
    archive. Nothing in it is other than the upstream says.
    */
    Subset,
    /// A content is not one listed for its path, or a file is not listed at all.
    Differed,
    /// The upstream publishes checksums for its kind, but none for this release.
    Unpublished,
}

impl Checked {
    /// Whether everything the release holds is as its upstream lists it.
    pub fn is_as_published(self) -> bool {
        matches!(self, Checked::Matched | Checked::Subset)
    }
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use strum::IntoEnumIterator;

    use super::*;

    #[test]
    fn a_verdict_reads_back_from_its_name() {
        for checked in Checked::iter() {
            assert_eq!(checked.to_string().parse(), Ok(checked));
        }
        assert_eq!(Checked::Differed.to_string(), "differed");
        assert_eq!(serde_json::to_string(&Checked::Subset).unwrap(), r#""subset""#);
        assert!(Checked::Subset.is_as_published() && !Checked::Unchecked.is_as_published());
    }
}

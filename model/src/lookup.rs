// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
The lookup of a digest: what the service knows a content as, and where
it occurs. JSON on the wire. A digest names one content in practice,
but the answer is a list: MD5 is not unique by design any more, and a
digest of 64 hex digits is looked up as SHA-256 and as BLAKE3 unless
the algorithm is named.
*/

use serde::{Deserialize, Serialize};

use crate::checked::Checked;
use crate::key::ReleaseKey;
use crate::manifest::Source;

/// The answer to a lookup of one digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lookup {
    /// The digest as it was looked up: lowercase hex.
    pub digest: String,
    /// The contents that have it; none if it is not known.
    pub contents: Vec<Content>,
}

/// One content the service has read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Content {
    pub blake3: String,
    pub sha256: String,
    pub md5: String,
    /// In bytes.
    pub size: u64,
    /// Whether the content itself is kept, not its digests alone.
    pub stored: bool,
    /// In how many places of how many releases it occurs; `releases` may show fewer.
    pub occurrences: u64,
    pub releases: Vec<Occurrence>,
}

/// One place a content occurs: a file of a release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Occurrence {
    #[serde(flatten)]
    pub key: ReleaseKey,
    pub revision: u32,
    /// Where the release's archive came from.
    pub source: Source,
    pub checked: Checked,
    /// The file's path, relative to the component.
    pub path: String,
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::digest::Algo;
    use crate::ecosystem::Ecosystem;

    #[test]
    fn a_lookup_is_json_that_reads_back() {
        let hex = |byte: &str, algo: Algo| byte.repeat(algo.hex_len() / 2);
        let occurrence = Occurrence {
            key: ReleaseKey::core(Ecosystem::Wordpress, "6.4.3", "fi").unwrap(),
            revision: 1,
            source: Source::WordpressOrg,
            checked: Checked::Matched,
            path: "wp-includes/version.php".to_string(),
        };
        let lookup = Lookup {
            digest: hex("a1", Algo::Md5),
            contents: vec![Content {
                blake3: hex("c3", Algo::Blake3),
                sha256: hex("b2", Algo::Sha256),
                md5: hex("a1", Algo::Md5),
                size: 2817,
                stored: true,
                occurrences: 7,
                releases: vec![occurrence],
            }],
        };
        let json: String = serde_json::to_string(&lookup).unwrap();
        let place = r#"{"ecosystem":"wordpress","kind":"core","slug":"wordpress","version":"6.4.3","variant":"fi","revision":1,"source":"wordpress.org","checked":"matched","path":"wp-includes/version.php"}"#;
        assert!(json.contains(place), "{json}");
        assert_eq!(serde_json::from_str::<Lookup>(&json).unwrap(), lookup);
        // a key that is none is refused where it is read
        let faked: String = json.replace(r#""slug":"wordpress""#, r#""slug":"../etc""#);
        assert!(serde_json::from_str::<Lookup>(&faked).is_err());
    }
}

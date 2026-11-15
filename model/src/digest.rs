// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
The digests a file is known by, as lowercase hex. Three algorithms:
BLAKE3 is the store's own identity and the malware scanner's allowlist,
SHA-256 and MD5 are what the upstreams publish and what clients without
a BLAKE3 implementation can compute.
*/

use serde::{Deserialize, Serialize};
use strum::{Display, EnumIter, EnumString};

/// The length of a digest in hex digits, per algorithm.
const MD5_HEX_LEN: usize = 32;
const SHA256_HEX_LEN: usize = 64;
const BLAKE3_HEX_LEN: usize = 64;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Display, EnumString, EnumIter,
    Serialize, Deserialize,
)]
#[strum(serialize_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum Algo {
    Md5,
    Sha256,
    Blake3,
}

/**
One file's digests. A list per algorithm, because an upstream may
accept several for one path (wordpress.org lists every digest a
re-released tag had) and may give none (core publishes MD5 alone). A
release this service ingested itself has exactly one of each.
*/
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Digests {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub md5: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sha256: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blake3: Vec<String>,
}

impl Algo {
    /// How many hex digits a digest of this algorithm has.
    pub const fn hex_len(self) -> usize {
        match self {
            Algo::Md5 => MD5_HEX_LEN,
            Algo::Sha256 => SHA256_HEX_LEN,
            Algo::Blake3 => BLAKE3_HEX_LEN,
        }
    }

    /**
    The algorithms a digest of `len` hex digits can be of. The length
    does not always tell: SHA-256 and BLAKE3 are both 64, so a lookup
    by a bare digest tries each.
    */
    pub fn of_hex_len(len: usize) -> &'static [Algo] {
        match len {
            MD5_HEX_LEN => &[Algo::Md5],
            SHA256_HEX_LEN => &[Algo::Sha256, Algo::Blake3],
            _ => &[],
        }
    }

    /// The digest as this crate keeps it, lowercase; [None] when `hex` is not one of this algorithm.
    pub fn normalize(self, hex: &str) -> Option<String> {
        (hex.len() == self.hex_len() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| hex.to_ascii_lowercase())
    }
}

impl Digests {
    pub fn of(&self, algo: Algo) -> &[String] {
        match algo {
            Algo::Md5 => &self.md5,
            Algo::Sha256 => &self.sha256,
            Algo::Blake3 => &self.blake3,
        }
    }

    pub fn of_mut(&mut self, algo: Algo) -> &mut Vec<String> {
        match algo {
            Algo::Md5 => &mut self.md5,
            Algo::Sha256 => &mut self.sha256,
            Algo::Blake3 => &mut self.blake3,
        }
    }

    /// Whether `hex` is among this file's digests of `algo`, in either case of hex.
    pub fn accepts(&self, algo: Algo, hex: &str) -> bool {
        self.of(algo).iter().any(|d| d.eq_ignore_ascii_case(hex))
    }
}

/// Bytes as the lowercase hex this crate keeps digests in.
pub fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        hex.push(DIGITS[usize::from(byte >> 4)] as char);
        hex.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    hex
}

/// The bytes a hex digest stands for; [None] unless it is an even number of hex digits.
pub fn from_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok()).collect()
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use strum::IntoEnumIterator;

    use super::*;

    #[test]
    fn a_digest_is_hex_of_its_algorithms_length() {
        let md5 = "17E2CCFC834D691BC68CC5C64F9BED89";
        assert_eq!(Algo::Md5.normalize(md5).as_deref(), Some("17e2ccfc834d691bc68cc5c64f9bed89"));
        assert_eq!(Algo::Sha256.normalize(md5), None);
        assert_eq!(Algo::Md5.normalize(&md5.replace('7', "g")), None);
        assert_eq!(Algo::Md5.normalize(""), None);
        for algo in Algo::iter() {
            let zeros: String = to_hex(&vec![0u8; algo.hex_len() / 2]);
            assert_eq!(algo.normalize(&zeros), Some(zeros.clone()));
            assert!(Algo::of_hex_len(zeros.len()).contains(&algo));
        }
        assert_eq!(Algo::of_hex_len(64), [Algo::Sha256, Algo::Blake3]);
        assert!(Algo::of_hex_len(40).is_empty());
        assert_eq!(to_hex(&[0x00, 0x9f, 0xa0, 0xff]), "009fa0ff");
        assert_eq!(from_hex("009FA0ff"), Some(vec![0x00, 0x9f, 0xa0, 0xff]));
        assert_eq!(from_hex(""), Some(Vec::new()));
        for bad in ["0", "0g", "+f", "é0"] {
            assert_eq!(from_hex(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_file_accepts_any_of_its_digests() {
        let mut d = Digests::default();
        d.of_mut(Algo::Md5).extend(["aa".repeat(16), "bb".repeat(16)]);
        assert!(d.accepts(Algo::Md5, &"BB".repeat(16)));
        assert!(!d.accepts(Algo::Md5, &"cc".repeat(16)));
        assert!(!d.accepts(Algo::Sha256, &"aa".repeat(16)));
        assert_eq!(d.of(Algo::Md5).len(), 2);
    }
}

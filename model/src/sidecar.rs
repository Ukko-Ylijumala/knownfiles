// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
The archive manifest: a JSON file beside a release archive that says
what is in it, so that paths, sizes and digests can be read without
opening the archive. It describes the archive as it is: paths are the
archive's own, leading directory and all, and nothing is said about
which release it is. `<archive>.manifest.json` is its name.

The entries are sorted by path, so the same archive always gives the
same file.
*/

use serde::{Deserialize, Serialize};
use strum::{Display, EnumString};

/// The version of this JSON's shape, in its `format` field.
pub const SIDECAR_FORMAT: u32 = 1;
/// What an archive's manifest is named after the archive's own name.
pub const SIDECAR_SUFFIX: &str = ".manifest.json";

/// One archive's content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveManifest {
    pub format: u32,
    pub archive: ArchiveInfo,
    /// The regular files, with their digests.
    pub files: Vec<FileRecord>,
    /// Symbolic and hard links: no content of their own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<LinkRecord>,
    /// Entries that are neither a file, a directory nor a link (a device, a FIFO), by path.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other: Vec<OtherRecord>,
}

/**
The archive file itself. Its digests are of the file as fetched, in
every algorithm an upstream publishes one in, so the archive can still
be checked against its origin after its content has been stored some
other way.
*/
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveInfo {
    /// The file's name, without a directory.
    pub name: String,
    pub size: u64,
    pub md5: String,
    pub sha1: String,
    pub sha256: String,
    pub sha512: String,
    pub blake3: String,
}

/// One regular file in an archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRecord {
    #[serde(flatten)]
    pub path: EntryPath,
    pub size: u64,
    pub md5: String,
    pub sha256: String,
    pub blake3: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkRecord {
    #[serde(flatten)]
    pub path: EntryPath,
    pub kind: LinkKind,
    /// What the link points at, as the archive has it; not UTF-8 bytes replaced.
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtherRecord {
    #[serde(flatten)]
    pub path: EntryPath,
    /// The entry's type, as the archive's format names it.
    pub kind: String,
}

/**
An entry's path. JSON has no way to carry bytes that are not UTF-8, so
such a path is given twice: `path` with the offending bytes replaced,
for a reader, and `path_hex` with the bytes as they are.
*/
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EntryPath {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_hex: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Display, EnumString, Serialize, Deserialize)]
#[strum(serialize_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum LinkKind {
    Symlink,
    Hardlink,
}

impl EntryPath {
    /// The path of an entry from its bytes in the archive.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        match str::from_utf8(bytes) {
            Ok(path) => Self { path: path.to_string(), path_hex: None },
            Err(_) => Self {
                path: String::from_utf8_lossy(bytes).into_owned(),
                path_hex: Some(crate::digest::to_hex(bytes)),
            },
        }
    }
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_that_is_not_utf8_is_given_twice() {
        let plain = EntryPath::from_bytes(b"akismet/akismet.php");
        assert_eq!(serde_json::to_string(&plain).unwrap(), r#"{"path":"akismet/akismet.php"}"#);
        let odd = EntryPath::from_bytes(b"a/\xe4.php");
        assert_eq!(odd.path, "a/\u{fffd}.php");
        assert_eq!(odd.path_hex.as_deref(), Some("612fe42e706870"));
        let json: String = serde_json::to_string(&odd).unwrap();
        assert_eq!(serde_json::from_str::<EntryPath>(&json).unwrap(), odd);
    }

    #[test]
    fn empty_lists_are_left_out_and_read_back() {
        let digest = |n: usize| "0".repeat(n);
        let manifest = ArchiveManifest {
            format: SIDECAR_FORMAT,
            archive: ArchiveInfo {
                name: "akismet.5.3.zip".to_string(),
                size: 10,
                md5: digest(32),
                sha1: digest(40),
                sha256: digest(64),
                sha512: digest(128),
                blake3: digest(64),
            },
            files: vec![FileRecord {
                path: EntryPath::from_bytes(b"akismet/akismet.php"),
                size: 3,
                md5: digest(32),
                sha256: digest(64),
                blake3: digest(64),
            }],
            links: Vec::new(),
            other: Vec::new(),
        };
        let json: String = serde_json::to_string(&manifest).unwrap();
        assert!(!json.contains("links") && !json.contains("other"), "{json}");
        assert!(json.contains(r#"{"path":"akismet/akismet.php","size":3,"md5":"#), "{json}");
        assert_eq!(serde_json::from_str::<ArchiveManifest>(&json).unwrap(), manifest);
    }
}

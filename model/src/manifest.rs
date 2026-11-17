// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
The manifest: one release's files with their sizes and digests, as a
text file. A header line names the format and the source, then one
tab-separated line per file, the path relative to the component (the
install root for a core) first. `-` stands for what the source does
not give, a comma separates the digests a path may have.

Two formats are read, and either is written:

- format 1, wp-scanner's own: `path`, `md5`, `sha256`;
- format 2: `path`, `size`, `blake3`, `sha256`, `md5`.

A line with fewer columns than its format has is a file with the rest
unknown, and columns past them are ignored, so a later format can add
to the right. A line that begins with `#` and has no tab is a comment.
*/

use std::collections::BTreeMap;
use std::fmt::Write;

use serde::{Deserialize, Serialize};
use strum::{Display, EnumString};
use thiserror::Error;

use crate::digest::{Algo, Digests};

/// The header lines, each followed by the source.
const HEADER_V1: &str = "# wp-scanner manifest 1 source=";
const HEADER_V2: &str = "# knownfiles manifest 2 source=";
/// What stands for a size or a digest the source does not give.
const ABSENT: &str = "-";
const COLUMN_SEP: char = '\t';
const DIGEST_SEP: char = ',';
/// The digest columns after the path, per format; format 2 has the size before them.
const DIGESTS_V1: [Algo; 2] = [Algo::Md5, Algo::Sha256];
const DIGESTS_V2: [Algo; 3] = [Algo::Blake3, Algo::Sha256, Algo::Md5];

/// Which of the two text formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Format {
    /// wp-scanner's: readable by every wp-scanner that has `--verify`.
    V1,
    #[default]
    V2,
}

/**
Where a manifest's content comes from. The first four are the sources
wp-scanner writes and reads in format 1 (a wp-scanner up to 0.3 refuses
a file whose source is any other).
*/
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Display, EnumString, Serialize, Deserialize,
)]
#[strum(serialize_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// wordpress.org's release, or its published checksums for it.
    #[strum(serialize = "wordpress.org")]
    #[serde(rename = "wordpress.org")]
    WordpressOrg,
    /// A theme or plugin a core bundles, from the core release's manifest.
    Core,
    /// The upstream has no such release: nothing to compare with.
    Unpublished,
    /// Nothing is known about the release.
    #[default]
    Unknown,
    /// An archive read from a local collection, its origin not recorded.
    Import,
}

/// One file of a release.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// In bytes; [None] when the source gives digests alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(flatten)]
    pub digests: Digests,
}

/// A release's files, by path relative to the component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub source: Source,
    pub files: BTreeMap<String, Entry>,
}

/// Why a text is not a manifest. Lines count from 1, the header being the first.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ManifestError {
    #[error("no manifest header on the first line")]
    Header,
    #[error("{0:?}: no such source")]
    Source(String),
    #[error("line {line}: {value:?} is not a size")]
    Size { line: usize, value: String },
    #[error("line {line}: {value:?} is not a {algo} digest")]
    Digest { line: usize, algo: Algo, value: String },
}

impl Format {
    /// The format a request names by its number, `1` or `2`.
    pub fn of_number(number: u8) -> Option<Self> {
        match number {
            1 => Some(Format::V1),
            2 => Some(Format::V2),
            _ => None,
        }
    }

    fn header(self) -> &'static str {
        match self {
            Format::V1 => HEADER_V1,
            Format::V2 => HEADER_V2,
        }
    }

    fn has_size(self) -> bool {
        self == Format::V2
    }

    fn digests(self) -> &'static [Algo] {
        match self {
            Format::V1 => &DIGESTS_V1,
            Format::V2 => &DIGESTS_V2,
        }
    }

    /// The format a first line announces, and the source that follows it.
    fn of_header(line: &str) -> Option<(Self, &str)> {
        [Format::V1, Format::V2]
            .into_iter()
            .find_map(|f| line.strip_prefix(f.header()).map(|source| (f, source)))
    }
}

impl Manifest {
    /// The record of a release the upstream has nothing for.
    pub fn unpublished() -> Self {
        Self { source: Source::Unpublished, files: BTreeMap::new() }
    }

    /// Whether `text` begins as a manifest of either format: the cheap test a cache makes of a file.
    pub fn is_header(text: &str) -> bool {
        text.lines().next().is_some_and(|line| Format::of_header(line).is_some())
    }

    /// A manifest file's text, in either format.
    pub fn parse(text: &str) -> Result<Self, ManifestError> {
        let mut lines = text.lines();
        let (format, source) =
            lines.next().and_then(Format::of_header).ok_or(ManifestError::Header)?;
        let source: Source =
            source.trim().parse().map_err(|_| ManifestError::Source(source.trim().to_string()))?;
        let mut files: BTreeMap<String, Entry> = BTreeMap::new();
        // the header is line 1
        for (n, line) in lines.enumerate().map(|(i, line)| (i + 2, line)) {
            // a comment has no column: a shipped file whose name begins with `#` is a line with its columns
            if line.is_empty() || (line.starts_with('#') && !line.contains(COLUMN_SEP)) {
                continue;
            }
            let mut cols = line.split(COLUMN_SEP);
            let path: &str = cols.next().unwrap_or_default();
            let mut entry = Entry::default();
            if format.has_size() {
                entry.size = parse_size(cols.next(), n)?;
            }
            for &algo in format.digests() {
                *entry.digests.of_mut(algo) = parse_digests(cols.next(), algo, n)?;
            }
            files.insert(path.to_string(), entry);
        }
        Ok(Self { source, files })
    }

    /**
    The manifest as its file. A path with a tab or a line break in it
    would not read back as one line: it is left out, which no release
    has been seen to need. Format 1 has no column for a size or a
    BLAKE3 digest, so writing it drops them.
    */
    pub fn to_text(&self, format: Format) -> String {
        let mut out: String = format!("{}{}\n", format.header(), self.source);
        for (path, entry) in self.files.iter().filter(|(path, _)| !path.contains(['\t', '\n', '\r'])) {
            out.push_str(path);
            if format.has_size() {
                // writing to a String does not fail
                let _ = match entry.size {
                    Some(size) => write!(out, "{COLUMN_SEP}{size}"),
                    None => write!(out, "{COLUMN_SEP}{ABSENT}"),
                };
            }
            for &algo in format.digests() {
                out.push(COLUMN_SEP);
                out.push_str(&join_digests(entry.digests.of(algo)));
            }
            out.push('\n');
        }
        out
    }

    /**
    The files under `prefix` (`wp-content/themes/<slug>/`, say, in a
    core's manifest) as a manifest of their own, relative to it, its
    source the core; [None] when there are none.
    */
    pub fn bundled(&self, prefix: &str) -> Option<Self> {
        let files: BTreeMap<String, Entry> = self
            .files
            .iter()
            .filter_map(|(path, e)| path.strip_prefix(prefix).map(|rel| (rel.to_string(), e.clone())))
            .collect();
        (!files.is_empty()).then_some(Self { source: Source::Core, files })
    }
}

fn parse_size(col: Option<&str>, line: usize) -> Result<Option<u64>, ManifestError> {
    match col.map(str::trim) {
        None | Some("") | Some(ABSENT) => Ok(None),
        Some(col) => col
            .parse()
            .map(Some)
            .map_err(|_| ManifestError::Size { line, value: col.to_string() }),
    }
}

fn parse_digests(col: Option<&str>, algo: Algo, line: usize) -> Result<Vec<String>, ManifestError> {
    match col.map(str::trim) {
        None | Some("") | Some(ABSENT) => Ok(Vec::new()),
        Some(col) => col
            .split(DIGEST_SEP)
            .map(|hex| {
                algo.normalize(hex)
                    .ok_or_else(|| ManifestError::Digest { line, algo, value: hex.to_string() })
            })
            .collect(),
    }
}

fn join_digests(digests: &[String]) -> String {
    match digests.is_empty() {
        true => ABSENT.to_string(),
        false => digests.join(&DIGEST_SEP.to_string()),
    }
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use super::*;

    /**
    Exploit Scanner 1.5.2 as wp-scanner 0.3.2 files it under
    `--manifests`: made from its fixture of wordpress.org's checksum
    JSON (fetched in October 2026) by its own rule for the file.
    */
    const EXPLOIT_SCANNER_V1: &str =
        include_str!("../tests/fixtures/exploit-scanner-1.5.2.manifest1");

    fn hex(byte: &str, algo: Algo) -> String {
        byte.repeat(algo.hex_len() / 2)
    }

    /// A release as this service has it after reading the archive: a size and one digest of each.
    fn ingested() -> Manifest {
        let entry = |size: u64, byte: &str| Entry {
            size: Some(size),
            digests: Digests {
                md5: vec![hex(byte, Algo::Md5)],
                sha256: vec![hex(byte, Algo::Sha256)],
                blake3: vec![hex(byte, Algo::Blake3)],
            },
        };
        Manifest {
            source: Source::WordpressOrg,
            files: [
                ("akismet.php".to_string(), entry(2817, "a1")),
                ("views/notice.php".to_string(), entry(0, "b2")),
                ("#notes.php".to_string(), entry(7, "c3")),
            ]
            .into(),
        }
    }

    #[test]
    fn a_wp_scanner_manifest_reads_and_writes_back_the_same() {
        let m = Manifest::parse(EXPLOIT_SCANNER_V1).expect("the fixture parses");
        assert_eq!(m.source, Source::WordpressOrg);
        assert_eq!(m.files.len(), 81);
        let main: &Entry = &m.files["exploit-scanner.php"];
        assert_eq!(main.digests.md5, ["17e2ccfc834d691bc68cc5c64f9bed89"]);
        assert_eq!(main.digests.sha256.len(), 1);
        assert!(main.digests.blake3.is_empty());
        assert_eq!(main.size, None);
        assert!(m.files.contains_key("hashes-3.7.10.php"));
        assert_eq!(m.to_text(Format::V1), EXPLOIT_SCANNER_V1);
        assert!(Manifest::is_header(EXPLOIT_SCANNER_V1));
    }

    #[test]
    fn format_2_round_trips_and_format_1_keeps_what_it_has_columns_for() {
        let m: Manifest = ingested();
        let text: String = m.to_text(Format::V2);
        assert!(text.starts_with("# knownfiles manifest 2 source=wordpress.org\n"), "{text}");
        let line: String = format!(
            "akismet.php\t2817\t{}\t{}\t{}\n",
            hex("a1", Algo::Blake3),
            hex("a1", Algo::Sha256),
            hex("a1", Algo::Md5)
        );
        assert!(text.contains(&line), "{text}");
        assert_eq!(Manifest::parse(&text), Ok(m.clone()));

        let v1: Manifest = Manifest::parse(&m.to_text(Format::V1)).unwrap();
        assert_eq!(v1.files.keys().collect::<Vec<_>>(), m.files.keys().collect::<Vec<_>>());
        for (path, entry) in &v1.files {
            assert_eq!(entry.size, None, "{path}");
            assert!(entry.digests.blake3.is_empty(), "{path}");
            assert_eq!(entry.digests.md5, m.files[path].digests.md5);
            assert_eq!(entry.digests.sha256, m.files[path].digests.sha256);
        }
    }

    #[test]
    fn what_a_source_does_not_give_is_a_dash_and_several_digests_a_list() {
        let md5_a: String = hex("aa", Algo::Md5);
        let md5_b: String = hex("bb", Algo::Md5);
        let text: String = format!("{HEADER_V1}wordpress.org\nindex.php\t{md5_a},{md5_b}\t-\n");
        let m: Manifest = Manifest::parse(&text).unwrap();
        assert_eq!(m.files["index.php"].digests.md5, [md5_a.clone(), md5_b]);
        assert!(m.files["index.php"].digests.sha256.is_empty());
        assert_eq!(m.to_text(Format::V1), text);
        assert!(m.to_text(Format::V2).contains(&format!("index.php\t-\t-\t-\t{md5_a},")));

        // fewer columns than the format has, and more
        let short: Manifest = Manifest::parse(&format!("{HEADER_V2}import\na.php\t12\nb.php\n")).unwrap();
        assert_eq!(short.source, Source::Import);
        assert_eq!(short.files["a.php"], Entry { size: Some(12), ..Entry::default() });
        assert_eq!(short.files["b.php"], Entry::default());
        let wide: String = format!("{HEADER_V1}core\na.php\t{md5_a}\t-\tlater\tcolumns\n");
        assert_eq!(Manifest::parse(&wide).unwrap().files["a.php"].digests.md5, [md5_a.as_str()]);
        // a digest is kept lowercase
        let upper: String = format!("{HEADER_V1}core\na.php\t{}\n", md5_a.to_uppercase());
        assert_eq!(Manifest::parse(&upper).unwrap().files["a.php"].digests.md5, [md5_a]);
    }

    #[test]
    fn comments_odd_names_and_an_unpublished_release() {
        // a name beginning with `#` is a file, a line without columns a comment
        let m: Manifest = ingested();
        let text: String = m.to_text(Format::V2).replace("akismet.php", "# by hand\n\nakismet.php");
        assert_eq!(Manifest::parse(&text), Ok(m.clone()));
        // a name that is no line is left out
        let mut odd: Manifest = m;
        odd.files.insert("a\tb.php".into(), Entry::default());
        odd.files.insert("a\nb.php".into(), Entry::default());
        for format in [Format::V1, Format::V2] {
            assert_eq!(Manifest::parse(&odd.to_text(format)).map(|m| m.files.len()), Ok(3));
        }

        let none = Manifest::unpublished();
        assert_eq!(none.to_text(Format::V1), format!("{HEADER_V1}unpublished\n"));
        for format in [Format::V1, Format::V2] {
            assert_eq!(Manifest::parse(&none.to_text(format)), Ok(none.clone()));
        }
    }

    #[test]
    fn what_is_not_a_manifest_says_why() {
        assert_eq!(Manifest::parse(""), Err(ManifestError::Header));
        assert_eq!(Manifest::parse("index.php\tab\t-\n"), Err(ManifestError::Header));
        assert!(!Manifest::is_header("garbage"));
        assert_eq!(
            Manifest::parse(&format!("{HEADER_V1}elsewhere\n")),
            Err(ManifestError::Source("elsewhere".to_string())),
        );
        assert_eq!(
            Manifest::parse(&format!("{HEADER_V1}core\n# note\nindex.php\tab\t-\n")),
            Err(ManifestError::Digest { line: 3, algo: Algo::Md5, value: "ab".to_string() }),
        );
        assert_eq!(
            Manifest::parse(&format!("{HEADER_V2}core\nindex.php\tbig\n")),
            Err(ManifestError::Size { line: 2, value: "big".to_string() }),
        );
        // the columns are the format's: an MD5 where format 2 has BLAKE3 is refused
        let md5: String = hex("aa", Algo::Md5);
        assert!(matches!(
            Manifest::parse(&format!("{HEADER_V2}core\nindex.php\t1\t{md5}\n")),
            Err(ManifestError::Digest { line: 2, algo: Algo::Blake3, .. }),
        ));
    }

    #[test]
    fn a_bundled_component_is_cut_out_of_its_core() {
        let entry = Entry::default();
        let core = Manifest {
            source: Source::WordpressOrg,
            files: [
                ("wp-login.php".to_string(), entry.clone()),
                ("wp-content/themes/twentytwo/style.css".to_string(), entry),
            ]
            .into(),
        };
        let bundled: Manifest = core.bundled("wp-content/themes/twentytwo/").expect("the theme");
        assert_eq!(bundled.source, Source::Core);
        assert_eq!(bundled.files.keys().collect::<Vec<_>>(), ["style.css"]);
        assert!(core.bundled("wp-content/themes/other/").is_none());
    }
}

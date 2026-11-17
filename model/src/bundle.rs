// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
The bundle: many releases asked for in one request and answered in one
text. The request is a key's line per release. The answer is a header
line, then per release, in the order asked, one tab-separated line

`release`, status, lines, revision, verdict, the key's own fields

followed by that many lines, which are the release's manifest when it
was found; and last a line `end` with the number of releases, so an
answer cut short is not taken for a whole one. Revision and verdict
are `-` for a release that was not found.
*/

use std::fmt::Write;

use strum::{Display, EnumIter, EnumString};
use thiserror::Error;

use crate::checked::Checked;
use crate::key::{KeyError, ReleaseKey};
use crate::manifest::{Format, Manifest, ManifestError};

/// The answer's first line.
const HEADER: &str = "# knownfiles bundle 1";
/// What a release's line and the last line begin with.
const RELEASE: &str = "release";
const END: &str = "end";
/// What stands for the revision and the verdict of a release that was not found.
const ABSENT: &str = "-";
const FIELD_SEP: char = '\t';
const LINE_END: char = '\n';
/// The fields of a release's line before its key: the word, status, lines, revision, verdict.
const LEAD_FIELDS: usize = 5;

/// What the service has to say of one release that was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Display, EnumString, EnumIter)]
#[strum(serialize_all = "snake_case")]
pub enum Status {
    /// It is known: its manifest follows.
    Found,
    /// It is being fetched from its upstream, or queued to be: ask again later.
    Pending,
    /// Its upstream has no such release.
    Unpublished,
    /// It is not known, and no upstream is known that it could be asked of.
    Unknown,
    /// Fetching it failed, and was given up on.
    Failed,
}

/// A release as it is served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Served {
    /// Which of the archives seen under the release's name this is, counted from 1.
    pub revision: u32,
    /// How it stands against its upstream's published checksums.
    pub checked: Checked,
    pub manifest: Manifest,
}

/// The answer for one release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Found(Served),
    Pending,
    Unpublished,
    Unknown,
    Failed,
}

/// Why a text is not a bundle, or a request for one. Lines count from 1.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BundleError {
    #[error("no bundle header on the first line")]
    Header,
    #[error("line {line}: {source}")]
    Key { line: usize, source: KeyError },
    #[error("line {line}: not a release's line")]
    Line { line: usize },
    #[error("the manifest after line {line}: {source}")]
    Manifest { line: usize, source: ManifestError },
    #[error("the bundle is cut short")]
    Truncated,
    #[error("the bundle says it has {said} releases and has {found}")]
    Count { said: usize, found: usize },
}

impl Answer {
    pub fn status(&self) -> Status {
        match self {
            Answer::Found(_) => Status::Found,
            Answer::Pending => Status::Pending,
            Answer::Unpublished => Status::Unpublished,
            Answer::Unknown => Status::Unknown,
            Answer::Failed => Status::Failed,
        }
    }
}

/// What a client sends to ask for `keys`: a key's line each.
pub fn request(keys: &[ReleaseKey]) -> String {
    let mut text = String::new();
    for key in keys {
        text.push_str(&key.to_line());
        text.push(LINE_END);
    }
    text
}

/// The keys a request asks for, in its order. An empty line is passed over.
pub fn parse_request(text: &str) -> Result<Vec<ReleaseKey>, BundleError> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.is_empty())
        .map(|(n, line)| line.parse().map_err(|source| BundleError::Key { line: n + 1, source }))
        .collect()
}

/// An answer's first line.
pub fn head() -> String {
    format!("{HEADER}{LINE_END}")
}

/// One release of an answer: its line, and its manifest in `format` if it was found.
pub fn part(key: &ReleaseKey, answer: &Answer, format: Format) -> String {
    let status: Status = answer.status();
    let mut out: String = format!("{RELEASE}{FIELD_SEP}{status}{FIELD_SEP}");
    // writing to a String does not fail
    let _ = match answer {
        Answer::Found(Served { revision, checked, manifest }) => {
            let text: String = manifest.to_text(format);
            let lines: usize = text.matches(LINE_END).count();
            let key: String = key.to_line();
            write!(out, "{lines}{FIELD_SEP}{revision}{FIELD_SEP}{checked}{FIELD_SEP}{key}{LINE_END}{text}")
        }
        _ => write!(out, "0{FIELD_SEP}{ABSENT}{FIELD_SEP}{ABSENT}{FIELD_SEP}{}{LINE_END}", key.to_line()),
    };
    out
}

/// An answer's last line, after `count` releases.
pub fn tail(count: usize) -> String {
    format!("{END}{FIELD_SEP}{count}{LINE_END}")
}

/// A whole answer: the releases in the order they were asked for, each with what was said of it.
pub fn parse(text: &str) -> Result<Vec<(ReleaseKey, Answer)>, BundleError> {
    let mut lines = text.split_inclusive(LINE_END).enumerate();
    if lines.next().map(|(_, line)| line.trim_end()) != Some(HEADER) {
        return Err(BundleError::Header);
    }
    let mut answers: Vec<(ReleaseKey, Answer)> = Vec::new();
    loop {
        // a last line without its line break was cut
        let (line, whole): (usize, &str) = lines
            .next()
            .and_then(|(n, line)| Some((n + 1, line.strip_suffix(LINE_END)?)))
            .ok_or(BundleError::Truncated)?;
        let bad = || BundleError::Line { line };
        let mut fields = whole.splitn(LEAD_FIELDS + 1, FIELD_SEP);
        match fields.next() {
            Some(END) => {
                let said: usize = fields.next().and_then(|n| n.parse().ok()).ok_or_else(bad)?;
                return match said == answers.len() {
                    true => Ok(answers),
                    false => Err(BundleError::Count { said, found: answers.len() }),
                };
            }
            Some(RELEASE) => {}
            _ => return Err(bad()),
        }
        let status: Status = fields.next().and_then(|s| s.parse().ok()).ok_or_else(bad)?;
        let count: usize = fields.next().and_then(|n| n.parse().ok()).ok_or_else(bad)?;
        let (revision, checked) = (fields.next().ok_or_else(bad)?, fields.next().ok_or_else(bad)?);
        let key: ReleaseKey = fields
            .next()
            .ok_or_else(bad)?
            .parse()
            .map_err(|source| BundleError::Key { line, source })?;
        let mut manifest = String::new();
        for _ in 0..count {
            manifest.push_str(lines.next().ok_or(BundleError::Truncated)?.1);
        }
        let answer: Answer = match status {
            Status::Found => Answer::Found(Served {
                revision: revision.parse().map_err(|_| bad())?,
                checked: checked.parse().map_err(|_| bad())?,
                manifest: Manifest::parse(&manifest)
                    .map_err(|source| BundleError::Manifest { line, source })?,
            }),
            Status::Pending => Answer::Pending,
            Status::Unpublished => Answer::Unpublished,
            Status::Unknown => Answer::Unknown,
            Status::Failed => Answer::Failed,
        };
        answers.push((key, answer));
    }
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::digest::{Algo, Digests};
    use crate::ecosystem::Ecosystem;
    use crate::key::Kind;
    use crate::manifest::{Entry, Source};

    fn key(kind: Kind, slug: &str, version: &str, variant: &str) -> ReleaseKey {
        ReleaseKey::new(Ecosystem::Wordpress, kind, slug, version, variant).unwrap()
    }

    fn found() -> Answer {
        let entry = |size: u64, byte: &str| Entry {
            size: Some(size),
            digests: Digests {
                md5: vec![byte.repeat(Algo::Md5.hex_len() / 2)],
                sha256: vec![byte.repeat(Algo::Sha256.hex_len() / 2)],
                blake3: vec![byte.repeat(Algo::Blake3.hex_len() / 2)],
            },
        };
        let files =
            [("demo.php".to_string(), entry(14, "a1")), ("release notes.txt".to_string(), entry(0, "b2"))];
        let manifest = Manifest { source: Source::WordpressOrg, files: files.into() };
        Answer::Found(Served { revision: 2, checked: Checked::Matched, manifest })
    }

    fn answers() -> Vec<(ReleaseKey, Answer)> {
        let package = ReleaseKey::new(Ecosystem::Composer, Kind::Package, "acme/demo", "1.0", "").unwrap();
        vec![
            (key(Kind::Plugin, "demo", "1.0", ""), found()),
            (key(Kind::Plugin, "demo", "1.1", ""), Answer::Pending),
            (key(Kind::Core, "wordpress", "6.4.3", "fi"), found()),
            (key(Kind::Theme, "ghost", "1.0", ""), Answer::Unpublished),
            (package, Answer::Unknown),
            (key(Kind::Plugin, "broken", "1.0", ""), Answer::Failed),
        ]
    }

    fn text(answers: &[(ReleaseKey, Answer)], format: Format) -> String {
        let parts: String = answers.iter().map(|(key, answer)| part(key, answer, format)).collect();
        format!("{}{parts}{}", head(), tail(answers.len()))
    }

    #[test]
    fn a_request_reads_back_and_says_which_line_is_no_key() {
        let keys: Vec<ReleaseKey> = answers().into_iter().map(|(key, _)| key).collect();
        let asked: String = request(&keys);
        assert!(asked.starts_with("wordpress\tplugin\tdemo\t1.0\nwordpress\tplugin\tdemo\t1.1\n"), "{asked}");
        assert!(asked.contains("wordpress\tcore\twordpress\t6.4.3\tfi\n"), "{asked}");
        assert_eq!(parse_request(&asked), Ok(keys.clone()));
        assert_eq!(parse_request(&asked.replace('\n', "\n\n")), Ok(keys));
        assert_eq!(parse_request(""), Ok(Vec::new()));
        let bad = parse_request("wordpress\tplugin\tdemo\t1.0\nwordpress\tplugin\t../etc\t1.0\n");
        assert!(matches!(bad, Err(BundleError::Key { line: 2, source: KeyError::Slug(..) })), "{bad:?}");
    }

    #[test]
    fn an_answer_reads_back_in_both_formats() {
        let all = answers();
        let v2: String = text(&all, Format::V2);
        let first = "release\tfound\t3\t2\tmatched\twordpress\tplugin\tdemo\t1.0\n";
        assert!(v2.starts_with(&format!("# knownfiles bundle 1\n{first}")), "{v2}");
        assert!(v2.contains("release\tpending\t0\t-\t-\twordpress\tplugin\tdemo\t1.1\n"), "{v2}");
        assert!(v2.ends_with("release\tfailed\t0\t-\t-\twordpress\tplugin\tbroken\t1.0\nend\t6\n"), "{v2}");
        assert_eq!(parse(&v2), Ok(all.clone()));

        // format 1 has no column for the size or BLAKE3: the rest reads back
        let v1 = parse(&text(&all, Format::V1)).unwrap();
        assert_eq!(v1.len(), all.len());
        let (Answer::Found(got), Answer::Found(sent)) = (&v1[0].1, &all[0].1) else { panic!("{v1:?}") };
        assert_eq!((got.revision, got.checked), (2, Checked::Matched));
        assert_eq!(got.manifest.files["demo.php"].digests.md5, sent.manifest.files["demo.php"].digests.md5);
        assert_eq!(got.manifest.files["demo.php"].size, None);
        assert_eq!(parse(&format!("{}{}", head(), tail(0))), Ok(Vec::new()));
    }

    #[test]
    fn an_answer_that_is_cut_or_wrong_is_refused() {
        let all = answers();
        let whole: String = text(&all, Format::V2);
        assert_eq!(parse(""), Err(BundleError::Header));
        assert_eq!(parse(&whole[HEADER.len() + 1..]), Err(BundleError::Header));
        // cut anywhere: after a line, within one, within a manifest
        let before_end: usize = whole.len() - tail(all.len()).len();
        for cut in [before_end, whole.len() - 1, 60, HEADER.len() + 1] {
            assert_eq!(parse(&whole[..cut]), Err(BundleError::Truncated), "cut at {cut}");
        }
        let fewer: String = whole.replace("end\t6\n", "end\t7\n");
        assert_eq!(parse(&fewer), Err(BundleError::Count { said: 7, found: 6 }));
        let odd: String = whole.replace("release\tpending", "release\tsomeday");
        assert_eq!(parse(&odd), Err(BundleError::Line { line: 6 }));
        let stray: String = whole.replace("end\t6\n", "more\nend\t6\n");
        assert_eq!(parse(&stray), Err(BundleError::Line { line: 14 }));
        let no_manifest: String = whole.replacen("# knownfiles manifest 2", "# something else", 1);
        assert!(matches!(
            parse(&no_manifest),
            Err(BundleError::Manifest { line: 2, source: ManifestError::Header })
        ));
        for status in <Status as strum::IntoEnumIterator>::iter() {
            assert_eq!(status.to_string().parse(), Ok(status));
        }
    }
}

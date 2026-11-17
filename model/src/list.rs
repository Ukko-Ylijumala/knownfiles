// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
The digest list: the digests of many contents in one text, for a tool
that keeps a set of them (a scanner's allowlist of known files). A
header line that names the algorithm, then a digest per line in
lowercase hex, ascending and each once, and last a line `# end` with
their number, so a list cut short is not taken for a whole one. Hex in
ascending order is the digests' bytes in ascending order: a reader that
wants them sorted has them so.
*/

use thiserror::Error;

use crate::digest::Algo;

/// The first line, before the algorithm's name.
const HEADER: &str = "# knownfiles digests 1 ";
/// The last line, before the count.
const END: &str = "# end ";
const LINE_END: char = '\n';

/// Why a text is not a digest list. Lines count from 1.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ListError {
    #[error("no digest list header on the first line")]
    Header,
    #[error("{0:?}: not an algorithm known here")]
    Algo(String),
    #[error("line {line}: not a digest of the list's algorithm in lowercase hex")]
    Digest { line: usize },
    #[error("line {line}: not after the digest before it")]
    Order { line: usize },
    #[error("the list is cut short")]
    Truncated,
    #[error("the list says it has {said} digests and has {found}")]
    Count { said: usize, found: usize },
}

/// The list's first line, for digests of `algo`.
pub fn head(algo: Algo) -> String {
    format!("{HEADER}{algo}{LINE_END}")
}

/// One digest's line. `hex` is a digest in lowercase hex, after the one before it.
pub fn line(hex: &str) -> String {
    format!("{hex}{LINE_END}")
}

/// The list's last line, after `count` digests.
pub fn tail(count: usize) -> String {
    format!("{END}{count}{LINE_END}")
}

/// The algorithm and the digests of a list, in its order. Nothing may follow its last line.
pub fn parse(text: &str) -> Result<(Algo, Vec<&str>), ListError> {
    let mut lines = text.lines();
    let name: &str = lines.next().and_then(|first| first.strip_prefix(HEADER)).ok_or(ListError::Header)?;
    let algo: Algo = name.parse().map_err(|_| ListError::Algo(name.to_string()))?;
    let mut digests: Vec<&str> = Vec::new();
    let mut said: Option<&str> = None;
    for (n, line) in lines.enumerate() {
        // the header is line 1
        let at: usize = n + 2;
        if said.is_some() {
            return Err(ListError::Digest { line: at });
        }
        if let Some(count) = line.strip_prefix(END) {
            said = Some(count);
            continue;
        }
        if algo.normalize(line).as_deref() != Some(line) {
            return Err(ListError::Digest { line: at });
        }
        if digests.last().is_some_and(|before| *before >= line) {
            return Err(ListError::Order { line: at });
        }
        digests.push(line);
    }
    let said: usize = said.ok_or(ListError::Truncated)?.parse().map_err(|_| ListError::Truncated)?;
    if said != digests.len() {
        return Err(ListError::Count { said, found: digests.len() });
    }
    Ok((algo, digests))
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use super::*;

    fn list(digests: &[&str]) -> String {
        let lines: String = digests.iter().map(|hex| line(hex)).collect();
        format!("{}{lines}{}", head(Algo::Blake3), tail(digests.len()))
    }

    #[test]
    fn a_list_reads_back_and_one_that_is_not_whole_does_not() {
        let (low, mid, high) = ("0a".repeat(32), "0b".repeat(32), "f0".repeat(32));
        let text: String = list(&[&low, &mid, &high]);
        assert!(text.starts_with("# knownfiles digests 1 blake3\n"), "{text}");
        assert!(text.ends_with("\n# end 3\n"), "{text}");
        assert_eq!(parse(&text), Ok((Algo::Blake3, vec![low.as_str(), mid.as_str(), high.as_str()])));
        assert_eq!(parse(&list(&[])), Ok((Algo::Blake3, Vec::new())));
        let md5: String = format!("{}{}{}", head(Algo::Md5), line(&"0a".repeat(16)), tail(1));
        assert_eq!(parse(&md5).unwrap().0, Algo::Md5);

        // cut short anywhere, it is not a list
        assert_eq!(parse(&text[..text.len() - 8]), Err(ListError::Truncated));
        assert_eq!(parse(&text[..text.len() - 20]), Err(ListError::Digest { line: 4 }));
        assert_eq!(parse(&text.replace("# end 3", "# end 4")), Err(ListError::Count { said: 4, found: 3 }));
        assert_eq!(parse(&text.replace("# end 3", "# end")), Err(ListError::Digest { line: 5 }));
        assert_eq!(parse(&format!("{text}{low}\n")), Err(ListError::Digest { line: 6 }));
        // out of order, twice, in another case or of another length: refused
        assert_eq!(parse(&list(&[&mid, &low])), Err(ListError::Order { line: 3 }));
        assert_eq!(parse(&list(&[&low, &low])), Err(ListError::Order { line: 3 }));
        assert_eq!(parse(&list(&[&low.to_uppercase()])), Err(ListError::Digest { line: 2 }));
        assert_eq!(parse(&list(&[&low[..62]])), Err(ListError::Digest { line: 2 }));
        assert_eq!(parse(&format!("{}\n{low}\n# end 1\n", HEADER.trim_end())), Err(ListError::Header));
        assert_eq!(parse(&text.replace("blake3", "crc32")), Err(ListError::Algo("crc32".to_string())));
        assert_eq!(parse(&text[HEADER.len()..]), Err(ListError::Header));
        assert_eq!(parse(""), Err(ListError::Header));
    }
}

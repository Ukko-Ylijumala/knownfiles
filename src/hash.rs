// Copyright (c) 2026 Mikko Tanner. All rights reserved.

//! Every digest of a stream in one read: what a file in a release is known by, and
//! what an archive is checked against its origin with.

use std::io::{self, Read, Write};

use blake3::Hasher as Blake3;
use knownfiles_model::digest::to_hex;
use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};

/// How much is read at a time: large enough for BLAKE3 to use its wide code paths.
const BUF_LEN: usize = 256 * 1024;

/// Which digests to compute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wanted {
    /// MD5, SHA-256 and BLAKE3: a file of a release.
    File,
    /// Those and SHA-1 and SHA-512: an archive, in every algorithm an upstream publishes.
    Archive,
}

/// A stream's length and digests, as lowercase hex.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sums {
    pub size: u64,
    pub md5: String,
    pub sha256: String,
    pub blake3: String,
    /// Only of an archive.
    pub sha1: Option<String>,
    pub sha512: Option<String>,
}

struct Hashers {
    md5: Md5,
    sha256: Sha256,
    blake3: Blake3,
    sha1: Option<Sha1>,
    sha512: Option<Sha512>,
}

impl Hashers {
    fn new(wanted: Wanted) -> Self {
        let archive: bool = wanted == Wanted::Archive;
        Self {
            md5: Md5::new(),
            sha256: Sha256::new(),
            blake3: Blake3::new(),
            sha1: archive.then(Sha1::new),
            sha512: archive.then(Sha512::new),
        }
    }

    fn update(&mut self, chunk: &[u8]) {
        self.md5.update(chunk);
        self.sha256.update(chunk);
        self.blake3.update(chunk);
        if let Some(sha1) = &mut self.sha1 {
            sha1.update(chunk);
        }
        if let Some(sha512) = &mut self.sha512 {
            sha512.update(chunk);
        }
    }

    fn finish(self, size: u64) -> Sums {
        Sums {
            size,
            md5: to_hex(&self.md5.finalize()),
            sha256: to_hex(&self.sha256.finalize()),
            blake3: self.blake3.finalize().to_hex().to_string(),
            sha1: self.sha1.map(|h| to_hex(&h.finalize())),
            sha512: self.sha512.map(|h| to_hex(&h.finalize())),
        }
    }
}

/// Read `reader` to its end and give its length and digests.
pub fn sums(reader: &mut dyn Read, wanted: Wanted) -> io::Result<Sums> {
    tee(reader, wanted, &mut io::sink())
}

/// As [sums], with everything read also written to `copy`: a content's digests and the content.
pub fn tee(reader: &mut dyn Read, wanted: Wanted, copy: &mut dyn Write) -> io::Result<Sums> {
    let mut hashers = Hashers::new(wanted);
    let mut buf: Vec<u8> = vec![0; BUF_LEN];
    let mut size: u64 = 0;
    loop {
        match reader.read(&mut buf) {
            Ok(0) => return Ok(hashers.finish(size)),
            Ok(n) => {
                hashers.update(&buf[..n]);
                copy.write_all(&buf[..n])?;
                size += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_digests_of_known_inputs() {
        let empty: Sums = sums(&mut io::empty(), Wanted::Archive).unwrap();
        assert_eq!(empty.size, 0);
        assert_eq!(empty.md5, "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(empty.sha1.as_deref(), Some("da39a3ee5e6b4b0d3255bfef95601890afd80709"));
        assert_eq!(
            empty.sha256,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            empty.blake3,
            "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
        );
        assert!(empty.sha512.as_deref().is_some_and(|s| s.starts_with("cf83e1357eefb8bd")));

        // longer than one read, so the chunks are joined right
        let data: Vec<u8> = b"abc".repeat(BUF_LEN);
        let file: Sums = sums(&mut data.as_slice(), Wanted::File).unwrap();
        assert_eq!(file.size, 3 * BUF_LEN as u64);
        assert_eq!(file.blake3, blake3::hash(&data).to_hex().to_string());
        assert_eq!(file.sha256, to_hex(&Sha256::digest(&data)));
        // a tee gives the same digests, and the content
        let mut copy: Vec<u8> = Vec::new();
        assert_eq!(tee(&mut data.as_slice(), Wanted::File, &mut copy).unwrap(), file);
        assert_eq!(copy, data);
        assert_eq!((file.sha1, file.sha512), (None, None));
        let abc: Sums = sums(&mut &b"abc"[..], Wanted::File).unwrap();
        assert_eq!(abc.md5, "900150983cd24fb0d6963f7d28e17f72");
    }
}

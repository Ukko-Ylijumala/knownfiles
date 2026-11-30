// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
The store: the contents of releases' files and the archives they came
in, each kept once under its BLAKE3 digest. A directory of plain files
for now, behind a trait an object store can take over later. What is
put under a digest is trusted to have it: the caller computed it from
the same bytes.
*/

use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use knownfiles_model::Algo;
use zstd::stream::read::Decoder as ZstdDecoder;

use crate::archive::ArchiveFormat;

/// The zstd level contents are kept at.
const BLOB_LEVEL: i32 = 9;
/// The ending of a kept content: zstd, whatever the content.
const BLOB_EXTENSION: &str = "zst";
/// The directories under the store's root.
const BLOB_DIR: &str = "blobs";
const ARCHIVE_DIR: &str = "archives";
/// Where a file is written before it is moved to its name.
const TMP_DIR: &str = "tmp";
/// How many hex digits of the digest each of the two directory levels takes.
const FAN_DIGITS: usize = 2;

/// Sets one process's temporary files apart from each other.
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// The two things kept. They are named by the same kind of digest and never mixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shelf {
    /// A file's content. Kept compressed, given back as it was.
    Blob,
    /// A release archive, kept byte for byte.
    Archive(ArchiveFormat),
}

/// Contents by digest. Putting what is there already is no error and changes nothing.
pub trait Store: Send + Sync {
    fn has(&self, shelf: Shelf, blake3: &str) -> Result<bool>;
    /// Keep everything `content` gives under `blake3`.
    fn put(&self, shelf: Shelf, blake3: &str, content: &mut dyn Read) -> Result<()>;
    /// The content as it was put.
    fn get(&self, shelf: Shelf, blake3: &str) -> Result<Box<dyn Read + Send>>;
}

/// The store as a directory: `blobs/ab/cd/<blake3>.zst` and `archives/ab/cd/<blake3>.<format>`.
#[derive(Debug, Clone)]
pub struct DirStore {
    root: PathBuf,
}

impl DirStore {
    /// The store under `root`, which is made if it is not there.
    pub fn open(root: &Path) -> Result<Self> {
        for dir in [BLOB_DIR, ARCHIVE_DIR, TMP_DIR] {
            let dir: PathBuf = root.join(dir);
            fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        Ok(Self { root: root.to_path_buf() })
    }

    /// Where a digest's file is. Only a real digest gets a path, so nothing else can name one.
    fn path_of(&self, shelf: Shelf, blake3: &str) -> Result<PathBuf> {
        if Algo::Blake3.normalize(blake3).as_deref() != Some(blake3) {
            bail!("{blake3:?}: not a BLAKE3 digest in lowercase hex");
        }
        let (dir, extension) = match shelf {
            Shelf::Blob => (BLOB_DIR, BLOB_EXTENSION),
            Shelf::Archive(format) => (ARCHIVE_DIR, format.extension()),
        };
        let (first, second) = (&blake3[..FAN_DIGITS], &blake3[FAN_DIGITS..2 * FAN_DIGITS]);
        Ok(self.root.join(dir).join(first).join(second).join(format!("{blake3}.{extension}")))
    }

    fn tmp_path(&self) -> PathBuf {
        let seq: u64 = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        self.root.join(TMP_DIR).join(format!("{}-{seq}", process::id()))
    }
}

impl Store for DirStore {
    fn has(&self, shelf: Shelf, blake3: &str) -> Result<bool> {
        let path: PathBuf = self.path_of(shelf, blake3)?;
        path.try_exists().with_context(|| format!("looking for {}", path.display()))
    }

    /**
    Written under a temporary name and renamed, so a file under a
    digest's name is always whole. It is not synced: a crash can lose
    what the last seconds put, which another ingest of the same
    archive puts again.
    */
    fn put(&self, shelf: Shelf, blake3: &str, content: &mut dyn Read) -> Result<()> {
        let path: PathBuf = self.path_of(shelf, blake3)?;
        if path.try_exists()? {
            return Ok(());
        }
        let tmp: PathBuf = self.tmp_path();
        let written = (|| -> Result<()> {
            let mut out = BufWriter::new(File::create(&tmp)?);
            match shelf {
                Shelf::Blob => zstd::stream::copy_encode(content, &mut out, BLOB_LEVEL)?,
                Shelf::Archive(_) => drop(io::copy(content, &mut out)?),
            }
            out.flush()?;
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir)?;
            }
            fs::rename(&tmp, &path)?;
            Ok(())
        })();
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written.with_context(|| format!("writing {}", path.display()))
    }

    fn get(&self, shelf: Shelf, blake3: &str) -> Result<Box<dyn Read + Send>> {
        let path: PathBuf = self.path_of(shelf, blake3)?;
        let file = File::open(&path).with_context(|| format!("opening {}", path.display()))?;
        Ok(match shelf {
            Shelf::Blob => Box::new(ZstdDecoder::new(file)?),
            Shelf::Archive(_) => Box::new(BufReader::new(file)),
        })
    }
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use miniutils::ScratchDir;

    use super::*;

    fn all(mut reader: Box<dyn Read + Send>) -> Vec<u8> {
        let mut content: Vec<u8> = Vec::new();
        reader.read_to_end(&mut content).unwrap();
        content
    }

    #[test]
    fn what_is_put_comes_back_and_lies_where_the_layout_says() {
        let scratch = ScratchDir::new("knownfiles-store");
        let store = DirStore::open(&scratch.join("store")).unwrap();
        let content: Vec<u8> = b"<?php // demo\n".repeat(1000);
        let digest: String = blake3::hash(&content).to_hex().to_string();
        let zip = Shelf::Archive(ArchiveFormat::Zip);

        assert!(!store.has(Shelf::Blob, &digest).unwrap());
        assert!(store.get(Shelf::Blob, &digest).is_err());
        store.put(Shelf::Blob, &digest, &mut content.as_slice()).unwrap();
        assert!(store.has(Shelf::Blob, &digest).unwrap());
        assert_eq!(all(store.get(Shelf::Blob, &digest).unwrap()), content);
        // the shelves are apart: a content is no archive
        assert!(!store.has(zip, &digest).unwrap());
        store.put(zip, &digest, &mut content.as_slice()).unwrap();
        assert_eq!(all(store.get(zip, &digest).unwrap()), content);

        let fan: PathBuf = PathBuf::from(&digest[..2]).join(&digest[2..4]);
        let blob: PathBuf = scratch.join("store/blobs").join(&fan).join(format!("{digest}.zst"));
        let archive: PathBuf =
            scratch.join("store/archives").join(&fan).join(format!("{digest}.zip"));
        assert!(fs::metadata(&blob).unwrap().len() < content.len() as u64 / 10);
        assert_eq!(fs::read(&archive).unwrap(), content);
        // a second put leaves what is there, and nothing is left in tmp
        store.put(Shelf::Blob, &digest, &mut &b"something else"[..]).unwrap();
        assert_eq!(all(store.get(Shelf::Blob, &digest).unwrap()), content);
        assert_eq!(fs::read_dir(scratch.join("store/tmp")).unwrap().count(), 0);
        // an empty content is a content
        let empty: String = blake3::hash(b"").to_hex().to_string();
        store.put(Shelf::Blob, &empty, &mut io::empty()).unwrap();
        assert!(all(store.get(Shelf::Blob, &empty).unwrap()).is_empty());
    }

    #[test]
    fn only_a_digest_names_a_file() {
        let scratch = ScratchDir::new("knownfiles-store-names");
        let store = DirStore::open(scratch.path()).unwrap();
        let upper: String = "AB".repeat(32);
        for bad in ["", "../../etc/passwd", "abcd", upper.as_str()] {
            assert!(store.has(Shelf::Blob, bad).is_err(), "{bad}");
            assert!(store.put(Shelf::Blob, bad, &mut io::empty()).is_err(), "{bad}");
            assert!(store.get(Shelf::Blob, bad).is_err(), "{bad}");
        }
    }
}

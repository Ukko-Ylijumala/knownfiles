// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
Reading a release archive entry by entry, whatever its format: zip or
gzipped tar. Nothing is unpacked to disk; a visitor is handed each
entry's path and kind, and a reader for a regular file's content.
*/

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;

use anyhow::{Context, Result, bail};
use flate2::read::MultiGzDecoder;
use strum::{Display, EnumIter, IntoEnumIterator};
use tar::{Archive as TarArchive, EntryType};
use zip::ZipArchive;

/// The longest link target read out of a zip, where a symbolic link's target is its content.
const MAX_LINK_TARGET: u64 = 4096;

/// The archive formats that are read, told by the file's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Display, EnumIter)]
#[strum(serialize_all = "lowercase")]
pub enum ArchiveFormat {
    Zip,
    TarGz,
}

/// What an entry is. A regular file's content comes with it, through the visitor's reader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Symlink { target: Vec<u8> },
    Hardlink { target: Vec<u8> },
    /// Anything else, by the name its format has for it.
    Other(String),
}

/// One entry of an archive: its path as the archive's bytes, and what it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: Vec<u8>,
    pub kind: EntryKind,
}

impl ArchiveFormat {
    /// The endings of a file name that mean this format.
    fn suffixes(self) -> &'static [&'static str] {
        match self {
            ArchiveFormat::Zip => &[".zip"],
            ArchiveFormat::TarGz => &[".tar.gz", ".tgz"],
        }
    }

    /// The ending the format's files are stored under, without its dot.
    pub fn extension(self) -> &'static str {
        self.suffixes()[0].trim_start_matches('.')
    }

    /// An archive's file name without the format's ending: `akismet.5.3` of `akismet.5.3.zip`.
    pub fn stem(self, name: &str) -> &str {
        let lower: String = name.to_ascii_lowercase();
        match self.suffixes().iter().find(|s| lower.ends_with(*s)) {
            Some(suffix) => &name[..name.len() - suffix.len()],
            None => name,
        }
    }

    /// The format of the archive at `path`, by its name; [None] for a file that is no archive read here.
    pub fn of_path(path: &Path) -> Option<Self> {
        let name: String = path.file_name()?.to_str()?.to_ascii_lowercase();
        Self::iter().find(|f| f.suffixes().iter().any(|s| name.ends_with(s)))
    }
}

/**
Walk the archive at `path`, calling `visit` for every entry in the
archive's order. The reader holds the content of a regular file and is
empty for any other kind; what the visitor leaves unread is skipped.
*/
pub fn walk(
    path: &Path,
    format: ArchiveFormat,
    visit: &mut dyn FnMut(Entry, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    let file = BufReader::new(File::open(path)?);
    match format {
        ArchiveFormat::Zip => walk_zip(file, visit),
        ArchiveFormat::TarGz => walk_tar(MultiGzDecoder::new(file), visit),
    }
}

fn walk_zip(
    file: BufReader<File>,
    visit: &mut dyn FnMut(Entry, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    let mut zip = ZipArchive::new(file).context("not a zip archive")?;
    for index in 0..zip.len() {
        let mut member = zip.by_index(index).with_context(|| format!("entry {index}"))?;
        let path: Vec<u8> = member.name_raw().to_vec();
        if member.encrypted() {
            bail!("{}: an encrypted entry", String::from_utf8_lossy(&path));
        }
        let kind: EntryKind = if member.is_dir() {
            EntryKind::Dir
        } else if member.is_symlink() {
            let mut target: Vec<u8> = Vec::new();
            (&mut member).take(MAX_LINK_TARGET).read_to_end(&mut target)?;
            EntryKind::Symlink { target }
        } else {
            EntryKind::File
        };
        match kind {
            EntryKind::File => visit(Entry { path, kind }, &mut member)?,
            _ => visit(Entry { path, kind }, &mut io::empty())?,
        }
    }
    Ok(())
}

fn walk_tar(
    stream: impl Read,
    visit: &mut dyn FnMut(Entry, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    let mut tar = TarArchive::new(stream);
    for member in tar.entries().context("not a tar archive")? {
        let mut member = member.context("a damaged tar entry")?;
        let path: Vec<u8> = member.path_bytes().into_owned();
        let target = |m: &tar::Entry<'_, _>| -> Vec<u8> {
            m.link_name_bytes().map(|t| t.into_owned()).unwrap_or_default()
        };
        let kind: EntryKind = match member.header().entry_type() {
            EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse => EntryKind::File,
            EntryType::Directory => EntryKind::Dir,
            EntryType::Symlink => EntryKind::Symlink { target: target(&member) },
            EntryType::Link => EntryKind::Hardlink { target: target(&member) },
            // an archive's own bookkeeping (git's pax_global_header), not a thing it ships
            EntryType::XGlobalHeader | EntryType::XHeader => continue,
            other => EntryKind::Other(format!("{other:?}").to_ascii_lowercase()),
        };
        match kind {
            EntryKind::File => visit(Entry { path, kind }, &mut member)?,
            _ => visit(Entry { path, kind }, &mut io::empty())?,
        }
    }
    Ok(())
}

/* ===== tests ===== */

#[cfg(test)]
pub(crate) mod tests {
    use std::io::{Cursor, Write};
    use std::path::PathBuf;

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use tar::{Builder, Header};
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use super::*;

    /// A directory of this test's own under the system's temporary one, removed when dropped.
    pub(crate) struct Scratch(pub PathBuf);

    impl Scratch {
        pub(crate) fn new(name: &str) -> Self {
            let dir: PathBuf =
                std::env::temp_dir().join(format!("knownfiles-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A zip of a directory, two files and a symbolic link.
    pub(crate) fn sample_zip() -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default();
        zip.add_directory("demo/", options).unwrap();
        zip.start_file("demo/demo.php", options).unwrap();
        zip.write_all(b"<?php // demo\n").unwrap();
        zip.start_file("demo/empty.txt", options).unwrap();
        zip.add_symlink("demo/link", "demo.php", options).unwrap();
        zip.finish().unwrap().into_inner()
    }

    /// A gzipped tar of the same, with a hard link and git's global header besides.
    pub(crate) fn sample_tar_gz() -> Vec<u8> {
        let mut tar = Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
        let mut add = |kind: EntryType, path: &str, link: Option<&str>, data: &[u8]| {
            let mut header = Header::new_gnu();
            header.set_entry_type(kind);
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            match link {
                Some(link) => tar.append_link(&mut header, path, link).unwrap(),
                None => tar.append_data(&mut header, path, data).unwrap(),
            }
        };
        add(EntryType::XGlobalHeader, "pax_global_header", None, b"52 comment=0123456789012345678901234567890123456789\n");
        add(EntryType::Directory, "demo/", None, b"");
        add(EntryType::Regular, "demo/demo.php", None, b"<?php // demo\n");
        add(EntryType::Regular, "demo/empty.txt", None, b"");
        add(EntryType::Symlink, "demo/link", Some("demo.php"), b"");
        add(EntryType::Link, "demo/hard", Some("demo/demo.php"), b"");
        tar.into_inner().unwrap().finish().unwrap()
    }

    fn entries(path: &Path) -> Vec<(String, EntryKind, Vec<u8>)> {
        let mut seen = Vec::new();
        let format: ArchiveFormat = ArchiveFormat::of_path(path).unwrap();
        walk(path, format, &mut |entry, reader| {
            let mut content: Vec<u8> = Vec::new();
            reader.read_to_end(&mut content)?;
            seen.push((String::from_utf8(entry.path).unwrap(), entry.kind, content));
            Ok(())
        })
        .unwrap();
        seen
    }

    #[test]
    fn the_format_is_told_by_the_name() {
        for (name, format) in [
            ("akismet.5.3.zip", Some(ArchiveFormat::Zip)),
            ("AKISMET.ZIP", Some(ArchiveFormat::Zip)),
            ("drupal-7.103.tar.gz", Some(ArchiveFormat::TarGz)),
            ("moodle-401.tgz", Some(ArchiveFormat::TarGz)),
            ("akismet.5.3.zip.manifest.json", None),
            ("notes.txt", None),
            ("zip", None),
        ] {
            assert_eq!(ArchiveFormat::of_path(Path::new(name)), format, "{name}");
        }
        assert_eq!((ArchiveFormat::Zip.extension(), ArchiveFormat::TarGz.extension()), ("zip", "tar.gz"));
        assert_eq!(ArchiveFormat::Zip.stem("AKISMET.5.3.ZIP"), "AKISMET.5.3");
        assert_eq!(ArchiveFormat::TarGz.stem("moodle-401.tgz"), "moodle-401");
        assert_eq!(ArchiveFormat::TarGz.stem("notes.txt"), "notes.txt");
    }

    #[test]
    fn both_formats_give_the_same_entries() {
        let scratch = Scratch::new("archive-walk");
        let zip: PathBuf = scratch.0.join("demo.1.0.zip");
        let tar: PathBuf = scratch.0.join("demo-1.0.tar.gz");
        std::fs::write(&zip, sample_zip()).unwrap();
        std::fs::write(&tar, sample_tar_gz()).unwrap();

        let php = b"<?php // demo\n".to_vec();
        let link = EntryKind::Symlink { target: b"demo.php".to_vec() };
        let common = vec![
            ("demo/".to_string(), EntryKind::Dir, Vec::new()),
            ("demo/demo.php".to_string(), EntryKind::File, php),
            ("demo/empty.txt".to_string(), EntryKind::File, Vec::new()),
            ("demo/link".to_string(), link, Vec::new()),
        ];
        assert_eq!(entries(&zip), common);
        // the tar has a hard link more, and its global header is not an entry
        let hard = EntryKind::Hardlink { target: b"demo/demo.php".to_vec() };
        let mut with_hard = common;
        with_hard.push(("demo/hard".to_string(), hard, Vec::new()));
        assert_eq!(entries(&tar), with_hard);
    }

    #[test]
    fn a_file_that_is_not_its_format_is_an_error() {
        let scratch = Scratch::new("archive-bad");
        let bad: PathBuf = scratch.0.join("bad.zip");
        std::fs::write(&bad, b"not a zip").unwrap();
        assert!(walk(&bad, ArchiveFormat::Zip, &mut |_, _| Ok(())).is_err());
        assert!(walk(&bad, ArchiveFormat::TarGz, &mut |_, _| Ok(())).is_err());
        // a visitor's error stops the walk and is the walk's
        let good: PathBuf = scratch.0.join("good.zip");
        std::fs::write(&good, sample_zip()).unwrap();
        let stopped = walk(&good, ArchiveFormat::Zip, &mut |_, _| bail!("enough"));
        assert_eq!(stopped.unwrap_err().to_string(), "enough");
    }
}

// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
Reading a release archive entry by entry, whatever its format: zip or
gzipped tar. Nothing is unpacked to disk; a visitor is handed each
entry's path and kind, and a reader for a regular file's content.
*/

use std::borrow::BorrowMut;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;

use anyhow::{Context, Error, Result, bail};
use flate2::read::MultiGzDecoder;
use strum::{Display, EnumIter, IntoEnumIterator};
use tar::{Archive as TarArchive, EntryType};
use thiserror::Error as ThisError;
use zip::ZipArchive;

/// The longest link target read out of a zip, where a symbolic link's target is its content.
const MAX_LINK_TARGET: u64 = 4096;
/// Up to this much unpacked, an archive's ratio is not held against it: a small one may
/// be as repetitive as it likes.
const RATIO_FREE: u64 = 32 * 1024 * 1024;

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

/// What an archive may hold before reading it is given up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Its entries, of any kind.
    pub entries: u64,
    /// The bytes it unpacks to, all its files together.
    pub unpacked: u64,
    /// The bytes one of its files unpacks to.
    pub entry: u64,
    /// How many times its own size it unpacks to, once that is more than a small archive's.
    pub ratio: u64,
}

/**
The limit an archive went past. Nothing another reading of the same
archive would change, which is how it differs from every other way a
reading fails.
*/
#[derive(Debug, Clone, Copy, PartialEq, Eq, ThisError)]
pub enum Exceeded {
    #[error("the archive has more than {0} entries")]
    Entries(u64),
    #[error("the archive unpacks to more than {0} bytes")]
    Unpacked(u64),
    #[error("an entry unpacks to more than {0} bytes")]
    Entry(u64),
    #[error("the archive unpacks to more than {0} times its size")]
    Ratio(u64),
}

/// What has come out of an archive so far, held against its limits.
#[derive(Debug)]
struct Meter {
    limits: Limits,
    /// The most the archive may unpack to by its ratio.
    by_ratio: u64,
    entries: u64,
    unpacked: u64,
}

/**
A reader whose bytes are counted: against `most` for itself, and into a
meter for the archive. The meter is borrowed where the reader is one
entry, and its own where the reader is a whole stream.
*/
struct Metered<R, M> {
    inner: R,
    meter: M,
    most: u64,
    read: u64,
}

impl Limits {
    /// For an archive that is read whatever it holds.
    pub const NONE: Self = Self { entries: u64::MAX, unpacked: u64::MAX, entry: u64::MAX, ratio: u64::MAX };
}

impl Meter {
    /// A meter for an archive of `size` bytes.
    fn new(limits: &Limits, size: u64) -> Self {
        let by_ratio: u64 = limits.ratio.saturating_mul(size).max(RATIO_FREE);
        Self { limits: *limits, by_ratio, entries: 0, unpacked: 0 }
    }

    /// One entry more.
    fn entry(&mut self) -> Result<(), Exceeded> {
        self.entries += 1;
        match self.entries > self.limits.entries {
            true => Err(Exceeded::Entries(self.limits.entries)),
            false => Ok(()),
        }
    }

    /// `count` bytes more came out.
    fn unpacked(&mut self, count: u64) -> Result<(), Exceeded> {
        self.unpacked = self.unpacked.saturating_add(count);
        if self.unpacked > self.limits.unpacked {
            return Err(Exceeded::Unpacked(self.limits.unpacked));
        }
        if self.unpacked > self.by_ratio {
            return Err(Exceeded::Ratio(self.limits.ratio));
        }
        Ok(())
    }
}

impl<R: Read, M: BorrowMut<Meter>> Metered<R, M> {
    fn new(inner: R, meter: M, most: u64) -> Self {
        Self { inner, meter, most, read: 0 }
    }
}

impl<R: Read, M: BorrowMut<Meter>> Read for Metered<R, M> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count: usize = self.inner.read(buf)?;
        self.read = self.read.saturating_add(count as u64);
        if self.read > self.most {
            return Err(io::Error::other(Exceeded::Entry(self.most)));
        }
        self.meter.borrow_mut().unpacked(count as u64).map_err(io::Error::other)?;
        Ok(count)
    }
}

/**
The limit `error` is about, if reading an archive failed for one. The
limit is looked for through the error's causes, and inside an I/O
error too: a reader's only way to refuse is to fail as one.
*/
pub fn exceeded(error: &Error) -> Option<Exceeded> {
    error.chain().find_map(|cause| {
        let inside = || cause.downcast_ref::<io::Error>()?.get_ref()?.downcast_ref::<Exceeded>();
        cause.downcast_ref::<Exceeded>().or_else(inside).copied()
    })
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
The walk ends with the limit as its error ([exceeded] tells) as soon as
the archive goes past one of `limits`: by its entries, or by what has
been read out of it.
*/
pub fn walk(
    path: &Path,
    format: ArchiveFormat,
    limits: &Limits,
    visit: &mut dyn FnMut(Entry, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    let file = File::open(path)?;
    let size: u64 = file.metadata()?.len();
    let file = BufReader::new(file);
    match format {
        ArchiveFormat::Zip => walk_zip(file, Meter::new(limits, size), visit),
        ArchiveFormat::TarGz => {
            /*
            The tar is metered as a stream as well, entries or not: what
            the visitor leaves unread is still inflated on the way to the
            next entry, and would otherwise be counted nowhere.
            */
            let stream = Metered::new(MultiGzDecoder::new(file), Meter::new(limits, size), u64::MAX);
            walk_tar(stream, Meter::new(limits, size), visit)
        }
    }
}

fn walk_zip(
    file: BufReader<File>,
    mut meter: Meter,
    visit: &mut dyn FnMut(Entry, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    let mut zip = ZipArchive::new(file).context("not a zip archive")?;
    if zip.len() as u64 > meter.limits.entries {
        return Err(Exceeded::Entries(meter.limits.entries).into());
    }
    let most: u64 = meter.limits.entry;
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
            EntryKind::File => visit(Entry { path, kind }, &mut Metered::new(&mut member, &mut meter, most))?,
            _ => visit(Entry { path, kind }, &mut io::empty())?,
        }
    }
    Ok(())
}

fn walk_tar(
    stream: impl Read,
    mut meter: Meter,
    visit: &mut dyn FnMut(Entry, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    let mut tar = TarArchive::new(stream);
    let most: u64 = meter.limits.entry;
    for member in tar.entries().context("not a tar archive")? {
        let mut member = member.context("a damaged tar entry")?;
        meter.entry()?;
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
            EntryKind::File => visit(Entry { path, kind }, &mut Metered::new(&mut member, &mut meter, most))?,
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

    /// A gzipped tar of `files` under the directory `top`.
    pub(crate) fn tar_gz(top: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
        for (path, data) in files {
            let mut header = Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            tar.append_data(&mut header, format!("{top}/{path}"), *data).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap()
    }

    fn entries(path: &Path) -> Vec<(String, EntryKind, Vec<u8>)> {
        let mut seen = Vec::new();
        let format: ArchiveFormat = ArchiveFormat::of_path(path).unwrap();
        walk(path, format, &Limits::NONE, &mut |entry, reader| {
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
        assert!(walk(&bad, ArchiveFormat::Zip, &Limits::NONE, &mut |_, _| Ok(())).is_err());
        assert!(walk(&bad, ArchiveFormat::TarGz, &Limits::NONE, &mut |_, _| Ok(())).is_err());
        // a visitor's error stops the walk and is the walk's
        let good: PathBuf = scratch.0.join("good.zip");
        std::fs::write(&good, sample_zip()).unwrap();
        let stopped = walk(&good, ArchiveFormat::Zip, &Limits::NONE, &mut |_, _| bail!("enough"));
        let stopped: Error = stopped.unwrap_err();
        assert_eq!(stopped.to_string(), "enough");
        assert_eq!(exceeded(&stopped), None);
    }

    /// What reading every file of the archive at `path` under `limits` ends with.
    fn read_under(path: &Path, limits: &Limits) -> Option<Exceeded> {
        let format: ArchiveFormat = ArchiveFormat::of_path(path).unwrap();
        let read = walk(path, format, limits, &mut |entry, reader| {
            io::copy(reader, &mut io::sink()).with_context(|| String::from_utf8_lossy(&entry.path).into_owned())?;
            Ok(())
        });
        read.err().map(|e| exceeded(&e).unwrap_or_else(|| panic!("{e:#}")))
    }

    #[test]
    fn an_archive_past_a_limit_is_given_up_with_the_limit() {
        let scratch = Scratch::new("archive-limits");
        let zip: PathBuf = scratch.0.join("demo.1.0.zip");
        let tar: PathBuf = scratch.0.join("demo-1.0.tar.gz");
        std::fs::write(&zip, sample_zip()).unwrap();
        std::fs::write(&tar, sample_tar_gz()).unwrap();
        // the samples hold four and six entries, and one file of fourteen bytes
        for (path, entries) in [(&zip, 4), (&tar, 6)] {
            assert_eq!(read_under(path, &Limits::NONE), None);
            assert_eq!(read_under(path, &Limits { entries, entry: 14, ..Limits::NONE }), None);
            let fewer = Limits { entries: entries - 1, ..Limits::NONE };
            assert_eq!(read_under(path, &fewer), Some(Exceeded::Entries(entries - 1)));
            let shorter = Limits { entry: 13, ..Limits::NONE };
            assert_eq!(read_under(path, &shorter), Some(Exceeded::Entry(13)));
            let smaller = Limits { unpacked: 13, ..Limits::NONE };
            assert_eq!(read_under(path, &smaller), Some(Exceeded::Unpacked(13)));
        }
        // a zip's files are all that is counted, so the fourteen bytes are its whole
        assert_eq!(read_under(&zip, &Limits { unpacked: 14, ..Limits::NONE }), None);
    }

    #[test]
    fn an_archive_that_unpacks_to_far_more_than_it_is_is_given_up() {
        let scratch = Scratch::new("archive-ratio");
        let zeros: Vec<u8> = vec![0; RATIO_FREE as usize + 1024 * 1024];
        let zip: PathBuf = scratch.0.join("bomb.1.0.zip");
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        writer.start_file("bomb/zeros.bin", SimpleFileOptions::default()).unwrap();
        writer.write_all(&zeros).unwrap();
        std::fs::write(&zip, writer.finish().unwrap().into_inner()).unwrap();
        let tar: PathBuf = scratch.0.join("bomb-1.0.tar.gz");
        let mut builder = Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
        let mut header = Header::new_gnu();
        header.set_size(zeros.len() as u64);
        header.set_mode(0o644);
        builder.append_data(&mut header, "bomb/zeros.bin", zeros.as_slice()).unwrap();
        std::fs::write(&tar, builder.into_inner().unwrap().finish().unwrap()).unwrap();

        let limits = Limits { ratio: 100, ..Limits::NONE };
        for path in [&zip, &tar] {
            assert_eq!(read_under(path, &limits), Some(Exceeded::Ratio(100)), "{}", path.display());
            assert_eq!(read_under(path, &Limits::NONE), None);
        }
        // a tar's entry is inflated even when nothing reads it, and counted then too
        let unread = walk(&tar, ArchiveFormat::TarGz, &limits, &mut |_, _| Ok(()));
        assert_eq!(exceeded(&unread.unwrap_err()), Some(Exceeded::Ratio(100)));
        // a small archive may be as repetitive as it likes
        let small: PathBuf = scratch.0.join("small.1.0.zip");
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        writer.start_file("small/zeros.bin", SimpleFileOptions::default()).unwrap();
        writer.write_all(&zeros[..1024 * 1024]).unwrap();
        std::fs::write(&small, writer.finish().unwrap().into_inner()).unwrap();
        assert_eq!(read_under(&small, &limits), None);
    }
}

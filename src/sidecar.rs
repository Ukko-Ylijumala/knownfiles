// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
The `sidecar` command: an archive manifest (`<archive>.manifest.json`,
see the model crate) written beside every release archive it is given,
so that what an archive holds can be read without opening it. An
archive is only ever read; its manifest is written whole or not at
all, and one that exists is left alone unless forced.
*/

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process;

use anyhow::{Context, Result, bail};
use knownfiles_model::sidecar::{
    ArchiveInfo, ArchiveManifest, EntryPath, FileRecord, LinkKind, LinkRecord, OtherRecord,
    SIDECAR_FORMAT, SIDECAR_SUFFIX,
};
use rayon::prelude::*;
use walkdir::WalkDir;

use crate::archive::{self, ArchiveFormat, EntryKind, Limits};
use crate::hash::{self, Sums, Wanted};

/// What became of one archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Written,
    /// It has a manifest already.
    Kept,
}

/// How a manifest's JSON is laid out. Either way it is one document ending in a newline.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Layout {
    /// Indented, a field to a line: to be read and diffed.
    #[default]
    Pretty,
    /// On one line, without the whitespace.
    Compact,
}

/// The counts of a run, for its last line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    pub written: usize,
    pub kept: usize,
    pub failed: usize,
}

/// Where an archive's manifest goes: the archive's own name with the suffix, beside it.
pub fn sidecar_path(archive: &Path) -> PathBuf {
    let mut name: OsString = archive.as_os_str().to_os_string();
    name.push(SIDECAR_SUFFIX);
    PathBuf::from(name)
}

/// Read the archive at `path` into its manifest. Nothing is written.
pub fn scan(path: &Path, format: ArchiveFormat) -> Result<ArchiveManifest> {
    let name: String = match path.file_name().and_then(|n| n.to_str()) {
        Some(name) => name.to_string(),
        None => bail!("the archive's name is not UTF-8"),
    };
    let whole: Sums = hash::sums(&mut BufReader::new(File::open(path)?), Wanted::Archive)?;
    let (mut files, mut links, mut other) = (Vec::new(), Vec::new(), Vec::new());
    archive::walk(path, format, &Limits::NONE, &mut |entry, reader| {
        let path = EntryPath::from_bytes(&entry.path);
        let link = |kind: LinkKind, target: &[u8]| LinkRecord {
            path: path.clone(),
            kind,
            target: String::from_utf8_lossy(target).into_owned(),
        };
        match &entry.kind {
            EntryKind::File => {
                let sums: Sums = hash::sums(reader, Wanted::File)
                    .with_context(|| format!("reading {}", path.path))?;
                let Sums { size, md5, sha256, blake3, .. } = sums;
                files.push(FileRecord { path, size, md5, sha256, blake3 });
            }
            EntryKind::Dir => {}
            EntryKind::Symlink { target } => links.push(link(LinkKind::Symlink, target)),
            EntryKind::Hardlink { target } => links.push(link(LinkKind::Hardlink, target)),
            EntryKind::Other(kind) => other.push(OtherRecord { path, kind: kind.clone() }),
        }
        Ok(())
    })?;
    // stable sorts: entries an archive has twice under one path stay in its order
    files.sort_by(|a, b| a.path.cmp(&b.path));
    links.sort_by(|a, b| a.path.cmp(&b.path));
    other.sort_by(|a, b| a.path.cmp(&b.path));
    let Sums { size, md5, sha256, blake3, sha1, sha512 } = whole;
    Ok(ArchiveManifest {
        format: SIDECAR_FORMAT,
        archive: ArchiveInfo {
            name,
            size,
            md5,
            sha1: sha1.unwrap_or_default(),
            sha256,
            sha512: sha512.unwrap_or_default(),
            blake3,
        },
        files,
        links,
        other,
    })
}

/// Write the manifest of the archive at `path` beside it, unless it has one and `force` is off.
/// One that is kept keeps its layout, whatever `layout` says.
pub fn write_for(
    path: &Path,
    format: ArchiveFormat,
    force: bool,
    layout: Layout,
) -> Result<Outcome> {
    let target: PathBuf = sidecar_path(path);
    if !force && target.exists() {
        return Ok(Outcome::Kept);
    }
    let manifest: ArchiveManifest = scan(path, format)?;
    // beside the target, so the rename stays within one filesystem
    let mut tmp: OsString = target.as_os_str().to_os_string();
    tmp.push(format!(".tmp{}", process::id()));
    let tmp = PathBuf::from(tmp);
    let written = (|| -> Result<()> {
        let mut out = BufWriter::new(File::create(&tmp)?);
        match layout {
            Layout::Pretty => serde_json::to_writer_pretty(&mut out, &manifest)?,
            Layout::Compact => serde_json::to_writer(&mut out, &manifest)?,
        }
        out.write_all(b"\n")?;
        out.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        fs::rename(&tmp, &target)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written.with_context(|| format!("writing {}", target.display()))?;
    Ok(Outcome::Written)
}

/// The archives named by `paths`: a file as given, a directory searched for the formats read.
fn archives(paths: &[PathBuf]) -> Result<Vec<(PathBuf, ArchiveFormat)>> {
    let mut found = Vec::new();
    for path in paths {
        if path.is_dir() {
            for entry in WalkDir::new(path).sort_by_file_name() {
                let entry = entry?;
                if let (true, Some(format)) =
                    (entry.file_type().is_file(), ArchiveFormat::of_path(entry.path()))
                {
                    found.push((entry.into_path(), format));
                }
            }
        } else {
            match ArchiveFormat::of_path(path) {
                Some(format) => found.push((path.clone(), format)),
                None => bail!("{}: not an archive format that is read", path.display()),
            }
        }
    }
    Ok(found)
}

/// The command: a manifest beside every archive under `paths`, the archives read in parallel.
pub fn run(paths: &[PathBuf], force: bool, layout: Layout) -> Result<Totals> {
    let found = archives(paths)?;
    let outcomes: Vec<Result<Outcome, String>> = found
        .par_iter()
        .map(|(path, format)| {
            write_for(path, *format, force, layout).map_err(|e| {
                let why = format!("{}: {e:#}", path.display());
                eprintln!("failed: {why}");
                why
            })
        })
        .collect();
    let mut totals = Totals::default();
    for outcome in &outcomes {
        match outcome {
            Ok(Outcome::Written) => totals.written += 1,
            Ok(Outcome::Kept) => totals.kept += 1,
            Err(_) => totals.failed += 1,
        }
    }
    Ok(totals)
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::tests::{Scratch, sample_tar_gz, sample_zip};

    /// The MD5 of `<?php // demo\n`, by md5sum.
    const DEMO_MD5: &str = "2351b2f793ab1475f1b12962dc7e0ebc";

    #[test]
    fn a_manifest_lists_files_and_links_sorted_and_is_the_same_for_both_formats() {
        let scratch = Scratch::new("sidecar-scan");
        let zip: PathBuf = scratch.0.join("demo.1.0.zip");
        let tar: PathBuf = scratch.0.join("demo-1.0.tar.gz");
        fs::write(&zip, sample_zip()).unwrap();
        fs::write(&tar, sample_tar_gz()).unwrap();

        let m: ArchiveManifest = scan(&zip, ArchiveFormat::Zip).unwrap();
        assert_eq!(m.format, SIDECAR_FORMAT);
        assert_eq!(m.archive.name, "demo.1.0.zip");
        assert_eq!(m.archive.size, fs::metadata(&zip).unwrap().len());
        assert_eq!(m.archive.blake3, blake3::hash(&fs::read(&zip).unwrap()).to_hex().to_string());
        assert_eq!((m.archive.sha1.len(), m.archive.sha512.len()), (40, 128));
        let paths: Vec<&str> = m.files.iter().map(|f| f.path.path.as_str()).collect();
        assert_eq!(paths, ["demo/demo.php", "demo/empty.txt"]);
        assert_eq!((m.files[0].size, m.files[1].size), (14, 0));
        assert_eq!(m.files[0].blake3, blake3::hash(b"<?php // demo\n").to_hex().to_string());
        assert_eq!(m.files[0].md5, DEMO_MD5);
        assert_eq!(m.files[1].md5, "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(m.links.len(), 1);
        assert_eq!((m.links[0].kind, m.links[0].target.as_str()), (LinkKind::Symlink, "demo.php"));
        assert!(m.other.is_empty());

        // the same content from the tar: the files agree, the tar has the hard link besides
        let t: ArchiveManifest = scan(&tar, ArchiveFormat::TarGz).unwrap();
        assert_eq!(t.files, m.files);
        let kinds: Vec<(&str, LinkKind)> =
            t.links.iter().map(|l| (l.path.path.as_str(), l.kind)).collect();
        assert_eq!(kinds, [("demo/hard", LinkKind::Hardlink), ("demo/link", LinkKind::Symlink)]);
        assert_ne!(t.archive.blake3, m.archive.blake3);
    }

    #[test]
    fn manifests_are_written_beside_archives_and_kept_unless_forced() {
        let scratch = Scratch::new("sidecar-run");
        let sub: PathBuf = scratch.0.join("wp-plugins");
        fs::create_dir_all(&sub).unwrap();
        let zip: PathBuf = sub.join("demo.1.0.zip");
        fs::write(&zip, sample_zip()).unwrap();
        fs::write(scratch.0.join("demo-1.0.tar.gz"), sample_tar_gz()).unwrap();
        fs::write(scratch.0.join("broken.zip"), b"not a zip").unwrap();
        fs::write(scratch.0.join("notes.txt"), b"not an archive").unwrap();

        let roots = [scratch.0.clone()];
        assert_eq!(run(&roots, false, Layout::Pretty).unwrap(), Totals { written: 2, kept: 0, failed: 1 });
        let side: PathBuf = sidecar_path(&zip);
        assert_eq!(side, sub.join("demo.1.0.zip.manifest.json"));
        let text: String = fs::read_to_string(&side).unwrap();
        assert!(text.ends_with("}\n"), "{text}");
        let read: ArchiveManifest = serde_json::from_str(&text).unwrap();
        assert_eq!(read, scan(&zip, ArchiveFormat::Zip).unwrap());
        // nothing but the two manifests was added, and a failure leaves none behind
        let mut names: Vec<String> = WalkDir::new(&scratch.0)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "broken.zip", "demo-1.0.tar.gz", "demo-1.0.tar.gz.manifest.json",
                "demo.1.0.zip", "demo.1.0.zip.manifest.json", "notes.txt",
            ]
        );

        // a second run keeps what is there, a forced one writes again; a manifest is never taken for an archive
        fs::write(&side, b"by hand").unwrap();
        assert_eq!(run(&roots, false, Layout::Pretty).unwrap(), Totals { written: 0, kept: 2, failed: 1 });
        assert_eq!(fs::read(&side).unwrap(), b"by hand");
        assert_eq!(run(&roots, true, Layout::Pretty).unwrap(), Totals { written: 2, kept: 0, failed: 1 });
        assert_eq!(fs::read_to_string(&side).unwrap(), text);
        // compact: the same manifest on one line, and only where it is written
        assert_eq!(run(&roots, false, Layout::Compact).unwrap(), Totals { written: 0, kept: 2, failed: 1 });
        assert_eq!(fs::read_to_string(&side).unwrap(), text);
        assert_eq!(run(&roots, true, Layout::Compact).unwrap(), Totals { written: 2, kept: 0, failed: 1 });
        let compact: String = fs::read_to_string(&side).unwrap();
        assert!(compact.ends_with("}\n") && compact.lines().count() == 1, "{compact}");
        assert!(compact.len() < text.len());
        assert_eq!(serde_json::from_str::<ArchiveManifest>(&compact).unwrap(), read);
        // a file named outright must be an archive
        assert!(run(&[scratch.0.join("notes.txt")], false, Layout::Pretty).is_err());
    }
}

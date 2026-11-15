// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
knownfiles-model: what the knownfiles server and its clients have in
common, without any I/O: the ecosystems and kinds, the release key and
its validation, the digests, and the manifest's text formats. A
scanner depends on this crate alone.
*/

pub mod digest;
pub mod ecosystem;
pub mod key;
pub mod manifest;
pub mod sidecar;

pub use digest::{Algo, Digests};
pub use ecosystem::Ecosystem;
pub use key::{KeyError, Kind, ReleaseKey};
pub use manifest::{Entry, Format, Manifest, ManifestError, Source};

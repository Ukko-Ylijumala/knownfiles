// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
knownfiles-model: what the knownfiles server and its clients have in
common, without any I/O: the ecosystems and kinds, the release key and
its validation, the digests, the manifest's text formats, and what
the server answers with: the bundle of manifests and the lookup of a
digest. A scanner depends on this crate alone.
*/

pub mod bundle;
pub mod checked;
pub mod digest;
pub mod ecosystem;
pub mod key;
pub mod lookup;
pub mod manifest;
pub mod sidecar;

pub use bundle::{Answer, BundleError, Served, Status};
pub use checked::Checked;
pub use digest::{Algo, Digests};
pub use ecosystem::Ecosystem;
pub use key::{KeyError, Kind, ReleaseKey};
pub use lookup::{Content, Lookup, Occurrence};
pub use manifest::{Entry, Format, Manifest, ManifestError, Source};

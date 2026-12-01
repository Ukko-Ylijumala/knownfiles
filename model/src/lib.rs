// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
knownfiles-model: what the knownfiles server and its clients have in
common, without any I/O: the ecosystems and kinds, the release key and
its validation, the digests, the manifest's text formats, and what
the server answers with: the bundle of manifests, the lookup of a
digest and the list of digests. A scanner depends on this crate alone.
With the feature `wporg`, also wordpress.org as an upstream, short of
the request: its URLs and its checksum JSON.
*/

pub mod bundle;
pub mod checked;
pub mod digest;
pub mod ecosystem;
pub mod key;
pub mod list;
pub mod lookup;
pub mod manifest;
pub mod sidecar;
#[cfg(feature = "wporg")]
pub mod wporg;

pub use bundle::{Answer, BundleError, Served, Status};
pub use checked::Checked;
pub use digest::{Algo, Digests};
pub use ecosystem::Ecosystem;
pub use key::{KeyError, Kind, ReleaseKey};
pub use list::ListError;
pub use lookup::{Content, Lookup, Occurrence};
pub use manifest::{Entry, Format, Manifest, ManifestError, Source};

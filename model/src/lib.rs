// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
knownfiles-model: what the knownfiles server and its clients have in
common, without any I/O. The ecosystems are here; the release key and
its validation, the digests, and the manifest and bundle formats come
with step A of `docs/plan.md`.
*/

pub mod ecosystem;

pub use ecosystem::Ecosystem;

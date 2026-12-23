//! # rsmediainfo
//!
//! A Rust library for extracting media file metadata through the MediaInfo
//! shared library.
//!
//! ## Overview
//!
//! Provides a safe Rust interface on top of the MediaInfo C library so
//! callers can extract detailed metadata from audio, video, and other media
//! files without writing FFI code themselves. The crate covers the full
//! surface most callers need:
//!
//! - file, reader, and URL inputs through a single [`MediaInfo::parse`]
//!   entrypoint plus a family of specialized helpers
//! - sequential input from pipes and standard input via [`MediaInfo::parse_from_stream`]
//! - structured track models with typed and dynamic attribute access
//! - raw text, JSON, XML, and `%`-delimited template output formats
//! - configurable parsing through [`ParseOptions`]
//! - reusable [`MediaInfoContext`] for batch workloads that parse many
//!   files in a row without repeating the shared library load cost
//! - typed errors for loading, input, I/O and parsing through [`MediaInfoError`]
//! - cross-platform support (Windows, macOS, Linux) for both x86_64 and
//!   arm64 where the underlying library publishes a build
//!
//! ## Library availability
//!
//! Parsing media requires the MediaInfo shared library at runtime.
//! [`MediaInfo::from_xml`] works without it. The default `bundled` feature
//! downloads the target library over HTTPS using Rustls, verifies the archive
//! checksum and stages the library and license files under Cargo's `OUT_DIR`.
//! When distributing an executable, include the library and all accompanying
//! license files or arrange for a system installation.
//!
//! To use a system installation, set `default-features = false` on your
//! `rsmediainfo` dependency. This also skips the download and archive
//! extraction dependencies in the library build.
//!
//! For offline builds, set `RS_MEDIAINFO_CACHE_DIR` to a directory containing
//! the extracted library and license files for the specific version and target and set
//! `RS_MEDIAINFO_SKIP_DOWNLOAD=1`. With an empty cache this skips staging,
//! so the library must be available separately at runtime. Set
//! `RS_MEDIAINFO_LIBRARY_DIR` to override the runtime search directory.
//! `RS_MEDIAINFO_DOWNLOAD_TIMEOUT` sets the download timeout in seconds.
//! Documentation builds on docs.rs skip the download automatically.
//!
//! ## Metadata versions
//!
//! The bundled MediaInfo 26.12 reports MP4 and QuickTime by brand in the
//! General track's `format` field. Video dimensions already account for
//! quarter-turn rotation. Older system libraries and previously saved XML
//! may report `MPEG-4` and dimensions before rotation. [`Track`] preserves
//! the values from the source.
//!
//! ## Quickstart
//!
//! ```no_run
//! use rsmediainfo::MediaInfo;
//!
//! // Parse a file from disk and walk its tracks.
//! let mi = MediaInfo::parse_media_info("video.mp4").unwrap();
//! for track in mi.tracks() {
//!     println!("{} track", track.track_type());
//! }
//! ```
//!
//! Runnable end-to-end examples for the most common workflows live under
//! the crate's `examples/` directory:
//!
//! - `parse_path` — print all tracks and their metadata as JSON for a local file
//! - `parse_reader` — print all tracks as JSON from a file or standard input
//! - `parse_url` — fetch a remote file and parse it through an in-memory
//!   cursor, printing all tracks as JSON
//! - `parse_raw_output` — request native JSON, XML, text or a custom template
//! - `parse_xml` — construct a [`MediaInfo`] directly from a pre-generated
//!   XML string with no shared library required at runtime
//! - `batch_parse` — reuse a [`MediaInfoContext`] to print summaries or
//!   one complete JSON object per file with `--json`
//!
//! Run any of them with `cargo run --example <name>`.
//!
//! ## Thread safety
//!
//! The underlying media library shares option state across every handle in
//! the process, so this crate serializes parse calls behind an internal
//! mutex. The lock is held during reader I/O. Calling a native parse or
//! library probe from a reader callback can deadlock. Pure XML parsing through
//! [`MediaInfo::from_xml`] is fully concurrent and never takes the lock.

mod error;
mod ffi;
pub mod mediainfo;
mod platform;
mod track;
mod xml;

pub use error::{EncodingErrorMode, MediaInfoError, Result};
pub use mediainfo::{
    MediaInfo, MediaInfoContext, MediaInfoInput, MediaInfoSource, ParseOptions, ParseOutput,
    ReadSeek,
};
pub use track::{AttributeValue, Track, TrackId};

/// Crate version, taken from `CARGO_PKG_VERSION` at compile time.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

//! Top-level [`MediaInfo`] type and the parse pipeline that builds it.
//!
//! This module exposes the entrypoints for parsing media files (paths,
//! readers, URLs, raw XML strings), the [`ParseOptions`] builder that
//! configures the parse, the [`MediaInfoSource`] trait that lets a single
//! call accept any of the supported input shapes, and the [`LibVersion`]
//! helper used for runtime feature detection.

use crate::error::{EncodingErrorMode, MediaInfoError, Result};
use crate::ffi::{MediaInfoHandle, MediaInfoLib};
use crate::platform;
use crate::track::Track;
use crate::xml;
use log::{debug, warn};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

const NATIVE_CHUNK_SIZE: usize = 64 * 1024;
// Only seekable inputs can report their length and honor native seek requests.
type SeekFn<R> = fn(&mut R, SeekFrom) -> std::io::Result<u64>;

/// Library version information.
///
/// Holds the parsed major / minor / patch components of the underlying media
/// library so callers can branch on the runtime version when deciding which
/// optional features (cover data, post-call reset, thread-safe handle reuse,
/// XML output naming) are available.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LibVersion {
    /// Major version number, e.g. `20` in `20.09`.
    pub major: u32,
    /// Minor version number, e.g. `9` in `20.09`.
    pub minor: u32,
    /// Patch version number, or `0` when the library reports only
    /// `major.minor`.
    pub patch: u32,
}

impl LibVersion {
    /// Constructs a [`LibVersion`] from explicit `major`, `minor`, and
    /// `patch` components. Useful in tests and for hand-built sentinels.
    pub fn new(major: u32, minor: u32, patch: u32) -> Self {
        LibVersion {
            major,
            minor,
            patch,
        }
    }

    /// Parses a dotted version string into a [`LibVersion`].
    ///
    /// Accepts both `"major.minor"` and `"major.minor.patch"` shapes; a
    /// missing patch component defaults to `0`. Returns `None` only when
    /// the string is empty or the major component is not a valid integer.
    ///
    /// # Example
    ///
    /// ```
    /// use rsmediainfo::mediainfo::LibVersion;
    ///
    /// let v = LibVersion::parse("20.09").unwrap();
    /// assert_eq!(v.major, 20);
    /// assert_eq!(v.minor, 9);
    /// assert_eq!(v.patch, 0);
    /// ```
    pub fn parse(version_str: &str) -> Option<Self> {
        let parts: Vec<&str> = version_str.split('.').collect();
        if parts.is_empty() {
            return None;
        }

        let major = parts.first()?.parse().ok()?;
        let minor = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        let patch = parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);

        Some(LibVersion {
            major,
            minor,
            patch,
        })
    }

    /// Returns `true` when this version supports the `Cover_Data` option
    /// (library 18.3 and newer).
    ///
    /// Older builds always emit cover data when present and have no way
    /// to suppress it; newer builds only emit it when the option is set.
    pub fn supports_cover_data(&self) -> bool {
        *self >= LibVersion::new(18, 3, 0)
    }

    /// Returns `true` when this version supports the `Reset` option
    /// (library 19.9 and newer).
    ///
    /// The reset is used after a parse that set custom options, so the
    /// next parse starts from a clean slate.
    pub fn supports_reset(&self) -> bool {
        *self >= LibVersion::new(19, 9, 0)
    }

    /// Returns the option name to use when requesting XML output from
    /// this version.
    ///
    /// Library 17.10 and newer use `"OLDXML"`; earlier builds use the
    /// plain `"XML"` option name.
    pub fn xml_option_name(&self) -> &'static str {
        if *self >= LibVersion::new(17, 10, 0) {
            "OLDXML"
        } else {
            "XML"
        }
    }

    /// Returns `true` when this version's option-handling code path is
    /// thread-safe (library 20.3 and newer).
    #[allow(dead_code)]
    pub fn is_thread_safe(&self) -> bool {
        *self >= LibVersion::new(20, 3, 0)
    }
}

/// Configuration for a single parse call.
///
/// All fields have sensible defaults (see [`ParseOptions::default`]) and
/// the type uses a chainable builder pattern so callers can override only
/// the options they care about. Every parse entrypoint accepts a
/// `&ParseOptions`, so the same builder can be reused across calls.
///
/// Parse calls are serialized internally so concurrent callers see
/// consistent option state regardless of which thread set them; see the
/// crate-level "Thread safety" section for details.
#[derive(Debug, Clone)]
pub struct ParseOptions {
    /// Explicit path to the shared library. When set, library
    /// auto-detection is bypassed and only this path is tried.
    /// Defaults to `None`.
    pub library_file: Option<PathBuf>,

    /// Directory to search for a bundled shared library before falling
    /// back to system paths. Defaults to `None`, which uses the search
    /// order described by [`MediaInfoContext::new`].
    pub library_search_dir: Option<PathBuf>,

    /// When `true`, the parser extracts embedded cover art as base64
    /// text on the general track. Requires library version 18.3 or
    /// newer; older builds always emit cover data when present and have
    /// no way to suppress it. Defaults to `false`.
    pub cover_data: bool,

    /// Parse-speed knob, where `0.0` favors throughput and `1.0` favors
    /// completeness. Values outside the typical `[0.0, 1.0]` range are
    /// forwarded to the library unchanged. Defaults to `0.5`.
    pub parse_speed: f32,

    /// When `true`, the parser emits the full set of details on every
    /// track (the equivalent of the `--Full` flag on the library's
    /// command line). Defaults to `true`.
    pub full: bool,

    /// When `true`, the parser uses the legacy per-stream display
    /// formatting that some integrations rely on. Defaults to `false`.
    pub legacy_stream_display: bool,

    /// Extra options forwarded to MediaInfo. These override the corresponding
    /// settings for `Complete`, `LegacyStreamDisplay`, `ParseSpeed` and
    /// `Cover_Data`. The wrapper sets `CharSet`, `Output` and `Inform` last so
    /// the result matches [`Self::output`]. On MediaInfo 19.9 and newer,
    /// the crate resets custom options even after a read or open error.
    /// Older builds log a warning and can retain custom options between
    /// calls. Defaults to `None`.
    ///
    /// # Thread safety
    ///
    /// The `Reset` call used to restore the option store after a
    /// custom-options parse mutates process-global state. The parse
    /// pipeline serializes every call via an internal mutex, so
    /// concurrent parses with custom options are safe in the sense
    /// that they will not race against each other — but callers
    /// should still be aware that custom options temporarily take
    /// over the library's global option store for the duration of
    /// each parse. Unrelated FFI callers in the same process that
    /// bypass this crate's lock would observe the transient state.
    pub mediainfo_options: Option<HashMap<String, String>>,

    /// When `Some`, parse calls return a raw text payload in the
    /// requested format instead of building a structured [`MediaInfo`].
    /// Common values include `""` (or `"text"`), `"JSON"`, `"XML"`,
    /// `"OLDXML"`, and `%`-delimited templates such as
    /// `"General;%FileSize%"`. Defaults to `None`.
    pub output: Option<String>,

    /// Buffer size in bytes for the reader-driven parse path. `None`
    /// means "consume the reader in a single `read_to_end` call".
    /// Defaults to `Some(64 * 1024)`. Reader calls reject zero or
    /// unaddressable buffer sizes with [`MediaInfoError::InvalidInput`].
    pub buffer_size: Option<usize>,

    /// Encoding policy retained for compatibility. The native interface
    /// already supplies a Rust string, so this setting has no effect on
    /// native parse results. To decode XML bytes use
    /// [`MediaInfo::from_xml_bytes_with_encoding`].
    pub encoding_errors: EncodingErrorMode,
}

/// Marker trait for reader inputs accepted by the parse pipeline.
///
/// Anything that implements both [`Read`] and [`Seek`] is automatically a
/// [`ReadSeek`]. The trait exists so the parser can take a
/// `&mut dyn ReadSeek` trait object without exposing both bounds at every
/// call site.
pub trait ReadSeek: Read + Seek {}

impl<T: Read + Seek + ?Sized> ReadSeek for T {}

/// A unified input handed to the internal parse pipeline.
///
/// Most callers will go through [`MediaInfoSource`] instead of constructing
/// this enum by hand, but the variants are public so callers that already
/// have one of these shapes can pass them directly.
pub enum MediaInfoInput<'a> {
    /// A path to a media file on disk.
    Path(&'a Path),
    /// A URL the underlying library knows how to open.
    Url(&'a str),
    /// A `Read + Seek` source that the parser will consume through the
    /// buffer-protocol path.
    Reader(&'a mut dyn ReadSeek),
}

/// Conversion trait that lets a single parse call accept any of the
/// supported input shapes (path, URL, reader, or a pre-built
/// [`MediaInfoInput`]).
///
/// Implementations exist for `&Path`, `&PathBuf`, `&str`, `&String`,
/// `&mut R: Read + Seek`, `&mut dyn ReadSeek`, and `MediaInfoInput<'_>`.
/// String inputs are routed to [`MediaInfoInput::Url`] when they contain
/// `://` and to [`MediaInfoInput::Path`] otherwise.
pub trait MediaInfoSource<'a> {
    /// Converts the value into a [`MediaInfoInput`] the parse pipeline
    /// can consume.
    fn into_input(self) -> MediaInfoInput<'a>;
}

impl<'a> MediaInfoSource<'a> for MediaInfoInput<'a> {
    fn into_input(self) -> MediaInfoInput<'a> {
        self
    }
}

impl<'a> MediaInfoSource<'a> for &'a Path {
    fn into_input(self) -> MediaInfoInput<'a> {
        MediaInfoInput::Path(self)
    }
}

impl<'a> MediaInfoSource<'a> for &'a PathBuf {
    fn into_input(self) -> MediaInfoInput<'a> {
        MediaInfoInput::Path(self.as_path())
    }
}

impl<'a> MediaInfoSource<'a> for &'a str {
    fn into_input(self) -> MediaInfoInput<'a> {
        if self.contains("://") {
            MediaInfoInput::Url(self)
        } else {
            MediaInfoInput::Path(Path::new(self))
        }
    }
}

impl<'a> MediaInfoSource<'a> for &'a String {
    fn into_input(self) -> MediaInfoInput<'a> {
        self.as_str().into_input()
    }
}

impl<'a, R: ReadSeek> MediaInfoSource<'a> for &'a mut R {
    fn into_input(self) -> MediaInfoInput<'a> {
        MediaInfoInput::Reader(self)
    }
}

impl<'a> MediaInfoSource<'a> for &'a mut dyn ReadSeek {
    fn into_input(self) -> MediaInfoInput<'a> {
        MediaInfoInput::Reader(self)
    }
}

impl Default for ParseOptions {
    fn default() -> Self {
        ParseOptions {
            library_file: None,
            library_search_dir: None,
            cover_data: false,
            parse_speed: 0.5,
            full: true,
            legacy_stream_display: false,
            mediainfo_options: None,
            output: None,
            buffer_size: Some(NATIVE_CHUNK_SIZE),
            encoding_errors: EncodingErrorMode::default(),
        }
    }
}

impl ParseOptions {
    /// Constructs a new [`ParseOptions`] with all defaults.
    ///
    /// Equivalent to `ParseOptions::default()`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets [`Self::library_file`] to an explicit shared library path,
    /// bypassing the auto-detection search.
    pub fn library_file<P: Into<PathBuf>>(mut self, path: P) -> Self {
        self.library_file = Some(path.into());
        self
    }

    /// Sets [`Self::library_search_dir`] to a directory the loader
    /// should look in before falling back to system paths.
    pub fn library_search_dir<P: Into<PathBuf>>(mut self, path: P) -> Self {
        self.library_search_dir = Some(path.into());
        self
    }

    /// Sets [`Self::cover_data`].
    ///
    /// When `true`, embedded cover art is exposed as a base64 string on
    /// the general track. Requires library version 18.3 or newer.
    /// The wrapper returns the value reported by MediaInfo without
    /// inspecting the original file or modifying the image bytes.
    pub fn cover_data(mut self, cover_data: bool) -> Self {
        self.cover_data = cover_data;
        self
    }

    /// Sets [`Self::parse_speed`].
    ///
    /// Values outside the typical `[0.0, 1.0]` range are forwarded to
    /// the library unchanged.
    pub fn parse_speed(mut self, speed: f32) -> Self {
        self.parse_speed = speed;
        self
    }

    /// Sets [`Self::full`].
    ///
    /// Defaults to `true`. Set this to `false` for abbreviated output.
    pub fn full(mut self, full: bool) -> Self {
        self.full = full;
        self
    }

    /// Sets [`Self::legacy_stream_display`].
    pub fn legacy_stream_display(mut self, legacy: bool) -> Self {
        self.legacy_stream_display = legacy;
        self
    }

    /// Sets [`Self::mediainfo_options`] to a map of extra option
    /// key/value pairs that the parse call will forward to the
    /// underlying library.
    ///
    /// See [`Self::mediainfo_options`](field@Self::mediainfo_options) for option precedence. MediaInfo
    /// 19.9 and newer support resetting options after the parse. Older
    /// builds log a warning and can retain custom options between calls.
    pub fn mediainfo_options(mut self, options: HashMap<String, String>) -> Self {
        self.mediainfo_options = Some(options);
        self
    }

    /// Sets [`Self::output`].
    ///
    /// When set, parse calls return raw text instead of structured data.
    /// See the field doc for the list of accepted format strings.
    pub fn output<S: Into<String>>(mut self, output: S) -> Self {
        self.output = Some(output.into());
        self
    }

    /// Sets [`Self::buffer_size`].
    ///
    /// `None` reads the entire input in a single `read_to_end` call;
    /// `Some(n)` reads up to `n` bytes at a time. Both modes feed the
    /// native library in chunks of at most 64 KiB.
    pub fn buffer_size(mut self, size: Option<usize>) -> Self {
        self.buffer_size = size;
        self
    }

    /// Sets [`Self::encoding_errors`].
    ///
    /// Native parse results are already strings. To apply this policy to
    /// XML bytes, pass the field to [`MediaInfo::from_xml_bytes_with_encoding`].
    ///
    /// # Example
    ///
    /// ```
    /// use rsmediainfo::{ParseOptions, EncodingErrorMode};
    ///
    /// let options = ParseOptions::new()
    ///     .encoding_errors(EncodingErrorMode::Replace);
    /// let xml = b"<File><track type='General'><Title>\xff</Title></track></File>";
    /// let info = rsmediainfo::MediaInfo::from_xml_bytes_with_encoding(xml, options.encoding_errors)?;
    /// assert_eq!(info.tracks()[0].get_string("title"), Some("\u{fffd}"));
    /// # Ok::<(), rsmediainfo::MediaInfoError>(())
    /// ```
    pub fn encoding_errors(mut self, mode: EncodingErrorMode) -> Self {
        self.encoding_errors = mode;
        self
    }
}

/// Wrapper that JSON output has.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MediaInfoJson {
    /// Media content.
    pub media: MediaInfo,
}

/// A parsed media file: an ordered list of [`Track`] values plus the
/// associated track-shortcut accessors.
///
/// Build a [`MediaInfo`] by calling one of the parse entrypoints
/// ([`MediaInfo::parse`], [`MediaInfo::parse_media_info`],
/// [`MediaInfo::parse_path`], [`MediaInfo::parse_from_reader`]) or by
/// passing a pre-generated XML string to [`MediaInfo::from_xml`]. The
/// resulting value is `Send + Sync + Clone` and can be moved across
/// threads freely.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    #[serde(alias = "@ref")]
    pub path: Option<PathBuf>,

    /// Tracks in source order, exposed through [`MediaInfo::tracks`].
    #[serde(alias = "track")]
    tracks: Vec<Track>,
}

/// Acquires the process-wide parse lock.
///
/// The underlying media library exposes a single global option store: every
/// `MediaInfo_Option` call (parse speed, output format, completion level,
/// custom options, the post-parse `Reset`, and so on) mutates state that is
/// shared by every handle in the process. Two threads that call into the
/// library with different options simultaneously can therefore observe each
/// other's settings, which produces non-deterministic results — or, on older
/// library builds without thread-safe option handling, outright crashes.
///
/// This guard serializes the entire parse pipeline so callers always see the
/// options they configured. The lock has no effect on `MediaInfo::from_xml`
/// (pure XML parsing does not touch the FFI) and is held only for the
/// duration of a single parse call. The cost is one extra mutex acquire per
/// parse, which is negligible compared to the work the library performs.
fn parse_lock() -> std::sync::MutexGuard<'static, ()> {
    static PARSE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    PARSE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .expect("parse lock poisoned")
}

/// Already-loaded MediaInfo library plus cached version metadata.
///
/// Passed into the `*_internal_unlocked` parse functions so they do not
/// have to reload the shared library on every call. The lifetime borrows
/// from either a [`MediaInfoContext`] or a transient load in the free
/// function fallback path; the struct itself is a cheap stack value.
struct LoadedLibrary<'a> {
    lib: &'a Arc<MediaInfoLib>,
    version: LibVersion,
    version_number: &'a str,
}

// Keep the reset inside the parse lock, including on early I/O or open errors.
struct ResetOptionsOnDrop<'a>(&'a MediaInfoHandle);

impl Drop for ResetOptionsOnDrop<'_> {
    fn drop(&mut self) {
        self.0.option("Reset", "");
    }
}

/// Process-wide lazy default [`MediaInfoContext`].
///
/// `OnceLock` gives the single-initialization guarantee, the inner
/// `RwLock<Option<...>>` lets [`MediaInfo::reset_default_context`] swap
/// the stored value back to `None` so the next parse call rebuilds it.
/// Reads on the happy path take a shared `RwLock::read` guard, which is
/// effectively free on an uncontended lock.
static DEFAULT_CONTEXT: OnceLock<RwLock<Option<Arc<MediaInfoContext>>>> = OnceLock::new();

/// Returns the process-wide default [`MediaInfoContext`], constructing
/// it on first call.
///
/// A load failure is returned to the caller directly rather than
/// cached: subsequent calls will retry, which keeps the error path
/// transparent for users who fix their environment mid-process.
/// [`MediaInfo::reset_default_context`] can be used to force a retry
/// after a successful context has been installed.
fn default_context() -> Result<Arc<MediaInfoContext>> {
    let lock = DEFAULT_CONTEXT.get_or_init(|| RwLock::new(None));

    {
        let guard = lock.read().expect("default context lock poisoned");
        if let Some(ctx) = guard.as_ref() {
            return Ok(Arc::clone(ctx));
        }
    }

    let mut guard = lock.write().expect("default context lock poisoned");
    if let Some(ctx) = guard.as_ref() {
        return Ok(Arc::clone(ctx));
    }

    let ctx = Arc::new(MediaInfoContext::new()?);
    *guard = Some(Arc::clone(&ctx));
    Ok(ctx)
}

/// Drops the cached default [`MediaInfoContext`] so the next free
/// function parse call rebuilds it from scratch.
///
/// Use this after a successful load to pick up a changed library path.
/// Failed loads are retried automatically.
pub fn reset_default_context() {
    if let Some(lock) = DEFAULT_CONTEXT.get() {
        let mut guard = lock.write().expect("default context lock poisoned");
        *guard = None;
    }
}

/// Loads the MediaInfo shared library and probes its version.
///
/// This is the one-time expensive work that used to run on every parse
/// call: resolving the candidate library paths, calling `dlopen` (or the
/// platform equivalent), binding every FFI symbol, creating a temporary
/// handle to query `Info_Version`, and parsing the resulting version
/// string into a [`LibVersion`]. The returned tuple lets the caller
/// build a [`LoadedLibrary`] once and reuse it across many parses.
///
/// The throwaway probe handle used to read `Info_Version` issues
/// `MediaInfo_New` and `MediaInfo_Delete` calls, which are not
/// thread-safe on every libmediainfo build. To avoid racing against an
/// in-flight parse on another thread, this function takes the global
/// parse lock for the duration of the probe. Callers **must not**
/// already hold the parse lock when calling this function, or the
/// second acquisition will deadlock.
fn load_library_full(
    library_file: Option<&Path>,
    library_search_dir: Option<&Path>,
) -> Result<(Arc<MediaInfoLib>, String, LibVersion)> {
    let search_dir = library_search_dir
        .map(PathBuf::from)
        .or_else(MediaInfo::default_library_search_dir);

    let paths = if let Some(path) = library_file {
        vec![path.to_path_buf()]
    } else {
        platform::get_library_paths(search_dir.as_deref())
    };

    let lib = Arc::new(MediaInfoLib::load_from_paths(&paths)?);

    // Serialize the probe with any concurrent parse. The probe handle
    // drops before the guard is released, so both `MediaInfo_New` and
    // `MediaInfo_Delete` happen inside the locked region.
    let _parse_guard = parse_lock();
    let probe_handle = MediaInfoHandle::new(lib.clone());
    let version_str = probe_handle.option("Info_Version", "");

    let version_number = MediaInfo::extract_version_number(&version_str)?;
    let version =
        LibVersion::parse(&version_number).ok_or(MediaInfoError::VersionDetectionFailed)?;

    Ok((lib, version_number, version))
}

/// Return value of the parse entrypoints that accept arbitrary
/// [`ParseOptions::output`] modes.
///
/// When the caller leaves `output` unset, parse calls return the
/// [`ParseOutput::MediaInfo`] variant carrying a structured value. When
/// the caller sets `output` (to `"JSON"`, `"text"`, a template string,
/// and so on), parse calls return [`ParseOutput::Output`] carrying the
/// raw text the underlying library produced.
///
/// Use [`MediaInfo::parse_media_info`] or
/// [`MediaInfo::parse_to_string`] when you know in advance which shape
/// you want and would rather not pattern-match on the result.
#[derive(Debug, Clone, PartialEq)]
pub enum ParseOutput {
    /// Structured parse result, returned when no `output` mode is set.
    MediaInfo(MediaInfo),
    /// Raw text payload, returned when an `output` mode is set.
    Output(String),
}

impl ParseOutput {
    /// Returns the inner [`MediaInfo`] by reference, or `None` when this
    /// is a raw-output result.
    pub fn as_media_info(&self) -> Option<&MediaInfo> {
        match self {
            ParseOutput::MediaInfo(mi) => Some(mi),
            ParseOutput::Output(_) => None,
        }
    }

    /// Returns the raw output text by reference, or `None` when this is
    /// a structured result.
    pub fn as_output(&self) -> Option<&str> {
        match self {
            ParseOutput::MediaInfo(_) => None,
            ParseOutput::Output(text) => Some(text.as_str()),
        }
    }

    /// Consumes the enum and yields the [`MediaInfo`] if present.
    pub fn into_media_info(self) -> Option<MediaInfo> {
        match self {
            ParseOutput::MediaInfo(mi) => Some(mi),
            ParseOutput::Output(_) => None,
        }
    }

    /// Consumes the enum and yields the raw output if present.
    pub fn into_output(self) -> Option<String> {
        match self {
            ParseOutput::MediaInfo(_) => None,
            ParseOutput::Output(text) => Some(text),
        }
    }
}

impl MediaInfo {
    /// Constructs a [`MediaInfo`] directly from an owned list of tracks.
    ///
    /// This is the lowest-level constructor and is mostly useful for
    /// tests and for callers that produce tracks through some path
    /// other than the parse entrypoints.
    pub fn new(tracks: Vec<Track>) -> Self {
        MediaInfo { path: None, tracks }
    }

    pub fn from_json(json: &str) -> Result<Self> {
        let jd = &mut serde_json::Deserializer::from_str(json);

        let mij = MediaInfoJson::deserialize(jd)
            .map_err(|err| {
                MediaInfoError::JsonParseError(err.to_string())
            })?;

        Ok(mij.media)
    }

    /// Constructs a [`MediaInfo`] from a pre-generated XML string.
    ///
    /// Accepts both `OLDXML` (`<File>`) and `XML` (`<media>`). Field names
    /// and units follow the input format. Tracks from multiple files are
    /// returned in document order.
    ///
    /// This entrypoint never touches the underlying media library, so it
    /// works in environments where the shared library is not available
    /// at runtime.
    ///
    /// # Errors
    ///
    /// Returns [`MediaInfoError::XmlParseError`] when the XML parser
    /// encounters malformed or incomplete input.
    ///
    /// # Example
    ///
    /// ```
    /// use rsmediainfo::MediaInfo;
    ///
    /// let xml = r#"<?xml version="1.0"?><File><track type="General"><Format>MKV</Format></track></File>"#;
    /// let mi = MediaInfo::from_xml(xml).unwrap();
    /// assert_eq!(mi.tracks().len(), 1);
    /// ```
    pub fn from_xml(xml: &str) -> Result<Self> {
        Self::from_xml_with_encoding(xml, EncodingErrorMode::Strict)
    }

    /// Equivalent to [`Self::from_xml`]. A Rust string is already valid
    /// UTF-8, so the encoding mode has no effect. Use
    /// [`Self::from_xml_bytes_with_encoding`] for undecoded input.
    ///
    /// # Errors
    ///
    /// Same as [`Self::from_xml`].
    ///
    /// # Example
    ///
    /// ```
    /// use rsmediainfo::{MediaInfo, EncodingErrorMode};
    ///
    /// let xml = r#"<?xml version="1.0"?><File><track type="General"><Format>MKV</Format></track></File>"#;
    /// let mi = MediaInfo::from_xml_with_encoding(xml, EncodingErrorMode::Strict).unwrap();
    /// assert_eq!(mi.tracks().len(), 1);
    /// ```
    pub fn from_xml_with_encoding(xml: &str, encoding_mode: EncodingErrorMode) -> Result<Self> {
        let tracks = xml::parse_xml_with_encoding(xml, encoding_mode)?;
        Ok(MediaInfo { path: None, tracks })
    }

    /// Constructs a [`MediaInfo`] from a raw XML byte buffer with a
    /// caller-supplied [`EncodingErrorMode`].
    ///
    /// Use this when the source bytes may not be valid UTF-8 and the
    /// caller wants to control how invalid sequences are handled.
    ///
    /// # Errors
    ///
    /// Returns [`MediaInfoError::XmlParseError`] for malformed XML or
    /// for invalid UTF-8 under [`EncodingErrorMode::Strict`].
    pub fn from_xml_bytes_with_encoding(
        xml_bytes: &[u8],
        encoding_mode: EncodingErrorMode,
    ) -> Result<Self> {
        let tracks = xml::parse_xml_bytes_with_encoding(xml_bytes, encoding_mode)?;
        Ok(MediaInfo { path: None, tracks })
    }

    /// Constructs a [`MediaInfo`] from a raw XML byte buffer using the
    /// default strict encoding mode.
    ///
    /// # Errors
    ///
    /// Returns [`MediaInfoError::XmlParseError`] for malformed XML or
    /// for invalid UTF-8.
    pub fn from_xml_bytes(xml_bytes: &[u8]) -> Result<Self> {
        Self::from_xml_bytes_with_encoding(xml_bytes, EncodingErrorMode::Strict)
    }

    /// Returns `true` when the underlying media library can be loaded
    /// and a test handle can be created against it.
    ///
    /// This is the right way to probe whether parsing is possible at all
    /// before attempting a parse — it never panics and never returns an
    /// error, just `false` when the library is missing or unusable.
    ///
    /// When `library_file` is `Some`, only that path is tried; when it
    /// is `None`, the standard auto-detection search runs (see
    /// [`ParseOptions::library_search_dir`] for the resolution order).
    ///
    /// # Example
    ///
    /// ```no_run
    /// use rsmediainfo::MediaInfo;
    /// use std::path::Path;
    ///
    /// if MediaInfo::can_parse(None) {
    ///     println!("library is available");
    /// }
    ///
    /// if MediaInfo::can_parse(Some(Path::new("/usr/lib/libmediainfo.so"))) {
    ///     println!("custom library is available");
    /// }
    /// ```
    pub fn can_parse(library_file: Option<&Path>) -> bool {
        load_library_full(library_file, None).is_ok()
    }

    /// Drops the cached process-wide default [`MediaInfoContext`].
    ///
    /// Free parse functions on [`MediaInfo`] route through a lazily
    /// initialized default context that stays alive for the process
    /// lifetime after the first successful parse. Calling this function
    /// releases the cached context so the next parse call rebuilds it
    /// from scratch. Useful when:
    ///
    /// - The process intentionally installed a new library copy and
    ///   wants new parses to pick it up.
    /// - A test wants to force a clean default-context state between
    ///   runs.
    ///
    /// Failed loads are retried automatically without a reset.
    pub fn reset_default_context() {
        reset_default_context();
    }

    /// Loads the library and returns the version number as text and as
    /// a parsed [`LibVersion`].
    ///
    /// For example, `MediaInfoLib - v20.09` yields the string `"20.09"`.
    /// The parsed value provides feature-detection helpers.
    ///
    /// # Errors
    ///
    /// Returns [`MediaInfoError::LibraryNotFound`] when the library
    /// cannot be loaded, or [`MediaInfoError::VersionDetectionFailed`]
    /// when the loaded library reports a version string the crate
    /// cannot interpret.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use rsmediainfo::MediaInfo;
    ///
    /// if MediaInfo::can_parse(None) {
    ///     let (version_str, version) = MediaInfo::library_version(None).unwrap();
    ///     println!("library version: {version_str}");
    ///     if version.supports_cover_data() {
    ///         println!("cover data extraction is available");
    ///     }
    /// }
    /// ```
    pub fn library_version(library_file: Option<&Path>) -> Result<(String, LibVersion)> {
        let (_lib, version_number, version) = load_library_full(library_file, None)?;
        Ok((version_number, version))
    }

    /// Probes the library and returns the path or filename accepted by the
    /// dynamic loader. A system search may return only the filename.
    ///
    /// This performs a fresh lookup like [`Self::library_version`]. To inspect
    /// a running context, use [`MediaInfoContext::library_path`].
    ///
    /// # Errors
    ///
    /// Same as [`Self::library_version`].
    pub fn library_path(library_file: Option<&Path>) -> Result<PathBuf> {
        let (lib, _, _) = load_library_full(library_file, None)?;
        Ok(lib.path.clone())
    }

    /// Parses any supported source (path, URL, or reader) using the
    /// default [`ParseOptions`].
    ///
    /// This is the primary entrypoint for the structured parse pipeline.
    /// The result is always [`ParseOutput::MediaInfo`] because the
    /// default options leave [`ParseOptions::output`] unset.
    ///
    /// # Errors
    ///
    /// Returns [`MediaInfoError::LibraryNotFound`] if the underlying
    /// library cannot be loaded, [`MediaInfoError::FileNotFound`] for a
    /// missing path, [`MediaInfoError::ParseError`] for an unparseable
    /// file or URL, [`MediaInfoError::IoError`] for reader I/O failures,
    /// and [`MediaInfoError::XmlParseError`] when the library produces
    /// XML output the crate cannot interpret.
    pub fn parse<'a, S>(source: S) -> Result<ParseOutput>
    where
        S: MediaInfoSource<'a>,
    {
        Self::parse_with_options(source, &ParseOptions::default())
    }

    /// Path-typed alias for [`MediaInfo::parse`] that accepts any
    /// `AsRef<Path>` value.
    ///
    /// Useful when the caller already has a `String`, `PathBuf`, or
    /// `&Path` and would rather not go through the [`MediaInfoSource`]
    /// generic dispatch.
    pub fn parse_path<P: AsRef<Path>>(path: P) -> Result<ParseOutput> {
        Self::parse(path.as_ref())
    }

    /// Parses any supported source and returns the result as a
    /// structured [`MediaInfo`] directly.
    ///
    /// This is the right entrypoint when the caller knows it does not
    /// want raw text output. Equivalent to calling [`MediaInfo::parse`]
    /// and pattern-matching for the [`ParseOutput::MediaInfo`] variant.
    ///
    /// # Errors
    ///
    /// Same as [`MediaInfo::parse`].
    pub fn parse_media_info<'a, S>(source: S) -> Result<Self>
    where
        S: MediaInfoSource<'a>,
    {
        Self::parse_media_info_with_options(source, &ParseOptions::default())
    }

    /// Path-typed alias for [`MediaInfo::parse_media_info`] that accepts
    /// any `AsRef<Path>` value.
    pub fn parse_media_info_path<P: AsRef<Path>>(path: P) -> Result<Self> {
        Self::parse_media_info(path.as_ref())
    }

    /// Parses any supported source with caller-supplied [`ParseOptions`]
    /// and returns the result as a structured [`MediaInfo`].
    ///
    /// # Errors
    ///
    /// In addition to the errors documented on [`MediaInfo::parse`],
    /// returns [`MediaInfoError::InvalidInput`] when `options.output`
    /// is set — that combination is rejected because the structured
    /// return type cannot represent raw text output.
    pub fn parse_media_info_with_options<'a, S>(source: S, options: &ParseOptions) -> Result<Self>
    where
        S: MediaInfoSource<'a>,
    {
        if options.output.is_some() {
            return Err(MediaInfoError::invalid_input(
                "output is only supported by parse or parse_with_options",
            ));
        }

        match Self::parse_with_options(source, options)? {
            ParseOutput::MediaInfo(mi) => Ok(mi),
            ParseOutput::Output(_) => Err(MediaInfoError::invalid_input(
                "output is only supported by parse or parse_with_options",
            )),
        }
    }

    /// Path-typed alias for [`MediaInfo::parse_media_info_with_options`].
    pub fn parse_media_info_path_with_options<P: AsRef<Path>>(
        path: P,
        options: &ParseOptions,
    ) -> Result<Self> {
        Self::parse_media_info_with_options(path.as_ref(), options)
    }

    /// Parses any supported source with caller-supplied [`ParseOptions`].
    ///
    /// The return type is [`ParseOutput`] because `options.output` may
    /// request raw text output, in which case the returned variant is
    /// [`ParseOutput::Output`]. When `options.output` is unset, the
    /// returned variant is always [`ParseOutput::MediaInfo`].
    ///
    /// # Errors
    ///
    /// Same as [`MediaInfo::parse`].
    pub fn parse_with_options<'a, S>(source: S, options: &ParseOptions) -> Result<ParseOutput>
    where
        S: MediaInfoSource<'a>,
    {
        let input = source.into_input();
        Self::parse_input_with_options(input, options)
    }

    /// Path-typed alias for [`MediaInfo::parse_with_options`].
    pub fn parse_path_with_options<P: AsRef<Path>>(
        path: P,
        options: &ParseOptions,
    ) -> Result<ParseOutput> {
        Self::parse_with_options(path.as_ref(), options)
    }

    /// Alias for [`MediaInfo::parse`]. Kept for symmetry with the
    /// `*_with_options` family.
    pub fn parse_source<'a, S>(source: S) -> Result<ParseOutput>
    where
        S: MediaInfoSource<'a>,
    {
        Self::parse(source)
    }

    /// Alias for [`MediaInfo::parse_with_options`]. Kept for symmetry.
    pub fn parse_source_with_options<'a, S>(
        source: S,
        options: &ParseOptions,
    ) -> Result<ParseOutput>
    where
        S: MediaInfoSource<'a>,
    {
        Self::parse_with_options(source, options)
    }

    /// Parses a media file from disk and returns the raw text output the
    /// underlying library produces in the requested format.
    ///
    /// `output_format` is forwarded as the library's `Inform` option and
    /// controls the shape of the returned string. Common values:
    ///
    /// - `""` — default human-readable text report
    /// - `"text"` — alias for the empty string
    /// - `"JSON"` — JSON document
    /// - `"XML"` / `"OLDXML"` — XML document
    /// - `%`-delimited templates such as `"General;%FileSize%"`
    ///
    /// # Errors
    ///
    /// Same as [`MediaInfo::parse`].
    pub fn parse_to_string<P: AsRef<Path>>(filename: P, output_format: &str) -> Result<String> {
        let options = ParseOptions::new().output(output_format.to_string());
        Self::parse_to_string_internal(filename, &options)
    }

    /// Parses a media file from disk with caller-supplied [`ParseOptions`]
    /// and returns the raw text output the library produces.
    ///
    /// Use this overload when you need to combine an explicit output
    /// format with other option overrides (parse speed, full mode, custom
    /// `mediainfo_options`, etc.). The `output_format` from the options
    /// value is the one that takes effect.
    ///
    /// # Errors
    ///
    /// Same as [`MediaInfo::parse`].
    pub fn parse_to_string_with_options<P: AsRef<Path>>(
        filename: P,
        options: &ParseOptions,
    ) -> Result<String> {
        Self::parse_to_string_internal(filename, options)
    }

    fn parse_to_string_internal<P: AsRef<Path>>(
        filename: P,
        options: &ParseOptions,
    ) -> Result<String> {
        // The library must be resolved BEFORE we acquire the parse
        // lock: `load_library_full` and `default_context` both take
        // the parse lock internally to serialize their probe handles,
        // so entering them while already holding it would deadlock.
        if options.library_file.is_some() || options.library_search_dir.is_some() {
            // Honor the v0.1.0 contract: when the caller pins the
            // library path or search directory, load a fresh library
            // for this call instead of reusing the cached default
            // context.
            let (lib, version_number, version) = load_library_full(
                options.library_file.as_deref(),
                options.library_search_dir.as_deref(),
            )?;
            let _parse_guard = parse_lock();
            let loaded = LoadedLibrary {
                lib: &lib,
                version,
                version_number: &version_number,
            };
            return Self::parse_to_string_internal_unlocked(&loaded, filename, options);
        }

        let ctx = default_context()?;
        let _parse_guard = parse_lock();
        let loaded = ctx.loaded();
        Self::parse_to_string_internal_unlocked(&loaded, filename, options)
    }

    fn parse_to_string_internal_unlocked<P: AsRef<Path>>(
        loaded: &LoadedLibrary<'_>,
        filename: P,
        options: &ParseOptions,
    ) -> Result<String> {
        let path = filename.as_ref();
        let path_str = path.to_string_lossy().to_string();

        // Strings that look like URLs are routed straight to the URL
        // entrypoint rather than being interpreted as filesystem paths.
        if path_str.contains("://") {
            return Self::parse_to_string_from_url_unlocked(loaded, &path_str, options);
        }

        let handle = MediaInfoHandle::new(loaded.lib.clone());

        let _reset = Self::configure_handle(&handle, loaded, options);

        // Probe the filesystem first so missing-file errors surface as
        // FileNotFound rather than the more generic library parse error.
        if !path.exists() {
            return Err(MediaInfoError::file_not_found(path));
        }

        if handle.open(&path_str) == 0 {
            return Err(MediaInfoError::parse_error(&path_str));
        }

        Ok(handle.inform())
    }

    fn parse_to_string_from_url(url: &str, options: &ParseOptions) -> Result<String> {
        // Resolve the library before taking the parse lock so the
        // inner probe-handle serialization in `load_library_full` /
        // `default_context` does not re-enter the lock.
        if options.library_file.is_some() || options.library_search_dir.is_some() {
            let (lib, version_number, version) = load_library_full(
                options.library_file.as_deref(),
                options.library_search_dir.as_deref(),
            )?;
            let _parse_guard = parse_lock();
            let loaded = LoadedLibrary {
                lib: &lib,
                version,
                version_number: &version_number,
            };
            return Self::parse_to_string_from_url_unlocked(&loaded, url, options);
        }

        let ctx = default_context()?;
        let _parse_guard = parse_lock();
        let loaded = ctx.loaded();
        Self::parse_to_string_from_url_unlocked(&loaded, url, options)
    }

    fn parse_to_string_from_url_unlocked(
        loaded: &LoadedLibrary<'_>,
        url: &str,
        options: &ParseOptions,
    ) -> Result<String> {
        let handle = MediaInfoHandle::new(loaded.lib.clone());

        let reset = Self::configure_handle(&handle, loaded, options);

        if handle.open(url) == 0 {
            // The fallback configures its own handle.
            drop(reset);
            drop(handle);

            // The native opener could not handle the URL. For plain HTTP we
            // try a built-in fetch fallback so the caller still gets results
            // when the underlying library was built without CURL support.
            if url.starts_with("http://") {
                debug!(
                    "native URL opener could not handle {}; falling back to built-in HTTP fetch",
                    url
                );
                return Self::parse_url_via_http(loaded, url, options);
            }

            return Err(MediaInfoError::parse_error(url));
        }

        Ok(handle.inform())
    }

    /// Parses any `Read + Seek` source through the buffer-protocol path.
    ///
    /// The parser rewinds the reader to the start, then reads binary data in
    /// chunks and follows MediaInfo's seek requests. The final position is
    /// unspecified. Use [`Self::parse_from_stream`] for sequential input.
    ///
    /// # Errors
    ///
    /// Same as [`MediaInfo::parse`].
    pub fn parse_from_reader<R: ReadSeek + ?Sized>(reader: &mut R) -> Result<ParseOutput> {
        Self::parse_from_reader_with_options(reader, &ParseOptions::default())
    }

    /// Parses any `Read + Seek` source with caller-supplied
    /// [`ParseOptions`].
    ///
    /// When `options.output` is set, this returns
    /// [`ParseOutput::Output`] carrying the raw text payload; otherwise
    /// it returns [`ParseOutput::MediaInfo`] carrying a structured
    /// value built from the library's XML output.
    ///
    /// # Errors
    ///
    /// Same as [`MediaInfo::parse`].
    pub fn parse_from_reader_with_options<R: ReadSeek + ?Sized>(
        mut reader: &mut R,
        options: &ParseOptions,
    ) -> Result<ParseOutput> {
        Self::parse_input_with_options(MediaInfoInput::Reader(&mut reader), options)
    }

    /// Parses a sequential source such as standard input or a pipe.
    ///
    /// Reading begins at the current position. MediaInfo may finish before EOF.
    /// Without a known length or random access, some metadata may be missing.
    /// Prefer [`Self::parse_from_reader`] when the source supports seeking.
    ///
    /// # Errors
    ///
    /// Returns I/O errors from the stream and the same library and XML errors
    /// as [`Self::parse_from_reader`].
    pub fn parse_from_stream<R: Read + ?Sized>(stream: &mut R) -> Result<ParseOutput> {
        Self::parse_from_stream_with_options(stream, &ParseOptions::default())
    }

    /// Parses a sequential source with the given options, including raw output.
    ///
    /// The default reads in chunks. With `buffer_size(None)`, the entire
    /// remaining stream is buffered until EOF and parsed as seekable data.
    /// Only use that mode with finite inputs that fit in memory.
    ///
    /// # Errors
    ///
    /// Same as [`Self::parse_from_stream`]. Invalid buffer sizes return
    /// [`MediaInfoError::InvalidInput`].
    pub fn parse_from_stream_with_options<R: Read + ?Sized>(
        stream: &mut R,
        options: &ParseOptions,
    ) -> Result<ParseOutput> {
        let output = Self::parse_reader_to_string_internal(stream, options, None)?;
        Self::parse_output(output, options)
    }

    /// Parses a [`MediaInfoInput`] using the default [`ParseOptions`].
    ///
    /// Use this when you have a pre-built [`MediaInfoInput`] (for
    /// example, after threading one through your own dispatch logic).
    /// Most callers should prefer the more ergonomic [`MediaInfo::parse`]
    /// or one of its specialized helpers.
    pub fn parse_input(input: MediaInfoInput<'_>) -> Result<ParseOutput> {
        Self::parse_input_with_options(input, &ParseOptions::default())
    }

    /// Parses a [`MediaInfoInput`] with caller-supplied [`ParseOptions`].
    ///
    /// Behaves like [`MediaInfo::parse_with_options`] but takes the
    /// already-converted [`MediaInfoInput`] enum.
    pub fn parse_input_with_options(
        input: MediaInfoInput<'_>,
        options: &ParseOptions,
    ) -> Result<ParseOutput> {
        let output = Self::parse_input_to_string_with_options(input, options)?;
        Self::parse_output(output, options)
    }

    fn parse_output(output: String, options: &ParseOptions) -> Result<ParseOutput> {
        if options.output.is_some() {
            return Ok(ParseOutput::Output(output));
        }

        let mi = Self::from_xml_with_encoding(&output, options.encoding_errors)?;
        Ok(ParseOutput::MediaInfo(mi))
    }

    /// Parses a [`MediaInfoInput`] in raw-output mode.
    ///
    /// `output_format` is forwarded as the library's `Inform` option;
    /// see [`MediaInfo::parse_to_string`] for the list of common values.
    pub fn parse_input_to_string(input: MediaInfoInput<'_>, output_format: &str) -> Result<String> {
        let options = ParseOptions::new().output(output_format.to_string());
        Self::parse_input_to_string_with_options(input, &options)
    }

    /// Parses a [`MediaInfoInput`] in raw-output mode with
    /// caller-supplied [`ParseOptions`].
    pub fn parse_input_to_string_with_options(
        input: MediaInfoInput<'_>,
        options: &ParseOptions,
    ) -> Result<String> {
        match input {
            MediaInfoInput::Path(path) => Self::parse_to_string_with_options(path, options),
            MediaInfoInput::Url(url) => Self::parse_to_string_from_url(url, options),
            MediaInfoInput::Reader(reader) => {
                Self::parse_reader_to_string_with_options(reader, options)
            }
        }
    }

    /// Parses any `Read + Seek` source and returns the raw text payload
    /// the library produces in the requested format.
    ///
    /// `output_format` is forwarded as the library's `Inform` option.
    /// See [`MediaInfo::parse_to_string`] for the list of common values.
    pub fn parse_reader_to_string<R: ReadSeek + ?Sized>(
        reader: &mut R,
        output_format: &str,
    ) -> Result<String> {
        let options = ParseOptions::new().output(output_format.to_string());
        Self::parse_reader_to_string_internal(reader, &options, Some(Seek::seek))
    }

    /// Parses any `Read + Seek` source with caller-supplied
    /// [`ParseOptions`] and returns the raw text payload.
    pub fn parse_reader_to_string_with_options<R: ReadSeek + ?Sized>(
        reader: &mut R,
        options: &ParseOptions,
    ) -> Result<String> {
        Self::parse_reader_to_string_internal(reader, options, Some(Seek::seek))
    }

    fn parse_reader_to_string_internal<R: Read + ?Sized>(
        reader: &mut R,
        options: &ParseOptions,
        seek: Option<SeekFn<R>>,
    ) -> Result<String> {
        // Resolve the library before taking the parse lock so the
        // inner probe-handle serialization in `load_library_full` /
        // `default_context` does not re-enter the lock.
        if options.library_file.is_some() || options.library_search_dir.is_some() {
            let (lib, version_number, version) = load_library_full(
                options.library_file.as_deref(),
                options.library_search_dir.as_deref(),
            )?;
            let _parse_guard = parse_lock();
            let loaded = LoadedLibrary {
                lib: &lib,
                version,
                version_number: &version_number,
            };
            return Self::parse_reader_to_string_internal_unlocked(&loaded, reader, options, seek);
        }

        let ctx = default_context()?;
        let _parse_guard = parse_lock();
        let loaded = ctx.loaded();
        Self::parse_reader_to_string_internal_unlocked(&loaded, reader, options, seek)
    }

    fn parse_reader_to_string_internal_unlocked<R: Read + ?Sized>(
        loaded: &LoadedLibrary<'_>,
        reader: &mut R,
        options: &ParseOptions,
        seek: Option<SeekFn<R>>,
    ) -> Result<String> {
        if options
            .buffer_size
            .is_some_and(|size| size == 0 || size > isize::MAX as usize)
        {
            return Err(MediaInfoError::invalid_input(
                "buffer_size must be a positive, addressable byte count or None",
            ));
        }

        let handle = MediaInfoHandle::new(loaded.lib.clone());
        let _reset = Self::configure_handle(&handle, loaded, options);

        if let Some(size) = options.buffer_size {
            Self::feed_reader(&handle, reader, size, seek)?;
        } else {
            // Read the source only once. Native seek requests can then be
            // satisfied in memory, even when they refer to earlier offsets.
            let mut data = Vec::new();
            if let Some(seek) = seek {
                seek(reader, SeekFrom::Start(0))?;
            }
            reader.read_to_end(&mut data)?;
            let mut cursor = std::io::Cursor::new(data);
            Self::feed_reader(&handle, &mut cursor, NATIVE_CHUNK_SIZE, Some(Seek::seek))?;
        }

        handle.open_buffer_finalize();
        Ok(handle.inform())
    }

    fn feed_reader<R: Read + ?Sized>(
        handle: &MediaInfoHandle,
        reader: &mut R,
        size: usize,
        seek: Option<SeekFn<R>>,
    ) -> Result<()> {
        let file_size = if let Some(seek) = seek {
            let len = seek(reader, SeekFrom::End(0))?;
            seek(reader, SeekFrom::Start(0))?;
            len
        } else {
            // MediaInfo's sentinel for an input of unknown length.
            u64::MAX
        };
        handle.open_buffer_init(file_size, 0);
        let size = size.min(usize::try_from(file_size).unwrap_or(usize::MAX));
        let mut buffer = Vec::new();
        buffer.try_reserve_exact(size).map_err(|_| {
            MediaInfoError::invalid_input("Could not allocate the requested reader buffer")
        })?;
        buffer.resize(size, 0);

        'read: loop {
            let bytes_read = match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err.into()),
            };

            // Large single native calls can misidentify PCM in tagged WAV
            // and AIFF files as DTS. Keep native probes independent of I/O size.
            for chunk in buffer[..bytes_read].chunks(NATIVE_CHUNK_SIZE) {
                if handle.open_buffer_continue(chunk) & 0x08 != 0 {
                    break 'read;
                }
                // For sequential input MediaInfo handles skipping internally.
                let Some(seek) = seek else { continue };
                let offset = handle.open_buffer_continue_goto_get();
                if offset != u64::MAX {
                    let actual = seek(reader, SeekFrom::Start(offset))?;
                    handle.open_buffer_init(file_size, actual);
                    continue 'read;
                }
            }
        }
        Ok(())
    }

    fn parse_url_via_http(
        loaded: &LoadedLibrary<'_>,
        url: &str,
        options: &ParseOptions,
    ) -> Result<String> {
        let bytes = Self::fetch_http_bytes(url).map_err(|_| MediaInfoError::parse_error(url))?;
        let mut cursor = std::io::Cursor::new(bytes);
        Self::parse_reader_to_string_internal_unlocked(
            loaded,
            &mut cursor,
            options,
            Some(Seek::seek),
        )
    }

    fn fetch_http_bytes(url: &str) -> Result<Vec<u8>> {
        let (host, host_header, path, port) =
            Self::split_http_url(url).ok_or_else(|| MediaInfoError::parse_error(url))?;

        let mut stream = TcpStream::connect((host.as_str(), port))?;
        let request = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            path, host_header
        );
        stream.write_all(request.as_bytes())?;

        let mut response = Vec::new();
        stream.read_to_end(&mut response)?;

        let header_end = Self::find_http_header_end(&response)
            .ok_or_else(|| MediaInfoError::parse_error(url))?;
        let status_line = response
            .get(..header_end)
            .and_then(|header| header.split(|b| *b == b'\n').next())
            .and_then(|line| line.strip_suffix(b"\r"))
            .ok_or_else(|| MediaInfoError::parse_error(url))?;
        let status_str =
            std::str::from_utf8(status_line).map_err(|_| MediaInfoError::parse_error(url))?;
        let status_code = status_str
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse::<u16>().ok())
            .ok_or_else(|| MediaInfoError::parse_error(url))?;
        if status_code != 200 && status_code != 206 {
            return Err(MediaInfoError::parse_error(url));
        }

        Ok(response[(header_end + 4)..].to_vec())
    }

    fn split_http_url(url: &str) -> Option<(String, String, String, u16)> {
        let without_scheme = url.strip_prefix("http://")?;
        let mut parts = without_scheme.splitn(2, '/');
        let host_port = parts.next().unwrap_or("");
        if host_port.is_empty() {
            return None;
        }

        let path = format!("/{}", parts.next().unwrap_or(""));
        let mut host = host_port;
        let mut port = 80u16;
        if let Some((left, right)) = host_port.rsplit_once(':')
            && right.chars().all(|c| c.is_ascii_digit())
        {
            host = left;
            port = right.parse().ok()?;
        }

        let host_header = if host_port.contains(':') {
            host_port
        } else {
            host
        };

        Some((host.to_string(), host_header.to_string(), path, port))
    }

    fn find_http_header_end(response: &[u8]) -> Option<usize> {
        response.windows(4).position(|window| window == b"\r\n\r\n")
    }

    /// Returns every parsed track in source order.
    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    /// Returns a mutable reference to the track list, so callers can
    /// reorder, filter, or otherwise mutate the parsed tracks in place.
    pub fn tracks_mut(&mut self) -> &mut Vec<Track> {
        &mut self.tracks
    }

    /// Consumes the [`MediaInfo`] and yields its owned track list.
    pub fn into_tracks(self) -> Vec<Track> {
        self.tracks
    }

    /// Returns the parsed tracks whose `track_type` is exactly `"General"`.
    ///
    /// Track type matching is byte-exact and case-sensitive: a track with
    /// type `"GENERAL"` would not be returned here.
    pub fn general_tracks(&self) -> Vec<&Track> {
        self.tracks
            .iter()
            .filter(|t| t.track_type() == "General")
            .collect()
    }

    /// Returns the parsed tracks whose `track_type` is exactly `"Video"`.
    pub fn video_tracks(&self) -> Vec<&Track> {
        self.tracks
            .iter()
            .filter(|t| t.track_type() == "Video")
            .collect()
    }

    /// Returns the parsed tracks whose `track_type` is exactly `"Audio"`.
    pub fn audio_tracks(&self) -> Vec<&Track> {
        self.tracks
            .iter()
            .filter(|t| t.track_type() == "Audio")
            .collect()
    }

    /// Returns the parsed tracks whose `track_type` is exactly `"Text"`.
    pub fn text_tracks(&self) -> Vec<&Track> {
        self.tracks
            .iter()
            .filter(|t| t.track_type() == "Text")
            .collect()
    }

    /// Returns the parsed tracks whose `track_type` is exactly `"Other"`.
    pub fn other_tracks(&self) -> Vec<&Track> {
        self.tracks
            .iter()
            .filter(|t| t.track_type() == "Other")
            .collect()
    }

    /// Returns the parsed tracks whose `track_type` is exactly `"Image"`.
    pub fn image_tracks(&self) -> Vec<&Track> {
        self.tracks
            .iter()
            .filter(|t| t.track_type() == "Image")
            .collect()
    }

    /// Returns the parsed tracks whose `track_type` is exactly `"Menu"`.
    pub fn menu_tracks(&self) -> Vec<&Track> {
        self.tracks
            .iter()
            .filter(|t| t.track_type() == "Menu")
            .collect()
    }

    /// Renders the [`MediaInfo`] as a flat JSON object.
    ///
    /// The returned [`serde_json::Map`] contains a single `tracks` key
    /// whose value is an ordered array of per-track dictionaries built
    /// by [`Track::to_data`]. Insertion order is preserved at both
    /// levels — the array follows source order, and each track map
    /// follows attribute encounter order.
    pub fn to_data(&self) -> serde_json::Map<String, serde_json::Value> {
        let tracks_data: Vec<serde_json::Value> = self
            .tracks
            .iter()
            .map(|t| serde_json::Value::Object(t.to_data()))
            .collect();

        let mut data = serde_json::Map::new();
        data.insert("tracks".to_string(), serde_json::Value::Array(tracks_data));
        data
    }

    /// Serializes [`MediaInfo::to_data`] to a JSON string.
    ///
    /// Keys are emitted in the same order they appear in the underlying
    /// maps, which is the order of attributes encountered during parse.
    ///
    /// # Errors
    ///
    /// Returns [`MediaInfoError::InvalidInput`] when `serde_json` cannot
    /// serialize the value (in practice this never happens because the
    /// values produced by [`MediaInfo::to_data`] are always
    /// JSON-representable).
    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string(&self.to_data())
            .map_err(|e| MediaInfoError::invalid_input(e.to_string()))
    }

    fn default_library_search_dir() -> Option<PathBuf> {
        // Highest precedence: an explicit runtime override.
        if let Ok(dir) = std::env::var("RS_MEDIAINFO_LIBRARY_DIR")
            && !dir.trim().is_empty()
        {
            return Some(PathBuf::from(dir));
        }

        // A distributed executable may no longer have its Cargo build tree.
        // Only prefer the staging directory while it contains the library.
        if let Some(dir) = option_env!("RS_MEDIAINFO_BUNDLED_DIR")
            && platform::get_library_names()
                .iter()
                .any(|name| Path::new(dir).join(name).is_file())
        {
            return Some(PathBuf::from(dir));
        }

        // Then: the directory containing the running executable, which
        // is the conventional place to ship a bundled library next to
        // the binary.
        if let Ok(exe) = std::env::current_exe()
            && let Some(parent) = exe.parent()
        {
            return Some(parent.to_path_buf());
        }

        // Last resort: the current working directory.
        std::env::current_dir().ok()
    }

    fn extract_version_number(version_str: &str) -> Result<String> {
        // The library reports the version as a leading prefix followed
        // by free-form text, e.g. `"MediaInfoLib - v20.09"` or
        // `"MediaInfoLib - v20.09 (build 123)"`. Both lowercase and
        // historical capital-V variants are accepted.
        let version_part = version_str
            .strip_prefix("MediaInfoLib - v")
            .or_else(|| version_str.strip_prefix("MediaInfoLib - V"))
            .ok_or(MediaInfoError::VersionDetectionFailed)?;

        let version_num = version_part
            .split_whitespace()
            .next()
            .ok_or(MediaInfoError::VersionDetectionFailed)?;

        Ok(version_num.to_string())
    }

    #[must_use]
    fn configure_handle<'a>(
        handle: &'a MediaInfoHandle,
        loaded: &LoadedLibrary<'_>,
        options: &ParseOptions,
    ) -> Option<ResetOptionsOnDrop<'a>> {
        let version = &loaded.version;
        let reset = (options.mediainfo_options.is_some() && version.supports_reset())
            .then(|| ResetOptionsOnDrop(handle));
        // The Cover_Data option only exists on library 18.3 and newer;
        // older builds always emit cover data unconditionally.
        if version.supports_cover_data() {
            handle.option("Cover_Data", if options.cover_data { "base64" } else { "" });
        }

        handle.option("ParseSpeed", &options.parse_speed.to_string());
        handle.option("Complete", if options.full { "1" } else { "" });
        handle.option(
            "LegacyStreamDisplay",
            if options.legacy_stream_display {
                "1"
            } else {
                ""
            },
        );

        if let Some(ref custom_options) = options.mediainfo_options {
            // On builds without a working Reset option there is no way
            // to undo whatever the caller's custom options changed, so
            // we surface a warning through the logger to make the
            // limitation visible to applications that watch logs.
            if !version.supports_reset() {
                let message = format!(
                    "This version of MediaInfo (v{}) does not support resetting all options to their default values, passing it custom options is not recommended and may result in unpredictable behavior, see https://github.com/MediaArea/MediaInfoLib/issues/1128",
                    loaded.version_number
                );
                Self::emit_warning(&message);
            }

            for (key, value) in custom_options {
                handle.option(key, value);
            }
        }

        Self::configure_output_options(handle, version, options);
        reset
    }

    fn configure_output_options(
        handle: &MediaInfoHandle,
        version: &LibVersion,
        options: &ParseOptions,
    ) {
        handle.option("CharSet", "UTF-8");

        // The library has both an `Output` option and an `Inform`
        // option, and the two interact in surprising ways. Clearing
        // `Output` first guarantees that whatever we set on `Inform`
        // is the value that takes effect.
        handle.option("Output", "");

        let inform_value = if let Some(output) = options.output.as_deref() {
            Self::normalize_output_option(output)
        } else {
            version.xml_option_name()
        };
        handle.option("Inform", inform_value);
    }

    fn normalize_output_option(value: &str) -> &str {
        // The friendly `"text"` alias maps to the empty string, which
        // is the value the library actually expects for plain text
        // output.
        if value.eq_ignore_ascii_case("text") {
            ""
        } else {
            value
        }
    }

    fn emit_warning(message: &str) {
        warn!("{}", message);
    }
}

/// Reusable parse context that loads the MediaInfo shared library once
/// and reuses it across many parse calls.
///
/// A context resolves the library path, loads the library, binds symbols
/// and probes the version once. Each parse creates a fresh handle. The
/// free parse functions also cache a default context when no library
/// override is supplied.
///
/// A context is `Send + Sync` and `Clone` (the clone is cheap — the
/// underlying library is shared via [`Arc`]). One context per process is
/// the expected usage pattern; wrap it in an [`Arc`] and share it across
/// a worker pool. Parse calls are still serialized internally by the
/// global parse lock so the underlying library's process-wide option
/// store stays deterministic even under heavy concurrency.
///
/// # Example
///
/// ```no_run
/// use rsmediainfo::MediaInfoContext;
///
/// let ctx = MediaInfoContext::new()?;
/// for path in &["a.mp4", "b.mkv", "c.mov"] {
///     let info = ctx.parse_media_info_path(path)?;
///     println!("{}: {} tracks", path, info.tracks().len());
/// }
/// # Ok::<(), rsmediainfo::MediaInfoError>(())
/// ```
#[derive(Clone)]
pub struct MediaInfoContext {
    lib: Arc<MediaInfoLib>,
    version_number: String,
    version: LibVersion,
    library_file: Option<PathBuf>,
}

impl MediaInfoContext {
    /// Constructs a new context using the default library search order.
    ///
    /// `RS_MEDIAINFO_LIBRARY_DIR` overrides the default search directory.
    /// Otherwise the resolver uses the staged library if it still exists,
    /// then checks beside the executable. It uses the working directory
    /// only if the executable directory cannot be determined. If there is
    /// no library in the selected directory, the system loader searches
    /// its standard paths.
    ///
    /// # Errors
    ///
    /// Returns [`MediaInfoError::LibraryNotFound`] when no candidate
    /// path can be opened, or [`MediaInfoError::VersionDetectionFailed`]
    /// when the loaded library reports a version string the crate
    /// cannot interpret.
    pub fn new() -> Result<Self> {
        Self::build(None, None)
    }

    /// Constructs a new context that loads the library from an explicit
    /// path, bypassing the default search order entirely.
    ///
    /// # Errors
    ///
    /// Same as [`MediaInfoContext::new`].
    pub fn with_library_file<P: Into<PathBuf>>(path: P) -> Result<Self> {
        let path = path.into();
        Self::build(Some(path.as_path()), None)
    }

    /// Constructs a new context that searches a caller-supplied
    /// directory for a bundled copy of the library before falling back
    /// to the platform library search path.
    ///
    /// # Errors
    ///
    /// Same as [`MediaInfoContext::new`].
    pub fn with_library_search_dir<P: Into<PathBuf>>(dir: P) -> Result<Self> {
        let dir = dir.into();
        Self::build(None, Some(dir.as_path()))
    }

    fn build(library_file: Option<&Path>, library_search_dir: Option<&Path>) -> Result<Self> {
        let (lib, version_number, version) = load_library_full(library_file, library_search_dir)?;
        Ok(Self {
            lib,
            version_number,
            version,
            library_file: library_file.map(PathBuf::from),
        })
    }

    /// Returns the parsed [`LibVersion`] of the loaded library.
    pub fn library_version(&self) -> LibVersion {
        self.version
    }

    /// Returns the version number without the `MediaInfoLib - v` prefix,
    /// for example `"26.12"`.
    pub fn library_version_string(&self) -> &str {
        &self.version_number
    }

    /// Returns the path passed to [`Self::with_library_file`]. Returns
    /// `None` for both default and directory-based searches. Use
    /// [`Self::library_path`] to inspect the successful loader argument.
    pub fn library_file(&self) -> Option<&Path> {
        self.library_file.as_deref()
    }

    /// Returns the path or filename used to load this context's library,
    /// including when it was auto-detected. System library lookups can
    /// return a bare filename. This does not repeat the search.
    pub fn library_path(&self) -> &Path {
        &self.lib.path
    }

    /// Returns `true` because a context can only be constructed once
    /// the library has successfully loaded.
    pub fn can_parse(&self) -> bool {
        true
    }

    fn loaded(&self) -> LoadedLibrary<'_> {
        LoadedLibrary {
            lib: &self.lib,
            version: self.version,
            version_number: &self.version_number,
        }
    }

    /// Parses any supported source (path, URL, or reader) using the
    /// default [`ParseOptions`].
    ///
    /// See [`MediaInfo::parse`] for the full behavior; this is the
    /// context-bound equivalent.
    pub fn parse<'a, S>(&self, source: S) -> Result<ParseOutput>
    where
        S: MediaInfoSource<'a>,
    {
        self.parse_with_options(source, &ParseOptions::default())
    }

    /// Parses any supported source with caller-supplied
    /// [`ParseOptions`]. See [`MediaInfo::parse_with_options`] for the
    /// full behavior.
    pub fn parse_with_options<'a, S>(
        &self,
        source: S,
        options: &ParseOptions,
    ) -> Result<ParseOutput>
    where
        S: MediaInfoSource<'a>,
    {
        self.check_library_overrides(options)?;
        let input = source.into_input();
        self.parse_input_with_options(input, options)
    }

    /// Parses any supported source and returns the result as a
    /// structured [`MediaInfo`] directly.
    pub fn parse_media_info<'a, S>(&self, source: S) -> Result<MediaInfo>
    where
        S: MediaInfoSource<'a>,
    {
        self.parse_media_info_with_options(source, &ParseOptions::default())
    }

    /// Parses any supported source with caller-supplied
    /// [`ParseOptions`] and returns the result as a structured
    /// [`MediaInfo`] directly.
    pub fn parse_media_info_with_options<'a, S>(
        &self,
        source: S,
        options: &ParseOptions,
    ) -> Result<MediaInfo>
    where
        S: MediaInfoSource<'a>,
    {
        if options.output.is_some() {
            return Err(MediaInfoError::invalid_input(
                "output is only supported by parse or parse_with_options",
            ));
        }

        match self.parse_with_options(source, options)? {
            ParseOutput::MediaInfo(mi) => Ok(mi),
            ParseOutput::Output(_) => Err(MediaInfoError::invalid_input(
                "output is only supported by parse or parse_with_options",
            )),
        }
    }

    /// Path-typed convenience wrapper around [`MediaInfoContext::parse`].
    pub fn parse_path<P: AsRef<Path>>(&self, path: P) -> Result<ParseOutput> {
        self.parse(path.as_ref())
    }

    /// Path-typed convenience wrapper around
    /// [`MediaInfoContext::parse_with_options`].
    pub fn parse_path_with_options<P: AsRef<Path>>(
        &self,
        path: P,
        options: &ParseOptions,
    ) -> Result<ParseOutput> {
        self.parse_with_options(path.as_ref(), options)
    }

    /// Path-typed convenience wrapper around
    /// [`MediaInfoContext::parse_media_info`].
    pub fn parse_media_info_path<P: AsRef<Path>>(&self, path: P) -> Result<MediaInfo> {
        self.parse_media_info(path.as_ref())
    }

    /// Path-typed convenience wrapper around
    /// [`MediaInfoContext::parse_media_info_with_options`].
    pub fn parse_media_info_path_with_options<P: AsRef<Path>>(
        &self,
        path: P,
        options: &ParseOptions,
    ) -> Result<MediaInfo> {
        self.parse_media_info_with_options(path.as_ref(), options)
    }

    /// Parses any `Read + Seek` source using the default [`ParseOptions`].
    pub fn parse_from_reader<R: ReadSeek + ?Sized>(&self, reader: &mut R) -> Result<ParseOutput> {
        self.parse_from_reader_with_options(reader, &ParseOptions::default())
    }

    /// Parses any `Read + Seek` source with caller-supplied
    /// [`ParseOptions`].
    pub fn parse_from_reader_with_options<R: ReadSeek + ?Sized>(
        &self,
        mut reader: &mut R,
        options: &ParseOptions,
    ) -> Result<ParseOutput> {
        self.parse_input_with_options(MediaInfoInput::Reader(&mut reader), options)
    }

    /// Parses a pipe or other sequential source using this context.
    /// See [`MediaInfo::parse_from_stream`] for the limitations of sequential input.
    pub fn parse_from_stream<R: Read + ?Sized>(&self, stream: &mut R) -> Result<ParseOutput> {
        self.parse_from_stream_with_options(stream, &ParseOptions::default())
    }

    /// Context equivalent of [`MediaInfo::parse_from_stream_with_options`].
    pub fn parse_from_stream_with_options<R: Read + ?Sized>(
        &self,
        stream: &mut R,
        options: &ParseOptions,
    ) -> Result<ParseOutput> {
        self.check_library_overrides(options)?;
        let output = {
            let _parse_guard = parse_lock();
            MediaInfo::parse_reader_to_string_internal_unlocked(
                &self.loaded(),
                stream,
                options,
                None,
            )?
        };
        MediaInfo::parse_output(output, options)
    }

    /// Parses a path and returns the raw text output produced by the
    /// underlying library.
    pub fn parse_to_string<P: AsRef<Path>>(&self, path: P, output_format: &str) -> Result<String> {
        let options = ParseOptions::new().output(output_format.to_string());
        self.parse_to_string_with_options(path, &options)
    }

    /// Parses a path with caller-supplied [`ParseOptions`] and returns
    /// the raw text output produced by the underlying library.
    pub fn parse_to_string_with_options<P: AsRef<Path>>(
        &self,
        path: P,
        options: &ParseOptions,
    ) -> Result<String> {
        self.check_library_overrides(options)?;
        let _parse_guard = parse_lock();
        let loaded = self.loaded();
        MediaInfo::parse_to_string_internal_unlocked(&loaded, path.as_ref(), options)
    }

    /// Parses a reader and returns the raw text output produced by the
    /// underlying library.
    pub fn parse_reader_to_string<R: ReadSeek + ?Sized>(
        &self,
        reader: &mut R,
        output_format: &str,
    ) -> Result<String> {
        let options = ParseOptions::new().output(output_format.to_string());
        self.parse_reader_to_string_with_options(reader, &options)
    }

    /// Parses a reader with caller-supplied [`ParseOptions`] and
    /// returns the raw text output produced by the underlying library.
    pub fn parse_reader_to_string_with_options<R: ReadSeek + ?Sized>(
        &self,
        reader: &mut R,
        options: &ParseOptions,
    ) -> Result<String> {
        self.check_library_overrides(options)?;
        let _parse_guard = parse_lock();
        let loaded = self.loaded();
        MediaInfo::parse_reader_to_string_internal_unlocked(
            &loaded,
            reader,
            options,
            Some(Seek::seek),
        )
    }

    /// Parses a pre-built [`MediaInfoInput`] using the default
    /// [`ParseOptions`].
    pub fn parse_input(&self, input: MediaInfoInput<'_>) -> Result<ParseOutput> {
        self.parse_input_with_options(input, &ParseOptions::default())
    }

    /// Parses a pre-built [`MediaInfoInput`] with caller-supplied
    /// [`ParseOptions`].
    pub fn parse_input_with_options(
        &self,
        input: MediaInfoInput<'_>,
        options: &ParseOptions,
    ) -> Result<ParseOutput> {
        self.check_library_overrides(options)?;
        let output = self.parse_input_to_string_with_options(input, options)?;
        MediaInfo::parse_output(output, options)
    }

    fn parse_input_to_string_with_options(
        &self,
        input: MediaInfoInput<'_>,
        options: &ParseOptions,
    ) -> Result<String> {
        let _parse_guard = parse_lock();
        let loaded = self.loaded();
        match input {
            MediaInfoInput::Path(path) => {
                MediaInfo::parse_to_string_internal_unlocked(&loaded, path, options)
            }
            MediaInfoInput::Url(url) => {
                MediaInfo::parse_to_string_from_url_unlocked(&loaded, url, options)
            }
            MediaInfoInput::Reader(reader) => MediaInfo::parse_reader_to_string_internal_unlocked(
                &loaded,
                reader,
                options,
                Some(Seek::seek),
            ),
        }
    }

    /// Rejects parse calls that would require a different shared
    /// library than the one the context already loaded.
    ///
    /// The match is path-literal and does not canonicalise (the two
    /// sides may differ by symlink resolution or relative-vs-absolute
    /// spelling). Callers that need a different library should build a
    /// separate context rather than trying to override through
    /// [`ParseOptions`].
    fn check_library_overrides(&self, options: &ParseOptions) -> Result<()> {
        if let Some(requested) = options.library_file.as_deref()
            && self.library_file.as_deref() != Some(requested)
        {
            return Err(MediaInfoError::library_mismatch(
                self.library_file.clone().unwrap_or_default(),
                requested,
            ));
        }

        if let Some(requested_dir) = options.library_search_dir.as_deref() {
            return Err(MediaInfoError::library_mismatch(
                self.library_file.clone().unwrap_or_default(),
                requested_dir,
            ));
        }

        Ok(())
    }
}

impl std::str::FromStr for MediaInfo {
    type Err = MediaInfoError;

    /// Parses a pre-generated XML string by delegating to
    /// [`MediaInfo::from_xml`].
    fn from_str(s: &str) -> Result<Self> {
        MediaInfo::from_xml(s)
    }
}

impl TryFrom<&str> for MediaInfo {
    type Error = MediaInfoError;

    /// Parses a pre-generated XML string by delegating to
    /// [`MediaInfo::from_xml`].
    fn try_from(value: &str) -> Result<Self> {
        MediaInfo::from_xml(value)
    }
}

impl std::fmt::Display for MediaInfo {
    /// Renders the value in a stable, debuggable single-line form:
    /// `<MediaInfo N tracks>`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<MediaInfo {} tracks>", self.tracks.len())
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests for items that intentionally remain private to this module.
    //!
    //! Tests that exercise the public API live alongside the rest of the
    //! integration suite under `tests/`.

    use super::*;

    #[test]
    fn test_default_library_search_dir_env_override() {
        let key = "RS_MEDIAINFO_LIBRARY_DIR";
        let original = std::env::var(key).ok();

        unsafe {
            std::env::set_var(key, "/tmp/rsmediainfo-test");
        }
        let resolved = MediaInfo::default_library_search_dir();
        assert_eq!(resolved, Some(PathBuf::from("/tmp/rsmediainfo-test")));

        unsafe {
            if let Some(value) = original {
                std::env::set_var(key, value);
            } else {
                std::env::remove_var(key);
            }
        }
    }

    #[test]
    fn test_normalize_output_option_text_alias() {
        assert_eq!(MediaInfo::normalize_output_option("text"), "");
        assert_eq!(MediaInfo::normalize_output_option("TEXT"), "");
        assert_eq!(MediaInfo::normalize_output_option("JSON"), "JSON");
    }
}

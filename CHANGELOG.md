# 0.3.0 (December 23, 2026)

### Added
- `MediaInfo` and `MediaInfoContext` now accept pipes, standard input and
  other non-seekable readers through `parse_from_stream` and
  `parse_from_stream_with_options`. Formats that require seeking may return
  less metadata. For finite streams, `buffer_size(None)` reads the remaining
  input into memory so MediaInfo can seek.
- `MediaInfo::library_path` and `MediaInfoContext::library_path` report the
  path or filename used to load the shared library.
- `Track::get_u128` and `AttributeValue::as_u128` read large identifiers such
  as Matroska segment UIDs without losing precision. Values above `i64::MAX`
  remain strings in JSON.
- XML parsing now supports MediaInfo XML 2.0 `<media>` elements, namespace
  prefixes and nested `<extra>` fields alongside the older `<File>` format.
  Tracks retain the `typeorder` attribute when present.
- Bundled downloads now support Windows ARM64.

### Changed
- Upgraded bundled MediaInfo from 25.10 to 26.12.
- Disabling the default `bundled` feature now skips compilation of the
  download and archive dependencies. Native parsing still requires a shared
  library at runtime.
- The reader example accepts `-` for standard input. The batch example
  supports `--json` for JSON Lines output and reports failures via its exit code.

### Fixed
- Bundled downloads explicitly use Rustls to avoid depending on Schannel
  on Windows. Documentation builds on docs.rs skip native downloads.
- Reader parsing retries interrupted reads, handles seek requests and
  rejects zero or oversized buffers with `InvalidInput`.
- XML parsing preserves escaped text, CDATA and multiline values, and
  rejects truncated documents. A `Track_Type` field is stored in
  `other_track_type` so it cannot overwrite the track kind.
- Explicit `Complete` and `LegacyStreamDisplay` options take precedence over
  the corresponding builder settings. Custom options are reset after failed
  parses as well as successful ones when the native library supports reset.

### Security
- Updated `quick-xml` from 0.31 to 0.43 to address
  [RUSTSEC-2026-0194](https://rustsec.org/advisories/RUSTSEC-2026-0194.html)
  and [RUSTSEC-2026-0195](https://rustsec.org/advisories/RUSTSEC-2026-0195.html).
- Updated the `zip` build dependency from 2 to 9 and enabled only Deflate
  support. Thanks to Sammy Spets for [#2](https://github.com/bakgio/rsmediainfo/pull/2).

### Upgrading from 0.2.0
- MediaInfo 26.12 can report different format names, track counts and
  dimensions. Check code that matches `MPEG-4` literally or swaps width
  and height based on rotation.
- If you use `?` or `.into()` to convert `quick_xml::Error` or
  `quick_xml::events::attributes::AttrError` to `MediaInfoError`, update
  your direct `quick-xml` dependency to 0.43.
- The minimum supported Rust version remains 1.88. If Cargo selects a
  `zip` release requiring a newer compiler, use Cargo resolver 3 with
  `rust-version = "1.88"` or lock `zip` to 9.7.3.

# 0.2.0 (April 11, 2026)

### Added
- `MediaInfoContext` — reusable parse context that loads the MediaInfo shared
  library once and reuses it across every parse call. Wrap it in `Arc` and
  share it across a worker pool for batch workloads; parse calls are still
  serialized internally to keep the library's global option store
  deterministic.
- `MediaInfo::reset_default_context()` — rare-path escape hatch that drops
  the cached process-wide default context so the next free-function parse
  rebuilds it from scratch. Useful when recovering from a load failure or
  picking up a newly installed library mid-process.
- `MediaInfoError::LibraryMismatch` — returned when a context parse call is
  given a `library_file` or `library_search_dir` override that would require
  a different shared library than the one the context already loaded.

### Changed
- Free `MediaInfo::parse*` functions now route through a lazily initialized
  process-wide default context when no `library_file`/`library_search_dir`
  override is set. Callers that pin an explicit library path still go
  through the per-call load path, preserving v0.1.0 behavior verbatim.
- The library stays mapped into the process after the first successful
  parse (instead of being dlclosed at the end of every call). This matches
  the behavior other language wrappers rely on and is the whole reason the
  reuse path is faster.

# 0.1.0 (April 11, 2026)

- Initial crate release

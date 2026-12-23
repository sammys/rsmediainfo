//! Print MediaInfo's native output. The default format is JSON.
//!
//! `MediaInfo::parse_to_string` returns the library's output directly.
//! Other accepted output values include `""` (or `"text"`) for the default
//! human-readable text report, `"XML"` / `"OLDXML"` for XML, and
//! `%`-delimited templates such as `"General;%FileSize%"`.
//!
//! Run with:
//!
//! ```text
//! cargo run --example parse_raw_output -- tests/data/sample.mp4
//! cargo run --example parse_raw_output -- tests/data/sample.mp4 XML
//! cargo run --example parse_raw_output -- tests/data/sample.mp4 "General;%FileSize%"
//! ```

use rsmediainfo::MediaInfo;
use std::env;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let path = args
        .next()
        .ok_or("usage: parse_raw_output <media_path> [format]")?;
    let format = args.next().unwrap_or_else(|| "JSON".into());
    let format = format.to_str().ok_or("expected a UTF-8 output format")?;
    print!("{}", MediaInfo::parse_to_string(path, format)?);

    Ok(())
}

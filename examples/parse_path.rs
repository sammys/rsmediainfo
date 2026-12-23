//! Print all tracks and their metadata as JSON for a local file.
//!
//! Run with:
//!
//! ```text
//! cargo run --example parse_path -- tests/data/sample.mp4
//! ```

use rsmediainfo::MediaInfo;
use std::env;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let path = args.next().ok_or("usage: parse_path <media_path>")?;

    let mi = MediaInfo::parse_media_info_path(path)?;

    println!("{}", serde_json::to_string_pretty(&mi.to_data())?);

    Ok(())
}

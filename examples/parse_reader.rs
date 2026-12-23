//! Parse a file handle or standard input and print all tracks as JSON.
//!
//! Use this approach when you have a `Read + Seek` source you want to feed
//! the parser directly, instead of letting it open a path on your behalf.
//! Wrapping the file in `BufReader` keeps the buffer-protocol read loop
//! efficient on slow I/O.
//!
//! Run with:
//!
//! ```text
//! cargo run --example parse_reader -- tests/data/sample.mp4
//! cargo run --example parse_reader -- -
//! ```

use rsmediainfo::MediaInfo;
use std::env;
use std::fs::File;
use std::io::{self, BufReader};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let path = args.next().ok_or("usage: parse_reader <media_path|->")?;

    let mi = if path == "-" {
        MediaInfo::parse_from_stream(&mut io::stdin().lock())?
            .into_media_info()
            .ok_or("expected structured metadata")?
    } else {
        let file = File::open(&path)?;
        MediaInfo::parse_media_info(&mut BufReader::new(file))?
    };

    println!("{}", serde_json::to_string_pretty(&mi.to_data())?);

    Ok(())
}

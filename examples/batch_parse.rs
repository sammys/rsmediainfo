//! Example that builds a [`MediaInfoContext`] once and parses every
//! media file listed on the command line through the same context.
//!
//! This is the recommended shape for batch workloads — asset scanners,
//! import pipelines, directory walks — because the MediaInfo shared
//! library is loaded exactly once instead of on every call.
//!
//! Run with:
//!
//! ```text
//! cargo run --example batch_parse -- tests/data/sample.mp4 tests/data/sample.mkv
//! cargo run --example batch_parse -- --json tests/data/sample.mp4 tests/data/sample.mkv
//! ```

use rsmediainfo::MediaInfoContext;
use std::env;
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut paths = env::args_os().skip(1).peekable();
    let json = paths.next_if(|arg| arg == "--json").is_some();
    if paths.peek().is_none() {
        eprintln!("usage: batch_parse [--json] <media_path> [<media_path> ...]");
        std::process::exit(2);
    }

    // One library load for the whole run — every subsequent parse
    // reuses the same loaded copy.
    let ctx = MediaInfoContext::new()?;
    eprintln!(
        "MediaInfo {} ({})",
        ctx.library_version_string(),
        ctx.library_path().display()
    );

    let mut failed = false;
    for path in paths.map(PathBuf::from) {
        match ctx.parse_media_info_path(&path) {
            Ok(info) if json => println!("{}", info.to_json()?),
            Ok(info) => {
                println!("{}: {} tracks", path.display(), info.tracks().len());
                for track in info.tracks() {
                    println!("  - {}", track.track_type());
                }
            }
            Err(err) => {
                failed = true;
                eprintln!("{}: {}", path.display(), err);
            }
        }
    }

    if failed {
        return Err("one or more files could not be parsed".into());
    }
    Ok(())
}

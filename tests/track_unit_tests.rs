//! Public-API unit tests for the `Track` type.
//!
//! These tests exercise construction, attribute access, equality, display
//! formatting, and serde round-trips of `Track` through its public surface
//! only. They do not depend on the underlying media library and run as part
//! of the standard `cargo test` invocation.

use rsmediainfo::{AttributeValue, MediaInfo, MediaInfoError, Track, TrackId};

#[test]
fn wide_integer_access_is_exact_and_checked() {
    let mut track = Track::new("General".into());
    track.set_string("unique_id".into(), u128::MAX.to_string());
    assert_eq!(track.get_u128("unique_id"), Some(u128::MAX));
    assert_eq!(track.get_int("unique_id"), None);
    assert_eq!(track.to_data()["unique_id"], u128::MAX.to_string());
    track.set_int("size".into(), 42);
    assert_eq!(track.get_u128("size"), Some(42));
    track.set_int("size".into(), -1);
    assert_eq!(track.get_u128("size"), None);
    for text in ["-1", "3.5", "", "340282366920938463463374607431768211456"] {
        track.set_string("size".into(), text.into());
        assert_eq!(track.get_u128("size"), None);
    }
    assert_eq!(track.get_u128("missing"), None);
}

#[test]
fn test_track_creation() {
    let track = Track::new("General".to_string());
    assert_eq!(track.track_type(), "General");
    assert!(track.track_id().is_none());
}

#[test]
fn test_track_set_and_get_string() {
    let mut track = Track::new("Video".to_string());
    track.set_string("format".to_string(), "AVC".to_string());

    assert_eq!(track.get_string("format"), Some("AVC"));
    assert!(track.get_string("nonexistent").is_none());
}

#[test]
fn test_track_set_and_get_int() {
    let mut track = Track::new("Audio".to_string());
    track.set_int("duration".to_string(), 3000);

    assert_eq!(track.get_int("duration"), Some(3000));
    assert!(track.get_int("nonexistent").is_none());
}

#[test]
fn test_track_set_and_get_list() {
    let mut track = Track::new("General".to_string());
    let other_duration = vec!["3 s 0 ms".to_string(), "00:00:03.000".to_string()];
    track.set_list("other_duration".to_string(), other_duration.clone());

    assert_eq!(track.get_list("other_duration"), Some(&other_duration));
    assert!(track.get_list("nonexistent").is_none());
}

#[test]
fn test_track_display() {
    let mut track = Track::new("General".to_string());
    assert_eq!(
        format!("{}", track),
        "<Track track_id='None', track_type='General'>"
    );

    track.set_string("track_id".to_string(), "1".to_string());
    assert_eq!(
        format!("{}", track),
        "<Track track_id='1', track_type='General'>"
    );
}

#[test]
fn test_track_id_int_access() {
    let mut track = Track::new("Video".to_string());
    track.set_int("track_id".to_string(), 7);

    assert_eq!(track.track_id_int(), Some(7));
    assert!(track.track_id().is_none());
    assert!(track.track_id_value().is_some());
}

#[test]
fn test_track_id_any_string() {
    let mut track = Track::new("General".to_string());
    track.set_string("track_id".to_string(), "12".to_string());

    assert_eq!(track.track_id_any(), Some(TrackId::String("12")));
}

#[test]
fn test_track_id_any_int() {
    let mut track = Track::new("Audio".to_string());
    track.set_int("track_id".to_string(), 99);

    assert_eq!(track.track_id_any(), Some(TrackId::Int(99)));
}

#[test]
fn test_track_id_any_string_via_setter() {
    // Setting the track_id through the canonical attribute setter must be
    // visible through both the typed accessor and the raw any-type one.
    let mut track = Track::new("General".to_string());
    track.set_string("track_id".to_string(), "fallback".to_string());

    assert_eq!(track.track_id_any(), Some(TrackId::String("fallback")));
    assert_eq!(track.track_id(), Some("fallback"));
}

#[test]
fn test_track_equality() {
    let mut track1 = Track::new("Video".to_string());
    track1.set_string("format".to_string(), "AVC".to_string());

    let mut track2 = Track::new("Video".to_string());
    track2.set_string("format".to_string(), "AVC".to_string());

    assert_eq!(track1, track2);

    track2.set_string("format".to_string(), "HEVC".to_string());
    assert_ne!(track1, track2);
}

#[test]
fn test_track_clone_and_serde_roundtrip_with_int_id() {
    // Tracks whose identifier was promoted to an integer must keep that
    // integer representation across both clone and serde round-trips so
    // downstream consumers never see a silent string coercion.
    let mut original = Track::new("Video".to_string());
    original.set_int("track_id".to_string(), 7);
    original.set_string("format".to_string(), "AVC".to_string());

    let cloned = original.clone();
    assert_eq!(original, cloned);
    assert_eq!(cloned.track_id_int(), Some(7));
    assert!(cloned.track_id().is_none());

    let json = serde_json::to_string(&original).expect("serialize track");
    let restored: Track = serde_json::from_str(&json).expect("deserialize track");
    assert_eq!(original, restored);
    assert_eq!(restored.track_id_int(), Some(7));
    assert!(restored.track_id().is_none());
    assert_eq!(restored.get_string("format"), Some("AVC"));
}

#[test]
fn test_track_serde_roundtrip_with_string_id_and_other_list() {
    // Cover the common shape: a string track id alongside a primary value
    // and an `other_*` list of alternative formats.
    let mut original = Track::new("General".to_string());
    original.set_string("track_id".to_string(), "1".to_string());
    original.set_int("duration".to_string(), 3000);
    original.set_list(
        "other_duration".to_string(),
        vec!["3 s 0 ms".to_string(), "00:00:03.000".to_string()],
    );

    let json = serde_json::to_string(&original).expect("serialize track");
    let restored: Track = serde_json::from_str(&json).expect("deserialize track");

    assert_eq!(original, restored);
    assert_eq!(restored.track_type(), "General");
    assert_eq!(restored.track_id(), Some("1"));
    assert_eq!(restored.get_int("duration"), Some(3000));
    assert_eq!(
        restored.get_list("other_duration"),
        Some(&vec!["3 s 0 ms".to_string(), "00:00:03.000".to_string()])
    );
}

#[test]
fn test_track_to_data() {
    let mut track = Track::new("General".to_string());
    track.set_string("track_id".to_string(), "1".to_string());
    track.set_string("format".to_string(), "Matroska".to_string());
    track.set_int("duration".to_string(), 3000);

    let data = track.to_data();
    assert_eq!(data.get("track_type").unwrap(), "General");
    assert_eq!(data.get("track_id").unwrap(), "1");
    assert_eq!(data.get("format").unwrap(), "Matroska");
    assert_eq!(data.get("duration").unwrap(), 3000);
}

#[test]
fn json_output_is_read_with_its_nested_objects() {
    let json = r#"{"media":{"@ref":"a.mkv","track":[
        {"@type":"General","Format":"Matroska","extra":{"Source":"disc"}},
        {"@type":"Audio","Channels":"2"}]}}"#;
    let info = MediaInfo::from_json(json).unwrap();

    assert_eq!(info.path.as_deref(), Some(std::path::Path::new("a.mkv")));
    let types: Vec<_> = info.tracks().iter().map(|t| t.track_type.as_str()).collect();
    assert_eq!(types, ["General", "Audio"]);

    let extra = info.tracks()[0].get("extra").unwrap();
    assert!(matches!(extra, AttributeValue::Object(o) if o["Source"].as_str() == Some("disc")));
    assert_eq!(extra.as_u128(), None);
    assert_eq!(info.tracks()[0].to_data()["extra"]["Source"], "disc");

    assert!(matches!(
        MediaInfo::from_json("{"),
        Err(MediaInfoError::JsonParseError(_))
    ));
}

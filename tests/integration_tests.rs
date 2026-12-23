//! Integration tests for rsmediainfo library.
//!
//! These tests verify the library's behavior against real media files
//! and XML samples.

use rsmediainfo::{EncodingErrorMode, MediaInfo, MediaInfoError, ParseOptions};
use std::collections::HashMap;
use std::path::PathBuf;

/// Returns the path to the test data directory.
fn test_data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data")
}

/// Returns the path to a specific test file.
fn test_file(name: &str) -> PathBuf {
    test_data_dir().join(name)
}

// =============================================================================
// XML Parsing Tests
// =============================================================================

#[test]
fn track_type_metadata_cannot_replace_the_stream_kind() {
    let mi = MediaInfo::from_xml(
        r#"<MediaInfo><media><track type="Audio"><extra>
        <Track_Type>live</Track_Type><Track_Type>bonus</Track_Type>
        </extra></track></media></MediaInfo>"#,
    )
    .unwrap();
    let data = mi.to_data();
    let track = &data["tracks"][0];
    assert_eq!(track["track_type"], "Audio");
    assert_eq!(
        track["other_track_type"],
        serde_json::json!(["live", "bonus"])
    );
    assert_eq!(mi.audio_tracks().len(), 1);
}

#[test]
fn test_parse_sample_xml() {
    let xml_path = test_file("sample.xml");
    let xml_content = std::fs::read_to_string(&xml_path).expect("Failed to read sample.xml");

    let mi = MediaInfo::from_xml(&xml_content).expect("Failed to parse XML");

    assert_eq!(
        mi.tracks().len(),
        4,
        "Expected 4 tracks (General, Video, Audio, Menu)"
    );
    assert_eq!(mi.general_tracks().len(), 1, "Expected 1 General track");
    assert_eq!(mi.video_tracks().len(), 1, "Expected 1 Video track");
    assert_eq!(mi.audio_tracks().len(), 1, "Expected 1 Audio track");
    assert_eq!(mi.menu_tracks().len(), 1, "Expected 1 Menu track");
    assert_eq!(mi.text_tracks().len(), 0, "Expected 0 Text tracks");
    assert_eq!(mi.other_tracks().len(), 0, "Expected 0 Other tracks");
    assert_eq!(mi.image_tracks().len(), 0, "Expected 0 Image tracks");
}

#[test]
fn test_media_xml_containers_and_empty_elements() {
    let xml = r#"<MediaInfo xmlns="https://mediaarea.net/mediainfo" version="2.0">
        <media ref="first"><track type="General"><Format>MP4</Format><Title/></track></media>
        <media ref="second"><track type="A&#117;dio"/><track type="Video"><Format>AVC</Format></track></media>
    </MediaInfo>"#;
    let mi = MediaInfo::from_xml_bytes(xml.as_bytes()).unwrap();
    assert_eq!(mi.tracks().len(), 3);
    assert_eq!(mi.tracks()[0].get_string("format"), Some("MP4"));
    assert_eq!(
        mi.tracks()[0].attributes().get("title"),
        Some(&rsmediainfo::AttributeValue::Null)
    );
    assert_eq!(mi.tracks()[1].track_type(), "Audio");
    assert!(mi.tracks()[1].attributes().is_empty());
    assert_eq!(mi.tracks()[2].get_string("format"), Some("AVC"));
}

#[test]
fn media_xml_prefixes_preserve_fields_and_track_order() {
    let xml = r#"<mi:MediaInfo xmlns:mi="https://mediaarea.net/mediainfo" xmlns:custom="urn:custom">
      <mi:media>
        <mi:track type="Audio" typeorder="&#49;">
          <mi:ID>7</mi:ID>
          <mi:Format>AAC</mi:Format>
          <mi:extra><mi:Label>A &amp; B</mi:Label><custom:Label>extra</custom:Label></mi:extra>
        </mi:track>
        <mi:track typeorder="2" type="Audio"><mi:ID>9</mi:ID></mi:track>
        <mi:track type="Text"/>
      </mi:media>
    </mi:MediaInfo>"#;
    let info = MediaInfo::from_xml(xml).unwrap();
    assert_eq!(info.tracks().len(), 3);
    let audio = info.audio_tracks();
    assert_eq!(audio[0].get_string("typeorder"), Some("1"));
    assert_eq!(audio[1].get_string("typeorder"), Some("2"));
    assert_eq!(audio[0].track_id(), Some("7"));
    assert_eq!(audio[1].track_id(), Some("9"));
    assert_eq!(audio[0].get_string("format"), Some("AAC"));
    assert_eq!(audio[0].get_string("label"), Some("A & B"));
    assert_eq!(audio[0].get_string("custom:label"), Some("extra"));
    assert!(info.text_tracks()[0].get("typeorder").is_none());
    assert_eq!(info.to_data()["tracks"][1]["typeorder"], "2");
}

#[test]
fn test_xml_audio_extra_fields_belong_to_their_track() {
    let xml = r#"<MediaInfo><media>
        <track type="General">
            <Title>First</Title>
            <extra>
                <Catalog_Number>AB-123</Catalog_Number>
                <Vocals>Singer &amp; Band</Vocals><Vocals>Guest</Vocals>
                <Label/>
            </extra>
            <Album>Second</Album>
        </track>
        <track type="Audio"><extra><MD5_Unencoded>abcd</MD5_Unencoded></extra></track>
    </media></MediaInfo>"#;
    let mi = MediaInfo::from_xml(xml).unwrap();
    let general = mi.general_tracks()[0];
    assert_eq!(general.get_string("catalog_number"), Some("AB-123"));
    assert_eq!(general.get_string("vocals"), Some("Singer & Band"));
    assert_eq!(general.get_list("other_vocals").unwrap(), &["Guest"]);
    assert_eq!(general.get_string("album"), Some("Second"));
    assert!(general.attributes().contains_key("label"));
    assert!(!general.attributes().contains_key("extra"));
    let audio = mi.audio_tracks()[0];
    assert_eq!(audio.get_string("md5_unencoded"), Some("abcd"));
    assert!(audio.get("vocals").is_none());
}

#[test]
fn test_track_number_does_not_replace_enclosing_track() {
    let xml = r#"<File><track type="General">
        <Format>Flash Video</Format><track>0</track><Title>Example</Title>
    </track></File>"#;
    let mi = MediaInfo::from_xml(xml).unwrap();
    assert_eq!(mi.tracks().len(), 1);
    let general = mi.general_tracks()[0];
    assert_eq!(general.get_string("format"), Some("Flash Video"));
    assert_eq!(general.get_int("track"), Some(0));
    assert_eq!(general.get_string("title"), Some("Example"));
}

#[test]
fn test_incomplete_xml_never_returns_partial_tracks() {
    for xml in [
        "<File><track type='General'/>",
        "<MediaInfo><media><track type='Video'><Format>AVC",
        "<File/><File/>",
        "<File/>trailing text",
    ] {
        assert!(
            matches!(
                MediaInfo::from_xml(xml),
                Err(MediaInfoError::XmlParseError(_))
            ),
            "{xml}"
        );
    }
}

#[test]
fn test_quicktime_brand_and_rotated_video_metadata() {
    // MediaInfo 26.12 reports the brand in Format and the display dimensions
    // after rotation. The wrapper must preserve those values exactly once.
    let xml = r#"<MediaInfo><File>
        <track type="General">
            <Format>QuickTime</Format>
            <Codec_ID>qt  </Codec_ID>
        </track>
        <track type="Video">
            <Width>1080</Width><Width>1 080 pixels</Width>
            <Height>1920</Height><Height>1 920 pixels</Height>
            <Stored_Width>1088</Stored_Width>
            <Sampled_Width>1080</Sampled_Width><Sampled_Height>1920</Sampled_Height>
            <Display_aspect_ratio>0.562</Display_aspect_ratio><Display_aspect_ratio>9:16</Display_aspect_ratio>
            <Rotation>-90.000</Rotation><Rotation>-90°</Rotation>
        </track>
    </File></MediaInfo>"#;
    let mi = MediaInfo::from_xml(xml).unwrap();
    let general = mi.general_tracks()[0];
    assert_eq!(general.get_string("format"), Some("QuickTime"));
    assert_eq!(general.get_string("codec_id"), Some("qt  "));
    assert!(general.get("format_profile").is_none());

    let video = mi.video_tracks()[0];
    assert_eq!(video.get_int("width"), Some(1080));
    assert_eq!(video.get_int("height"), Some(1920));
    assert_eq!(video.get_int("stored_width"), Some(1088));
    assert_eq!(video.get_int("sampled_width"), Some(1080));
    assert_eq!(video.get_int("sampled_height"), Some(1920));
    assert_eq!(video.get_string("rotation"), Some("-90.000"));
    assert_eq!(video.get_list("other_rotation").unwrap(), &["-90°"]);
    assert_eq!(video.get_string("display_aspect_ratio"), Some("0.562"));
    assert_eq!(
        video.get_list("other_display_aspect_ratio").unwrap(),
        &["9:16"]
    );
}

#[test]
fn test_parse_sample_xml_general_track_attributes() {
    let xml_path = test_file("sample.xml");
    let xml_content = std::fs::read_to_string(&xml_path).expect("Failed to read sample.xml");

    let mi = MediaInfo::from_xml(&xml_content).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    assert_eq!(general.track_type(), "General");
    assert_eq!(general.get_string("format"), Some("MPEG-4"));
    assert_eq!(general.get_int("file_size"), Some(365132611));
    assert_eq!(general.get_int("duration"), Some(61394));

    let other_duration = general.get_list("other_duration");
    assert!(
        other_duration.is_some(),
        "Expected other_duration list to exist"
    );
    let durations = other_duration.unwrap();
    assert!(
        durations.iter().any(|d| d.contains("mn")),
        "Expected duration with 'mn'"
    );
}

#[test]
fn test_parse_sample_xml_video_track_attributes() {
    let xml_path = test_file("sample.xml");
    let xml_content = std::fs::read_to_string(&xml_path).expect("Failed to read sample.xml");

    let mi = MediaInfo::from_xml(&xml_content).expect("Failed to parse XML");
    let video = &mi.video_tracks()[0];

    assert_eq!(video.track_type(), "Video");
    assert_eq!(video.get_int("track_id"), Some(1));
    assert_eq!(video.get_string("format"), Some("Digital Video"));
    assert_eq!(video.get_int("width"), Some(960));
    assert_eq!(video.get_int("height"), Some(720));
    assert_eq!(video.get_int("duration"), Some(61394));
}

#[test]
fn test_parse_sample_xml_audio_track_attributes() {
    let xml_path = test_file("sample.xml");
    let xml_content = std::fs::read_to_string(&xml_path).expect("Failed to read sample.xml");

    let mi = MediaInfo::from_xml(&xml_content).expect("Failed to parse XML");
    let audio = &mi.audio_tracks()[0];

    assert_eq!(audio.track_type(), "Audio");
    assert_eq!(audio.get_int("track_id"), Some(2));
    assert_eq!(audio.get_string("format"), Some("PCM"));

    // Trailing underscores on `Channel(s)_` are stripped during normalization.
    assert_eq!(audio.get_int("sampling_rate"), Some(48000));
    assert_eq!(audio.get_int("channel_s"), Some(2));
}

#[test]
fn test_parse_other_track_xml() {
    let xml_path = test_file("other_track.xml");
    let xml_content = std::fs::read_to_string(&xml_path).expect("Failed to read other_track.xml");

    let mi = MediaInfo::from_xml(&xml_content).expect("Failed to parse XML");

    assert_eq!(mi.other_tracks().len(), 2, "Expected 2 Other tracks");

    let other1 = &mi.other_tracks()[0];
    assert_eq!(other1.track_type(), "Other");
    assert_eq!(other1.get_string("format"), Some("MXF TC"));
    assert_eq!(other1.get_string("typeorder"), Some("1"));
    assert_eq!(mi.other_tracks()[1].get_string("typeorder"), Some("2"));
    assert_eq!(other1.track_id(), Some("1-Material"));
}

#[test]
fn test_parse_issue100_xml() {
    let xml_path = test_file("issue100.xml");
    let xml_content = std::fs::read_to_string(&xml_path).expect("Failed to read issue100.xml");

    let mi = MediaInfo::from_xml(&xml_content).expect("Failed to parse XML");

    assert!(!mi.tracks().is_empty(), "Expected at least one track");
}

#[test]
fn test_parse_invalid_xml_gracefully() {
    // The contract here is "must not panic" — success vs error is not asserted.
    let xml_path = test_file("invalid.xml");
    let xml_content = std::fs::read_to_string(&xml_path).expect("Failed to read invalid.xml");

    let _ = MediaInfo::from_xml(&xml_content);
}

// =============================================================================
// Track Attribute Tests
// =============================================================================

#[test]
fn test_track_missing_attribute_returns_none() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Format>Test</Format>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    assert!(general.get_string("nonexistent_attribute").is_none());
    assert!(general.get_int("nonexistent_attribute").is_none());
    assert!(general.get_list("nonexistent_attribute").is_none());
}

#[test]
fn test_track_integer_conversion_primary() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Duration>3000</Duration>
<Duration>3 s 0 ms</Duration>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    assert_eq!(general.get_int("duration"), Some(3000));

    let other = general
        .get_list("other_duration")
        .expect("Expected other_duration");
    assert!(other.iter().any(|v| v == "3 s 0 ms"));
}

#[test]
fn test_track_integer_conversion_swap() {
    // When the first value is non-numeric, the int promotion logic must swap
    // an integer from `other_*` into the primary slot and append the original
    // primary string to the list.
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Duration>3 s 0 ms</Duration>
<Duration>3000</Duration>
<Duration>00:00:03.000</Duration>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    assert_eq!(general.get_int("duration"), Some(3000));

    let other = general
        .get_list("other_duration")
        .expect("Expected other_duration");
    assert_eq!(
        other,
        &vec![
            "3000".to_string(),
            "00:00:03.000".to_string(),
            "3 s 0 ms".to_string()
        ]
    );
}

#[test]
fn test_track_attribute_normalization() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="Video">
<ID>1</ID>
<Format>AVC</Format>
<_StreamSize_>1000</_StreamSize_>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let video = &mi.video_tracks()[0];

    assert_eq!(video.get_string("track_id"), Some("1"));
    assert_eq!(video.get_string("format"), Some("AVC"));
    assert_eq!(video.get_string("streamsize"), Some("1000"));
}

#[test]
fn test_repeated_track_id_conversion() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="Video">
<ID>1</ID>
<ID>1</ID>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let video = &mi.video_tracks()[0];

    assert_eq!(video.get_int("track_id"), Some(1));
    assert!(video.get_string("track_id").is_none());
    assert_eq!(video.track_id_int(), Some(1));
    assert!(video.track_id_value().is_some());
}

// =============================================================================
// MediaInfo Serialization Tests
// =============================================================================

#[test]
fn test_mediainfo_to_json() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Format>MKV</Format>
<Duration>3000</Duration>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let json = mi.to_json().expect("Failed to serialize to JSON");

    let parsed: serde_json::Value = serde_json::from_str(&json).expect("Invalid JSON");

    assert!(parsed.get("tracks").is_some());
    let tracks = parsed["tracks"].as_array().expect("tracks should be array");
    assert_eq!(tracks.len(), 1);
}

#[test]
fn test_mediainfo_to_data() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Format>MKV</Format>
</track>
<track type="Video">
<Format>AVC</Format>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let data = mi.to_data();

    assert!(data.contains_key("tracks"));
    let tracks = data["tracks"].as_array().expect("tracks should be array");
    assert_eq!(tracks.len(), 2);
}

#[test]
fn test_track_to_data() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Format>MKV</Format>
<Duration>3000</Duration>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];
    let data = general.to_data();

    assert_eq!(
        data.get("track_type").and_then(|v| v.as_str()),
        Some("General")
    );
    assert_eq!(data.get("format").and_then(|v| v.as_str()), Some("MKV"));
    assert_eq!(data.get("duration").and_then(|v| v.as_str()), Some("3000"));
}

// =============================================================================
// MediaInfo Equality Tests
// =============================================================================

#[test]
fn test_mediainfo_equality() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Format>MKV</Format>
</track>
</File>"#;

    let mi1 = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let mi2 = MediaInfo::from_xml(xml).expect("Failed to parse XML");

    assert_eq!(mi1, mi2);
}

#[test]
fn test_track_equality() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Format>MKV</Format>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let track1 = mi.general_tracks()[0].clone();
    let track2 = mi.general_tracks()[0].clone();

    assert_eq!(track1, track2);
}

// =============================================================================
// Track Display Tests
// =============================================================================

#[test]
fn test_track_display() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="Video">
<ID>1</ID>
<Format>AVC</Format>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let video = &mi.video_tracks()[0];

    let display = format!("{}", video);
    assert!(display.contains("track_type='Video'"));
}

#[test]
fn test_track_display_no_id() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Format>MKV</Format>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    let display = format!("{}", general);
    assert!(display.contains("track_id='None'"));
    assert!(display.contains("track_type='General'"));
}

// =============================================================================
// MediaInfo Display Test
// =============================================================================

#[test]
fn test_mediainfo_display() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General"><Format>MKV</Format></track>
<track type="Video"><Format>AVC</Format></track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let display = format!("{}", mi);

    assert!(display.contains("2 tracks"));
}

// =============================================================================
// ParseOptions Tests
// =============================================================================

#[test]
fn test_parse_options_default() {
    let opts = ParseOptions::default();

    assert!(opts.library_file.is_none());
    assert!(opts.library_search_dir.is_none());
    assert!(!opts.cover_data);
    assert_eq!(opts.parse_speed, 0.5);
    assert!(opts.full);
    assert!(!opts.legacy_stream_display);
    assert!(opts.mediainfo_options.is_none());
    assert!(opts.output.is_none());
    assert_eq!(opts.buffer_size, Some(64 * 1024));
    assert_eq!(opts.encoding_errors, EncodingErrorMode::Strict);
}

#[test]
fn test_parse_options_builder() {
    let opts = ParseOptions::new()
        .parse_speed(0.8)
        .cover_data(true)
        .full(false)
        .legacy_stream_display(true)
        .buffer_size(Some(128 * 1024));

    assert_eq!(opts.parse_speed, 0.8);
    assert!(opts.cover_data);
    assert!(!opts.full);
    assert!(opts.legacy_stream_display);
    assert_eq!(opts.buffer_size, Some(128 * 1024));
}

#[test]
fn test_parse_options_parse_speed_clamping() {
    let opts_high = ParseOptions::new().parse_speed(1.5);
    assert_eq!(opts_high.parse_speed, 1.5);

    let opts_low = ParseOptions::new().parse_speed(-0.5);
    assert_eq!(opts_low.parse_speed, -0.5);
}

#[test]
fn test_parse_options_custom_options() {
    let mut custom = HashMap::new();
    custom.insert("Language".to_string(), "raw".to_string());

    let opts = ParseOptions::new().mediainfo_options(custom);

    assert!(opts.mediainfo_options.is_some());
    let options = opts.mediainfo_options.unwrap();
    assert_eq!(options.get("Language"), Some(&"raw".to_string()));
}

#[test]
fn test_parse_options_output() {
    let opts = ParseOptions::new().output("JSON");

    assert_eq!(opts.output, Some("JSON".to_string()));
}

// =============================================================================
// Empty Track List Tests
// =============================================================================

#[test]
fn test_empty_track_lists() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Format>MKV</Format>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");

    assert_eq!(mi.general_tracks().len(), 1);
    assert!(mi.video_tracks().is_empty());
    assert!(mi.audio_tracks().is_empty());
    assert!(mi.text_tracks().is_empty());
    assert!(mi.other_tracks().is_empty());
    assert!(mi.image_tracks().is_empty());
    assert!(mi.menu_tracks().is_empty());
}

// =============================================================================
// Unicode Support Tests
// =============================================================================

#[test]
fn test_unicode_in_attributes() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<File>
<track type="General">
<Title>Vidéo accentuée</Title>
<Album>日本語テスト</Album>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    assert_eq!(general.get_string("title"), Some("Vidéo accentuée"));
    assert_eq!(general.get_string("album"), Some("日本語テスト"));
}

// =============================================================================
// XML Format Detection Tests
// =============================================================================

#[test]
fn test_old_xml_format() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Format>MKV</Format>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse old XML format");
    assert_eq!(mi.tracks().len(), 1);
}

#[test]
fn test_new_xml_format() {
    let xml = r#"<?xml version="1.0"?>
<Mediainfo>
<File>
<track type="General">
<Format>MKV</Format>
</track>
</File>
</Mediainfo>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse new XML format");
    assert_eq!(mi.tracks().len(), 1);
}

#[test]
fn test_xml_with_version_attribute() {
    let xml = r#"<?xml version="1.0"?>
<Mediainfo version="20.09">
<File>
<track type="General">
<Format>MKV</Format>
</track>
</File>
</Mediainfo>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML with version");
    assert_eq!(mi.tracks().len(), 1);
}

// =============================================================================
// LibVersion Tests
// =============================================================================

#[test]
fn test_lib_version_xml_option_name() {
    use rsmediainfo::mediainfo::LibVersion;

    let old_version = LibVersion::new(17, 9, 0);
    assert_eq!(old_version.xml_option_name(), "XML");

    let new_version = LibVersion::new(17, 10, 0);
    assert_eq!(new_version.xml_option_name(), "OLDXML");
}

#[test]
fn test_lib_version_supports_cover_data() {
    use rsmediainfo::mediainfo::LibVersion;

    let v18_2 = LibVersion::new(18, 2, 0);
    assert!(!v18_2.supports_cover_data());

    let v18_3 = LibVersion::new(18, 3, 0);
    assert!(v18_3.supports_cover_data());
}

#[test]
fn test_lib_version_supports_reset() {
    use rsmediainfo::mediainfo::LibVersion;

    let v19_8 = LibVersion::new(19, 8, 0);
    assert!(!v19_8.supports_reset());

    let v19_9 = LibVersion::new(19, 9, 0);
    assert!(v19_9.supports_reset());
}

// =============================================================================
// Multiple Tracks Same Type Tests
// =============================================================================

#[test]
fn test_multiple_audio_tracks() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General"><Format>MKV</Format></track>
<track type="Audio"><ID>1</ID><Format>AAC</Format></track>
<track type="Audio"><ID>2</ID><Format>AC3</Format></track>
<track type="Audio"><ID>3</ID><Format>DTS</Format></track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");

    assert_eq!(mi.audio_tracks().len(), 3);

    let formats: Vec<_> = mi
        .audio_tracks()
        .iter()
        .filter_map(|t| t.get_string("format"))
        .collect();
    assert!(formats.contains(&"AAC"));
    assert!(formats.contains(&"AC3"));
    assert!(formats.contains(&"DTS"));
}

#[test]
fn test_multiple_video_tracks() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General"><Format>MKV</Format></track>
<track type="Video"><ID>1</ID><Format>AVC</Format></track>
<track type="Video"><ID>2</ID><Format>HEVC</Format></track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");

    assert_eq!(mi.video_tracks().len(), 2);
}

// =============================================================================
// Error Type Tests
// =============================================================================

#[test]
fn test_error_file_not_found_format() {
    let err = MediaInfoError::file_not_found("/path/to/nonexistent/file.mp4");
    let msg = err.to_string();
    assert_eq!(msg, "/path/to/nonexistent/file.mp4");
}

#[test]
fn test_error_parse_error_format() {
    let err = MediaInfoError::parse_error("video.mp4");
    let msg = err.to_string();
    assert_eq!(
        msg,
        "An error occured while opening video.mp4 with libmediainfo"
    );
}

#[test]
fn test_error_library_not_found_format() {
    let err = MediaInfoError::library_not_found(
        &[
            "libmediainfo.so.0".to_string(),
            "/usr/lib/libmediainfo.so".to_string(),
        ],
        &[
            "file not found".to_string(),
            "permission denied".to_string(),
        ],
    );
    let msg = err.to_string();
    assert_eq!(
        msg,
        "Failed to load library from libmediainfo.so.0, /usr/lib/libmediainfo.so - file not found, permission denied"
    );
}

// =============================================================================
// Clone Tests
// =============================================================================

#[test]
fn test_mediainfo_clone() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General"><Format>MKV</Format></track>
</File>"#;

    let mi1 = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let mi2 = mi1.clone();

    assert_eq!(mi1, mi2);
}

#[test]
fn test_track_clone() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Format>MKV</Format>
<Duration>3000</Duration>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let track1 = mi.general_tracks()[0].clone();
    let track2 = track1.clone();

    assert_eq!(track1, track2);
}

// =============================================================================
// Empty/Minimal XML Tests
// =============================================================================

#[test]
fn test_empty_file_element() {
    let xml = r#"<?xml version="1.0"?>
<File>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse empty File element");
    assert!(mi.tracks().is_empty());
}

#[test]
fn test_mediainfo_with_no_file() {
    let xml = r#"<?xml version="1.0"?>
<Mediainfo>
</Mediainfo>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse Mediainfo without File");
    assert!(mi.tracks().is_empty());
}

// =============================================================================
// All Track Type Tests
// =============================================================================

#[test]
fn test_all_track_types() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General"><Format>MKV</Format></track>
<track type="Video"><Format>AVC</Format></track>
<track type="Audio"><Format>AAC</Format></track>
<track type="Text"><Format>SRT</Format></track>
<track type="Other"><Format>TimeCode</Format></track>
<track type="Image"><Format>JPEG</Format></track>
<track type="Menu"><Format>DVD Menu</Format></track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");

    assert_eq!(mi.tracks().len(), 7, "Expected 7 tracks total");
    assert_eq!(mi.general_tracks().len(), 1);
    assert_eq!(mi.video_tracks().len(), 1);
    assert_eq!(mi.audio_tracks().len(), 1);
    assert_eq!(mi.text_tracks().len(), 1);
    assert_eq!(mi.other_tracks().len(), 1);
    assert_eq!(mi.image_tracks().len(), 1);
    assert_eq!(mi.menu_tracks().len(), 1);
}

// =============================================================================
// Attribute Value Type Tests
// =============================================================================

#[test]
fn test_attribute_value_as_str() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Format>MKV</Format>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    let value = general.get("format");
    assert!(value.is_some());

    if let Some(v) = value {
        assert_eq!(v.as_str(), Some("MKV"));
        assert!(v.as_int().is_none());
        assert!(v.as_list().is_none());
    }
}

#[test]
fn test_attribute_value_as_int() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Duration>3000</Duration>
<Duration>3s</Duration>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    let value = general.get("duration");
    assert!(value.is_some());

    if let Some(v) = value {
        assert_eq!(v.as_int(), Some(3000));
        assert!(v.as_str().is_none());
        assert!(v.as_list().is_none());
    }
}

#[test]
fn test_attribute_value_as_list() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Duration>3000</Duration>
<Duration>3 s</Duration>
<Duration>00:00:03</Duration>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    let value = general.get("other_duration");
    assert!(value.is_some());

    if let Some(v) = value {
        let list = v.as_list();
        assert!(list.is_some());
        let list = list.unwrap();
        assert!(!list.is_empty());
    }
}

// =============================================================================
// Track Iterator Tests
// =============================================================================

#[test]
fn test_tracks_iterator() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General"><Format>MKV</Format></track>
<track type="Video"><Format>AVC</Format></track>
<track type="Audio"><Format>AAC</Format></track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");

    let track_types: Vec<_> = mi.tracks().iter().map(|t| t.track_type()).collect();

    assert_eq!(track_types.len(), 3);
    assert!(track_types.contains(&"General"));
    assert!(track_types.contains(&"Video"));
    assert!(track_types.contains(&"Audio"));
}

// =============================================================================
// Edge Case Tests
// =============================================================================

#[test]
fn test_empty_attribute_value() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Format></Format>
<Title>Test</Title>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    // Empty values return None from getters, but are preserved as null in data output.
    assert!(general.get_string("format").is_none());
    assert_eq!(general.get_string("title"), Some("Test"));

    let data = general.to_data();
    assert!(data.get("format").is_some());
    assert!(data.get("format").unwrap().is_null());
}

#[test]
fn multiline_xml_normalizes_line_endings_but_preserves_character_references() {
    let xml = "<File><track type=\"General\"><Description>first\r\n<![CDATA[second\rthird]]>&#13;</Description></track></File>";
    let mi = MediaInfo::from_xml(xml).unwrap();
    assert_eq!(
        mi.tracks()[0].get_string("description"),
        Some("first\nsecond\nthird\r")
    );
}

#[test]
fn padded_integers_in_repeated_fields_preserve_display_values() {
    let xml = r#"<File><track type="General">
        <Duration> 123 </Duration><Duration>123 ms</Duration>
        <File_size> 5 KiB </File_size><File_size> 5120 </File_size>
        <Title> 123 </Title>
    </track></File>"#;
    let mi = MediaInfo::from_xml(xml).unwrap();
    let track = &mi.tracks()[0];
    assert_eq!(track.get_int("duration"), Some(123));
    assert_eq!(track.get_int("file_size"), Some(5120));
    assert_eq!(
        track.get_list("other_file_size").unwrap(),
        &[" 5120 ", " 5 KiB "]
    );
    assert_eq!(track.get_string("title"), Some(" 123 "));
}

#[test]
fn test_whitespace_only_attribute_value() {
    // Whitespace-only element text must round-trip byte-for-byte rather than
    // being silently trimmed. Three exact widths are checked here so a future
    // change that introduces accidental trimming would fail loudly.
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Format>   </Format>
<Album>	</Album>
<Comment>  hello  </Comment>
<Title>Test</Title>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    // Three spaces survive intact.
    assert_eq!(general.get_string("format"), Some("   "));
    // A literal tab character is preserved as-is.
    assert_eq!(general.get_string("album"), Some("\t"));
    // Surrounding spaces around real content are kept; no internal collapse.
    assert_eq!(general.get_string("comment"), Some("  hello  "));
    // Sanity check on the unrelated normal value.
    assert_eq!(general.get_string("title"), Some("Test"));
}

#[test]
fn test_very_long_attribute_value() {
    let long_value = "A".repeat(10000);
    let xml = format!(
        r#"<?xml version="1.0"?>
<File>
<track type="General">
<Description>{}</Description>
</track>
</File>"#,
        long_value
    );

    let mi = MediaInfo::from_xml(&xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    assert_eq!(general.get_string("description"), Some(long_value.as_str()));
}

#[test]
fn test_special_characters_in_attributes() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Title>Test &amp; More &lt;data&gt;</Title>
<Comment>"Quoted" text with 'apostrophes'</Comment>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    assert_eq!(general.get_string("title"), Some("Test & More <data>"));
    assert_eq!(
        general.get_string("comment"),
        Some("\"Quoted\" text with 'apostrophes'")
    );
}

#[test]
fn test_numeric_string_not_converted() {
    // Numeric strings in non-repeated attributes stay as strings unless the
    // caller explicitly asks for an int.
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<File_size>12345</File_size>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    assert_eq!(general.get_string("file_size"), Some("12345"));
    assert_eq!(general.get_int("file_size"), Some(12345));
}

#[test]
fn test_negative_numbers() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Offset>-1000</Offset>
<Offset>negative offset</Offset>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    assert_eq!(general.get_int("offset"), Some(-1000));
}

#[test]
fn test_floating_point_numbers() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Frame_rate>29.97</Frame_rate>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    // Floats are kept as strings; int conversion is expected to fail.
    assert_eq!(general.get_string("frame_rate"), Some("29.97"));
    assert!(general.get_int("frame_rate").is_none());
}

#[test]
fn test_many_tracks() {
    let mut xml = String::from(r#"<?xml version="1.0"?><File>"#);
    xml.push_str(r#"<track type="General"><Format>MKV</Format></track>"#);

    for i in 1..=50 {
        xml.push_str(&format!(
            r#"<track type="Audio"><ID>{}</ID><Format>AAC</Format></track>"#,
            i
        ));
    }
    xml.push_str("</File>");

    let mi = MediaInfo::from_xml(&xml).expect("Failed to parse XML with many tracks");

    assert_eq!(mi.tracks().len(), 51);
    assert_eq!(mi.audio_tracks().len(), 50);
}

#[test]
fn test_deeply_nested_xml_ignored() {
    let xml = r#"<?xml version="1.0"?>
<Mediainfo>
<File>
<track type="General">
<Format>MKV</Format>
<Extra>
<Nested>Value</Nested>
</Extra>
</track>
</File>
</Mediainfo>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    assert_eq!(general.get_string("format"), Some("MKV"));
    // Elements nested deeper than the direct track child are not surfaced
    // as attributes; only the wrapping element name is recorded.
    assert!(general.get("nested").is_none());
    assert!(general.get("extra").is_some());
}

#[test]
fn test_unknown_track_type() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General"><Format>MKV</Format></track>
<track type="Unknown"><Format>???</Format></track>
<track type="Custom"><Format>Custom Track</Format></track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");

    assert_eq!(mi.tracks().len(), 3);

    // Unknown types are stored on `tracks()` but never surface through the
    // typed shortcut accessors.
    assert_eq!(mi.general_tracks().len(), 1);
    assert!(mi.video_tracks().is_empty());
}

// =============================================================================
// Thread Safety Tests
// =============================================================================

#[test]
fn test_concurrent_xml_parsing() {
    use std::sync::Arc;
    use std::thread;

    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General"><Format>MKV</Format></track>
<track type="Video"><Format>AVC</Format></track>
</File>"#;

    let xml_arc = Arc::new(xml.to_string());
    let mut handles = vec![];

    for i in 0..10 {
        let xml_clone = Arc::clone(&xml_arc);
        let handle = thread::spawn(move || {
            let mi = MediaInfo::from_xml(&xml_clone).expect("Failed to parse XML in thread");
            assert_eq!(mi.tracks().len(), 2, "Thread {} failed", i);
            assert_eq!(mi.video_tracks().len(), 1, "Thread {} video failed", i);
        });
        handles.push(handle);
    }

    for handle in handles {
        handle.join().expect("Thread panicked");
    }
}

#[test]
fn test_concurrent_different_xml() {
    use std::sync::Arc;
    use std::thread;

    let xmls: Vec<String> = (1..=10)
        .map(|i| {
            format!(
                r#"<?xml version="1.0"?>
<File>
<track type="General"><Format>Format{}</Format></track>
<track type="Video"><ID>{}</ID><Format>AVC</Format></track>
</File>"#,
                i, i
            )
        })
        .collect();

    let xmls_arc = Arc::new(xmls);
    let mut handles = vec![];

    for i in 0..10 {
        let xmls_clone = Arc::clone(&xmls_arc);
        let handle = thread::spawn(move || {
            let xml = &xmls_clone[i];
            let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML in thread");

            let general = &mi.general_tracks()[0];
            let expected_format = format!("Format{}", i + 1);
            assert_eq!(
                general.get_string("format"),
                Some(expected_format.as_str()),
                "Thread {} format mismatch",
                i
            );
        });
        handles.push(handle);
    }

    for handle in handles {
        handle.join().expect("Thread panicked");
    }
}

// =============================================================================
// Track type and attribute normalization edge cases
// =============================================================================

#[test]
fn test_track_type_case_sensitivity() {
    // Track type values are stored verbatim from the XML attribute, so the
    // shortcut accessors only match the exact-case forms (`General`, `Video`,
    // `Audio`, …) — `AUDIO` is preserved as a literal but won't surface
    // through `audio_tracks()`.
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General"><Format>MKV</Format></track>
<track type="Video"><Format>AVC</Format></track>
<track type="AUDIO"><Format>AAC</Format></track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");

    let track_types: Vec<_> = mi.tracks().iter().map(|t| t.track_type()).collect();
    assert!(track_types.contains(&"General"));
    assert!(track_types.contains(&"Video"));
    // AUDIO is stored as "AUDIO", won't match audio_tracks() filter
    assert!(track_types.contains(&"AUDIO"));
}

#[test]
fn test_attribute_normalization_consistency() {
    // `Format`, `_Format_`, `DURATION`, and `Duration` should all collapse to
    // the same canonical keys (`format`, `duration`).
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Format>MKV</Format>
<_Format_>MP4</_Format_>
<DURATION>1000</DURATION>
<Duration>1s</Duration>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    assert!(general.get_string("format").is_some());
    assert!(general.get_int("duration").is_some());
}

#[test]
fn test_other_prefix_handling() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Duration>1000</Duration>
<Duration>1 s</Duration>
<Duration>00:00:01</Duration>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    assert_eq!(general.get_int("duration"), Some(1000));

    let other = general.get_list("other_duration");
    assert!(other.is_some());
    let other = other.unwrap();
    assert_eq!(other.len(), 2);
    assert!(other.contains(&"1 s".to_string()));
    assert!(other.contains(&"00:00:01".to_string()));
}

#[test]
fn test_to_json_valid_output() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Format>MKV</Format>
<Duration>3000</Duration>
</track>
<track type="Video">
<Format>AVC</Format>
<Width>1920</Width>
<Height>1080</Height>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let json_str = mi.to_json().expect("Failed to convert to JSON");

    let parsed: serde_json::Value = serde_json::from_str(&json_str).expect("Invalid JSON produced");

    assert!(parsed.get("tracks").is_some());
    let tracks = parsed["tracks"].as_array().expect("tracks should be array");
    assert_eq!(tracks.len(), 2);
}

#[test]
fn test_to_data_numeric_conversion() {
    // Non-repeated attributes are surfaced through `to_data` as strings even
    // when their values look numeric — int promotion only fires for repeated
    // attributes.
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<File_size>1234567890</File_size>
<Frame_rate>23.976</Frame_rate>
<Format>MKV</Format>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];
    let data = general.to_data();

    let file_size = data.get("file_size").expect("file_size not found");
    assert!(file_size.is_string());
    assert_eq!(file_size.as_str(), Some("1234567890"));

    let frame_rate = data.get("frame_rate").expect("frame_rate not found");
    assert!(frame_rate.is_string());
    assert_eq!(frame_rate.as_str(), Some("23.976"));

    let format = data.get("format").expect("format not found");
    assert!(format.is_string());
    assert_eq!(format.as_str(), Some("MKV"));
}

// =============================================================================
// Additional XML Format Tests
// =============================================================================

#[test]
fn test_cdata_content() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Description><![CDATA[Text with <tags>]]></Description>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let general = &mi.general_tracks()[0];

    assert_eq!(general.get_string("description"), Some("Text with <tags>"));
}

#[test]
fn test_mixed_case_track_attributes() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="Video">
<ID>1</ID>
<Bit_Rate>5000000</Bit_Rate>
<Frame_Rate>24.000</Frame_Rate>
</track>
</File>"#;

    let mi = MediaInfo::from_xml(xml).expect("Failed to parse XML");
    let video = &mi.video_tracks()[0];

    assert_eq!(video.get_string("track_id"), Some("1"));
    assert_eq!(video.get_int("bit_rate"), Some(5000000));
    assert_eq!(video.get_string("frame_rate"), Some("24.000"));
}

// =============================================================================
// Encoding Error Mode Tests
// =============================================================================

#[test]
fn test_encoding_error_mode_default() {
    let opts = ParseOptions::default();
    assert_eq!(opts.encoding_errors, EncodingErrorMode::Strict);
}

#[test]
fn test_encoding_error_mode_builder() {
    let strict = ParseOptions::new().encoding_errors(EncodingErrorMode::Strict);
    assert_eq!(strict.encoding_errors, EncodingErrorMode::Strict);

    let replace = ParseOptions::new().encoding_errors(EncodingErrorMode::Replace);
    assert_eq!(replace.encoding_errors, EncodingErrorMode::Replace);

    let ignore = ParseOptions::new().encoding_errors(EncodingErrorMode::Ignore);
    assert_eq!(ignore.encoding_errors, EncodingErrorMode::Ignore);

    let backslash = ParseOptions::new().encoding_errors(EncodingErrorMode::BackslashReplace);
    assert_eq!(
        backslash.encoding_errors,
        EncodingErrorMode::BackslashReplace
    );

    let xmlcharref = ParseOptions::new().encoding_errors(EncodingErrorMode::XmlCharRefReplace);
    assert_eq!(
        xmlcharref.encoding_errors,
        EncodingErrorMode::XmlCharRefReplace
    );
}

#[test]
fn test_from_xml_with_strict_mode() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="General">
<Format>MKV</Format>
<Duration>1000</Duration>
</track>
</File>"#;

    let mi = MediaInfo::from_xml_with_encoding(xml, EncodingErrorMode::Strict)
        .expect("Valid XML should parse in strict mode");
    assert_eq!(mi.tracks().len(), 1);
    assert_eq!(mi.general_tracks()[0].get_string("format"), Some("MKV"));
}

#[test]
fn test_from_xml_with_replace_mode() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="Video">
<Format>AVC</Format>
<Width>1920</Width>
</track>
</File>"#;

    let mi = MediaInfo::from_xml_with_encoding(xml, EncodingErrorMode::Replace)
        .expect("Valid XML should parse in replace mode");
    assert_eq!(mi.video_tracks().len(), 1);
    assert_eq!(mi.video_tracks()[0].get_string("format"), Some("AVC"));
}

#[test]
fn test_from_xml_with_ignore_mode() {
    let xml = r#"<?xml version="1.0"?>
<File>
<track type="Audio">
<Format>AAC</Format>
<Channel_s>2</Channel_s>
</track>
</File>"#;

    let mi = MediaInfo::from_xml_with_encoding(xml, EncodingErrorMode::Ignore)
        .expect("Valid XML should parse in ignore mode");
    assert_eq!(mi.audio_tracks().len(), 1);
    assert_eq!(mi.audio_tracks()[0].get_string("format"), Some("AAC"));
}

#[test]
fn test_parse_options_chained_with_encoding() {
    let opts = ParseOptions::new()
        .parse_speed(0.8)
        .cover_data(true)
        .encoding_errors(EncodingErrorMode::Strict)
        .buffer_size(Some(128 * 1024));

    assert_eq!(opts.parse_speed, 0.8);
    assert!(opts.cover_data);
    assert_eq!(opts.encoding_errors, EncodingErrorMode::Strict);
    assert_eq!(opts.buffer_size, Some(128 * 1024));
}

#[test]
fn test_encoding_mode_equality() {
    assert_eq!(EncodingErrorMode::Strict, EncodingErrorMode::Strict);
    assert_eq!(EncodingErrorMode::Replace, EncodingErrorMode::Replace);
    assert_eq!(EncodingErrorMode::Ignore, EncodingErrorMode::Ignore);
    assert_ne!(EncodingErrorMode::Strict, EncodingErrorMode::Replace);
    assert_ne!(EncodingErrorMode::Replace, EncodingErrorMode::Ignore);
}

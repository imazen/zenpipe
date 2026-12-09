//! Cross-format gain map integration tests.
//!
//! Tests that gain map metadata is correctly parsed across formats and that
//! the log2/linear domain conversion is correct.

#![cfg(all(feature = "jpeg-ultrahdr", feature = "avif-decode"))]

use zencodecs::DecodeRequest;

fn fixture(extension: &str) -> std::path::PathBuf {
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("member crate has a workspace parent");
    let directory = std::env::var_os("ZENPIPE_GAINMAP_FIXTURES")
        .filter(|directory| !directory.is_empty())
        .map(|directory| workspace.join(directory))
        .unwrap_or_else(|| workspace.join("target/test-fixtures/gainmap"));
    let path = directory.join(format!("seine_sdr_gainmap_srgb.{extension}"));
    assert!(
        path.is_file(),
        "missing fixture {}; run `bash scripts/setup-gainmap-fixtures.sh` from the workspace root (ZENPIPE_GAINMAP_FIXTURES selects the cache)",
        path.display(),
    );
    path
}

/// Decode a file from disk and extract gain map.
fn decode_with_gainmap(
    path: &std::path::Path,
) -> (zencodecs::DecodeOutput, Option<zencodecs::DecodedGainMap>) {
    let data =
        std::fs::read(path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    DecodeRequest::new(&data)
        .decode_gain_map()
        .unwrap_or_else(|e| panic!("decode_gain_map failed for {}: {e}", path.display()))
}

// ─── JPEG UltraHDR ──────────────────────────────────────────────────────────

#[test]
fn jpeg_ultrahdr_seine_gainmap() {
    let path = fixture("jpg");

    let (_output, gainmap) = decode_with_gainmap(&path);
    let gm = gainmap.expect("JPEG UltraHDR must have a gain map");

    assert!(!gm.base_is_hdr, "JPEG: base should be SDR");
    assert!(
        gm.gain_map.data.len()
            == gm.gain_map.width as usize
                * gm.gain_map.height as usize
                * gm.gain_map.channels as usize
    );
    assert!(gm.gain_map.width > 0);
    assert!(gm.gain_map.height > 0);

    // Verify metadata is sane (log2 domain: 0.0 = no boost)
    let meta = &gm.metadata;
    assert!(
        meta.channels().channel(0).max_gain_stops().to_f64() >= 0.0,
        "channel max gain should be >= 0.0 (log2)"
    );
    assert!(
        meta.alternate_hdr_headroom().to_f64() >= 0.0,
        "alternate_hdr_headroom should be >= 0.0 (log2)"
    );

    // Verify canonical params are in log2 domain
    let params = gm.params();
    assert!(
        params.channels().channel(0).max_gain_stops().to_f64() >= 0.0,
        "log2 max should be >= 0"
    );
    assert!(params.is_valid());
}

// ─── AVIF ────────────────────────────────────────────────────────────────────

#[test]
fn avif_seine_gainmap() {
    let path = fixture("avif");

    let (_output, gainmap) = decode_with_gainmap(&path);
    let gm = gainmap.expect("AVIF seine must have a gain map");

    assert!(!gm.base_is_hdr, "AVIF: base should be SDR");
    assert!(
        gm.gain_map.data.len()
            == gm.gain_map.width as usize
                * gm.gain_map.height as usize
                * gm.gain_map.channels as usize
    );

    // Verify metadata is in log2 domain (ultrahdr-core 0.3 convention)
    let meta = &gm.metadata;
    assert!(
        meta.channels().channel(0).max_gain_stops().to_f64() >= 0.0,
        "channel max gain should be >= 0.0 (log2), got {}",
        meta.channels().channel(0).max_gain_stops().to_f64(),
    );
    assert!(
        meta.alternate_hdr_headroom().to_f64() >= 0.0,
        "alternate_hdr_headroom should be >= 0.0 (log2), got {}",
        meta.alternate_hdr_headroom().to_f64(),
    );

    // Verify canonical params are in log2 domain
    let params = gm.params();
    assert!(params.is_valid());
}

/// AVIF regression: headroom 13/10 in ISO 21496-1 is log2 1.3.
/// Both GainMapMetadata and GainMapParams now store this in log2 domain.
#[test]
fn avif_headroom_log2_domain() {
    let path = fixture("avif");

    let (_output, gainmap) = decode_with_gainmap(&path);
    let gm = gainmap.expect("AVIF seine must have a gain map");

    let meta = &gm.metadata;
    let params = gm.params();

    // The seine file has alternate_hdr_headroom = 13/10 = 1.3 (log2 domain)
    // This was confirmed from zenavif-parse tests.
    // Both GainMapMetadata and GainMapParams now use log2 domain.

    // Verify the metadata value is approximately 1.3 (log2)
    assert!(
        (meta.alternate_hdr_headroom().to_f64() - 1.3).abs() < 0.01,
        "alternate_hdr_headroom should be ~1.3 (log2), got {}",
        meta.alternate_hdr_headroom().to_f64(),
    );

    // Verify params agrees (trivial copy now)
    assert!(
        (params.alternate_hdr_headroom().to_f64() - 1.3).abs() < 0.01,
        "log2 alternate_hdr_headroom should be ~1.3, got {}",
        params.alternate_hdr_headroom().to_f64(),
    );
}

/// Cross-format: JPEG and AVIF seine scene both have gain maps with valid params.
#[test]
fn cross_format_seine_both_have_gain_maps() {
    let jpeg_path = fixture("jpg");
    let avif_path = fixture("avif");

    let (_, jpeg_gm) = decode_with_gainmap(&jpeg_path);
    let (_, avif_gm) = decode_with_gainmap(&avif_path);

    let jpeg_params = jpeg_gm.expect("JPEG must have gain map").params();
    let avif_params = avif_gm.expect("AVIF must have gain map").params();

    // Both should validate
    assert!(jpeg_params.is_valid(), "JPEG params should be valid");
    assert!(avif_params.is_valid(), "AVIF params should be valid");

    // Both should have SDR base direction
    assert_eq!(
        jpeg_params.direction(),
        Some(zencodecs::GainMapDirection::Forward),
    );
    assert_eq!(
        avif_params.direction(),
        Some(zencodecs::GainMapDirection::Forward),
    );

    // AVIF should have non-trivial headroom (log2 > 0 means HDR alternate)
    assert!(
        avif_params.alternate_hdr_headroom().to_f64() > 0.0,
        "AVIF alternate headroom should be > 0 (HDR)"
    );
}

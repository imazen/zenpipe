//! PDF decode integration tests (zenpdf adapter — decode only).

#![cfg(feature = "pdf-decode")]

use zencodecs::{DecodeRequest, ImageFormat};

const TEST_PDF: &[u8] = include_bytes!("images/test.pdf");

/// Detection + probe: a `%PDF-` signature routes to zenpdf
/// and probe reports page-0 dimensions without rendering.
#[test]
fn pdf_detect_and_probe() {
    let info = DecodeRequest::new(TEST_PDF)
        .probe()
        .expect("PDF probe failed");
    assert_eq!(info.format, ImageFormat::Pdf);
    assert_eq!(info.format.mime_type(), "application/pdf");
    assert!(
        info.width > 0 && info.height > 0,
        "probe dims must be > 0, got {}x{}",
        info.width,
        info.height
    );
}

/// Full decode renders the first page to pixels.
#[test]
fn pdf_decode_renders_first_page() {
    let out = DecodeRequest::new(TEST_PDF)
        .decode_full_frame()
        .expect("PDF decode failed");
    assert!(
        out.width() > 0 && out.height() > 0,
        "rendered dims must be > 0, got {}x{}",
        out.width(),
        out.height()
    );
    assert_eq!(out.format(), ImageFormat::Pdf);
    let info = DecodeRequest::new(TEST_PDF)
        .probe()
        .expect("PDF probe failed");
    assert_eq!((out.width(), out.height()), (info.width, info.height));
}

/// A `%PDF-` header followed by garbage must error cleanly, never panic.
#[test]
fn pdf_garbage_does_not_panic() {
    let bytes = b"%PDF-1.7\ngarbage that is not a real pdf body";
    let _ = DecodeRequest::new(bytes).probe();
    let _ = DecodeRequest::new(bytes).decode_full_frame();
}

/// The structural inventory reaches zenpdf although PDF decode bypasses the
/// dyn decoder table: it exists, tiles the file, and finds page content.
#[cfg(feature = "inventory")]
#[test]
fn pdf_inventory_dispatches_to_zenpdf() {
    let inv = zencodecs::inventory::inventory(TEST_PDF, &zencodecs::AllowedFormats::all())
        .expect("PDF inventory failed")
        .expect("zenpdf declares inventories");
    inv.validate().unwrap_or_else(|e| panic!("{e}\n{inv}"));
    assert_eq!(inv.input_len(), TEST_PDF.len() as u64);
    assert!(
        inv.parts()
            .iter()
            .any(|p| p.disposition() == zencodecs::inventory::Disposition::ImageData),
        "no image data\n{inv}"
    );
}

//! Layout execution: trim → orient → resize → canvas placement → edge replication.
//!
//! Executes a [`LayoutPlan`] on decoded pixel data, handling the full pipeline
//! from decoder output to final canvas. Operates on u8 (sRGB) pixel data.
#![allow(dead_code)]

#[cfg(not(feature = "std"))]
use alloc::vec;
#[cfg(not(feature = "std"))]
use alloc::vec::Vec;

use whereat::{At, ResultAtExt, at};
use zenlayout::{
    CanvasColor, DecoderOffer, DecoderRequest, IdealLayout, LayoutPlan, Orientation, OrientationExt,
};
use zenresize::composite::{Background, CompositeError};
use zenresize::{AlphaMode, ChannelOrder, PixelFormat, SampleType};
use zenresize::{Filter, Resizer};

/// Bridge: convert zenlayout Orientation to zenresize OrientOutput.
pub(crate) fn orient_from(o: Orientation) -> zenresize::OrientOutput {
    use zenresize::OrientOutput;
    match o {
        Orientation::Identity => OrientOutput::Identity,
        Orientation::FlipH => OrientOutput::FlipH,
        Orientation::Rotate180 => OrientOutput::Rotate180,
        Orientation::FlipV => OrientOutput::FlipV,
        Orientation::Transpose => OrientOutput::Transpose,
        Orientation::Rotate90 => OrientOutput::Rotate90,
        Orientation::Transverse => OrientOutput::Transverse,
        Orientation::Rotate270 => OrientOutput::Rotate270,
    }
}

/// Bridge: convert zenlayout CanvasColor to zenresize SolidBackground.
#[allow(dead_code)] // not yet wired into the layout path; kept for canvas work
fn solid_background_from_canvas_color(
    color: &zenlayout::CanvasColor,
    desc: PixelFormat,
) -> zenresize::SolidBackground {
    match color {
        zenlayout::CanvasColor::Transparent => zenresize::SolidBackground::transparent(desc),
        zenlayout::CanvasColor::Srgb { r, g, b, a } => {
            zenresize::SolidBackground::from_srgb_u8(*r, *g, *b, *a, desc)
        }
        zenlayout::CanvasColor::Linear { r, g, b, a } => {
            zenresize::SolidBackground::from_linear(*r, *g, *b, *a, desc)
        }
        _ => zenresize::SolidBackground::transparent(desc),
    }
}

// ─── Canvas-space background offset adapter ────────────────────────────

/// Wraps a canvas-space [`Background`] to translate coordinates for the Resizer.
///
/// The inner background provides rows at canvas coordinates (0..canvas_h, canvas width).
/// This wrapper maps resize-output row `y` → canvas row `y + y_offset` and extracts
/// the sub-region starting at `x_offset` columns. Used internally by
/// [`execute_layout_with_background`] when the background covers the full canvas.
#[derive(Clone)]
struct OffsetBackground<B: Background> {
    inner: B,
    x_offset: i32,
    y_offset: i32,
    canvas_w: u32,
    canvas_h: u32,
    ch: usize,
    /// Buffer for one full canvas-width row from inner.fill_row().
    canvas_row_buf: Vec<f32>,
}

impl<B: Background> OffsetBackground<B> {
    fn new(inner: B, px: i32, py: i32, canvas_w: u32, canvas_h: u32, ch: usize) -> Self {
        Self {
            inner,
            x_offset: px,
            y_offset: py,
            canvas_w,
            canvas_h,
            ch,
            canvas_row_buf: vec![0.0f32; canvas_w as usize * ch],
        }
    }

    fn into_inner(self) -> B {
        self.inner
    }
}

impl<B: Background> Background for OffsetBackground<B> {
    fn fill_row(&mut self, dst: &mut [f32], y: u32, channels: u8) {
        let canvas_y = self.y_offset as i64 + y as i64;

        // Row outside canvas bounds → transparent
        if canvas_y < 0 || canvas_y >= self.canvas_h as i64 {
            dst.fill(0.0);
            return;
        }

        // Fetch full canvas-width row from inner background
        self.inner
            .fill_row(&mut self.canvas_row_buf, canvas_y as u32, channels);

        let ch = self.ch;
        let dst_pixels = dst.len() / ch;

        // Handle x offset with clipping
        let x_start = self.x_offset as i64;
        let x_end = x_start + dst_pixels as i64;
        let canvas_w = self.canvas_w as i64;

        if x_start >= canvas_w || x_end <= 0 {
            dst.fill(0.0);
            return;
        }

        // Zero-fill, then copy the overlapping region
        dst.fill(0.0);
        let src_col_start = x_start.max(0) as usize;
        let src_col_end = x_end.min(canvas_w) as usize;
        let dst_col_start = (src_col_start as i64 - x_start) as usize;
        let copy_cols = src_col_end - src_col_start;

        dst[dst_col_start * ch..(dst_col_start + copy_cols) * ch]
            .copy_from_slice(&self.canvas_row_buf[src_col_start * ch..src_col_end * ch]);
    }

    #[inline(always)]
    fn is_transparent(&self) -> bool {
        self.inner.is_transparent()
    }

    #[inline(always)]
    fn is_opaque(&self) -> bool {
        self.inner.is_opaque()
    }

    // Deliberately return None — force per-row path since we need coordinate translation.
    #[inline(always)]
    fn solid_pixel(&self) -> Option<&[f32; 4]> {
        None
    }
}

/// Execute a finalized [`LayoutPlan`] on decoder output.
///
/// Pipeline: trim → orient → resize → canvas placement → edge replication.
///
/// Only supports u8 pixel formats. Panics if `desc` is not `SampleType::U8`.
pub fn execute_layout(
    decoder_output: &[u8],
    decoder_width: u32,
    decoder_height: u32,
    plan: &LayoutPlan,
    desc: PixelFormat,
    filter: Filter,
) -> Vec<u8> {
    assert!(
        desc.layout().sample() == SampleType::U8,
        "execute_layout only supports u8 formats"
    );
    let ch = desc.layout().channels();

    let expected_len = decoder_width as usize * decoder_height as usize * ch;
    assert!(
        decoder_output.len() >= expected_len,
        "decoder_output too small: {} < {}",
        decoder_output.len(),
        expected_len
    );

    // --- Step 1: Trim ---
    // Determine trim dimensions and whether we can use zero-copy (stride-based) path.
    // Zero-copy: trim + Identity orient + resize needed → pass offset+stride to Resizer.
    let (trim_w, trim_h) = if let Some(trim) = plan.trim {
        (trim.width, trim.height)
    } else {
        (decoder_width, decoder_height)
    };

    let zero_copy_trim =
        plan.trim.is_some() && plan.remaining_orientation.is_identity() && !plan.resize_is_identity;

    // For non-zero-copy trim, extract the sub-rectangle into owned data.
    let trim_owned: Option<Vec<u8>> = if let Some(trim) = plan.trim {
        if zero_copy_trim {
            None // will use slice + stride instead
        } else {
            Some(extract_rect(
                decoder_output,
                decoder_width,
                trim.x,
                trim.y,
                trim.width,
                trim.height,
                ch,
            ))
        }
    } else {
        None
    };

    // Get a reference to trimmed data + stride.
    let (trimmed, trim_stride): (&[u8], usize) = if zero_copy_trim {
        let trim = plan.trim.unwrap();
        let offset = (trim.y as usize * decoder_width as usize + trim.x as usize) * ch;
        let stride = decoder_width as usize * ch;
        (&decoder_output[offset..], stride)
    } else if let Some(ref owned) = trim_owned {
        (owned.as_slice(), trim_w as usize * ch)
    } else {
        (decoder_output, decoder_width as usize * ch)
    };

    // --- Step 2: Orient ---
    let (oriented, orient_w, orient_h) = if plan.remaining_orientation.is_identity() {
        (None, trim_w, trim_h)
    } else {
        // Orient needs tightly packed data
        let packed_stride = trim_w as usize * ch;
        let packed: &[u8] = if trim_stride != packed_stride {
            // This only happens if zero_copy_trim is true, but orient is not identity,
            // which is impossible (zero_copy_trim requires identity orient). So this
            // branch is dead code, but kept for safety.
            unreachable!("zero-copy trim requires identity orientation");
        } else {
            trimmed
        };
        let (result, new_w, new_h) = orient_image(
            packed,
            trim_w,
            trim_h,
            plan.remaining_orientation,
            desc.layout().channels() as u8,
        );
        (Some(result), new_w, new_h)
    };

    // --- Step 3: Resize ---
    let (resized, resize_w, resize_h) = if plan.resize_is_identity {
        // No resize needed — produce tightly-packed owned data
        if let Some(data) = oriented {
            (data, orient_w, orient_h)
        } else {
            let packed_stride = trim_w as usize * ch;
            if trim_stride != packed_stride {
                (
                    compact_strided(trimmed, trim_w, trim_h, trim_stride, ch),
                    orient_w,
                    orient_h,
                )
            } else {
                (trimmed.to_vec(), orient_w, orient_h)
            }
        }
    } else {
        let rw = plan.resize_to.width;
        let rh = plan.resize_to.height;

        let builder = zenresize::ResizeConfig::builder(orient_w, orient_h, rw, rh)
            .filter(filter)
            .format(desc.clone());

        if let Some(ref data) = oriented {
            let config = builder.build();
            (Resizer::new(&config).resize_u8(data), rw, rh)
        } else {
            // Zero-copy trim path or no trim: pass stride to resizer
            let config = builder.in_stride(trim_stride).build();
            (Resizer::new(&config).resize_u8(trimmed), rw, rh)
        }
    };

    // --- Step 4: Canvas + Place ---
    let canvas_w = plan.canvas.width;
    let canvas_h = plan.canvas.height;
    let (px, py) = plan.placement;

    let placed = if canvas_w == resize_w && canvas_h == resize_h && px == 0 && py == 0 {
        resized
    } else {
        let bg = canvas_color_to_pixel(&plan.canvas_color, desc);
        let mut canvas = fill_canvas(canvas_w, canvas_h, &bg);
        place_on_canvas(
            &mut canvas,
            canvas_w,
            canvas_h,
            &resized,
            resize_w,
            resize_h,
            px,
            py,
            ch,
        );
        canvas
    };

    // --- Step 5: Edge Replicate ---
    if let Some(content) = plan.content_size {
        let mut buf = placed;
        replicate_edges(
            &mut buf,
            canvas_w,
            canvas_h,
            content.width,
            content.height,
            ch,
        );
        buf
    } else {
        placed
    }
}

/// Execute an [`IdealLayout`] assuming full decode (no decoder negotiation).
///
/// Reconstructs [`DecoderRequest`] internally, creates [`DecoderOffer::full_decode`],
/// and finalizes into a [`LayoutPlan`] before executing.
///
/// Works for both primary and secondary planes — pass whichever `IdealLayout` you have.
/// For the primary, get it from [`zenlayout::Pipeline::plan()`]. For a secondary plane,
/// get it from [`IdealLayout::derive_secondary()`].
pub fn execute(
    source_pixels: &[u8],
    ideal: &IdealLayout,
    desc: PixelFormat,
    filter: Filter,
) -> Vec<u8> {
    let pre_orient = ideal
        .orientation
        .inverse()
        .transform_dimensions(ideal.layout.source.width, ideal.layout.source.height);

    let request = match ideal.source_crop {
        Some(crop) => {
            DecoderRequest::new(ideal.layout.resize_to, ideal.orientation).with_crop(crop)
        }
        None => DecoderRequest::new(ideal.layout.resize_to, ideal.orientation),
    };
    let offer = DecoderOffer::full_decode(pre_orient.width, pre_orient.height);
    let plan = ideal.finalize(&request, &offer);
    execute_layout(
        source_pixels,
        pre_orient.width,
        pre_orient.height,
        &plan,
        desc,
        filter,
    )
}

/// Execute an [`IdealLayout`] with a real [`DecoderOffer`] (decoder negotiation).
///
/// Use this when the decoder can do partial work (prescale, crop, orientation).
/// The `request` and `ideal` come from [`zenlayout::Pipeline::plan()`] (primary) or
/// [`IdealLayout::derive_secondary()`] (secondary). The `offer` describes
/// what the decoder actually produced.
///
/// # Decoder negotiation flow
///
/// ```text
/// Pipeline::plan()              → (IdealLayout, DecoderRequest)  // or derive_secondary()
///                                                  ↓
///                                     send request to decoder
///                                                  ↓
///                                     decoder returns offer + pixels
///                                                  ↓
///                         execute_with_offer(pixels, ideal, request, offer, ...)
/// ```
pub fn execute_with_offer(
    decoder_output: &[u8],
    ideal: &IdealLayout,
    request: &DecoderRequest,
    offer: &DecoderOffer,
    desc: PixelFormat,
    filter: Filter,
) -> Vec<u8> {
    let plan = ideal.finalize(request, offer);
    execute_layout(
        decoder_output,
        offer.dimensions.width,
        offer.dimensions.height,
        &plan,
        desc,
        filter,
    )
}

/// Convenience: derive and execute a secondary plane assuming full decode.
///
/// Combines [`IdealLayout::derive_secondary()`] + [`execute()`] in one call.
/// For decoder negotiation, call `derive_secondary()` yourself to get the
/// [`DecoderRequest`] hints, then use [`execute_with_offer()`] with the
/// secondary's `IdealLayout`.
///
/// # Arguments
///
/// * `source_pixels` — Fully decoded secondary plane pixels.
/// * `primary_ideal` — The primary plane's `IdealLayout`.
/// * `primary_source` — Source dimensions of the primary plane (before orientation).
/// * `secondary_source` — Source dimensions of the secondary plane (before orientation).
/// * `secondary_target` — Desired output dimensions, or `None` to auto-scale
///   proportionally (e.g., if gain map is 1/4 of SDR source, output is 1/4 of SDR output).
pub fn execute_secondary(
    source_pixels: &[u8],
    primary_ideal: &IdealLayout,
    primary_source: zenlayout::Size,
    secondary_source: zenlayout::Size,
    secondary_target: Option<zenlayout::Size>,
    desc: PixelFormat,
    filter: Filter,
) -> Vec<u8> {
    let (sec_ideal, _sec_request) =
        primary_ideal.derive_secondary(primary_source, secondary_source, secondary_target);
    execute(source_pixels, &sec_ideal, desc, filter)
}

/// Execute a [`LayoutPlan`] with background compositing.
///
/// Same pipeline as [`execute_layout`] but composites the resized foreground
/// over the given background using Porter-Duff source-over.
///
/// # Canvas padding
///
/// When the canvas is larger than the resized image (padding case):
/// - For [`zenresize::SolidBackground`]: the padding area is filled with the solid color
///   (automatically converted to sRGB u8).
/// - For non-solid backgrounds (e.g. [`zenresize::SliceBackground`]): the padding area
///   is filled from the background data. The background must cover the full canvas
///   dimensions (`canvas_w × canvas_h` rows at `canvas_w * channels` elements each).
///   The resize compositing step automatically offsets into the background at the
///   placement position.
/// - Fallback: if no background data is available, `canvas_color` is used.
///
/// # Errors
///
/// Returns [`CompositeError::PremultipliedInput`] if `desc` uses premultiplied alpha.
pub fn execute_layout_with_background<B: Background + Clone>(
    decoder_output: &[u8],
    decoder_width: u32,
    decoder_height: u32,
    plan: &LayoutPlan,
    desc: PixelFormat,
    filter: Filter,
    background: B,
) -> Result<Vec<u8>, At<CompositeError>> {
    // Transparent background → delegate to non-composite path
    if background.is_transparent() {
        return Ok(execute_layout(
            decoder_output,
            decoder_width,
            decoder_height,
            plan,
            desc,
            filter,
        ));
    }

    assert!(
        desc.layout().sample() == SampleType::U8,
        "execute_layout_with_background only supports u8 formats"
    );
    if desc.color().alpha() == AlphaMode::Premultiplied {
        return Err(at!(CompositeError::PremultipliedInput));
    }
    let ch = desc.layout().channels();

    let expected_len = decoder_width as usize * decoder_height as usize * ch;
    assert!(
        decoder_output.len() >= expected_len,
        "decoder_output too small: {} < {}",
        decoder_output.len(),
        expected_len
    );

    // --- Step 1: Trim ---
    let (trim_w, trim_h) = if let Some(trim) = plan.trim {
        (trim.width, trim.height)
    } else {
        (decoder_width, decoder_height)
    };

    let zero_copy_trim =
        plan.trim.is_some() && plan.remaining_orientation.is_identity() && !plan.resize_is_identity;

    let trim_owned: Option<Vec<u8>> = if let Some(trim) = plan.trim {
        if zero_copy_trim {
            None
        } else {
            Some(extract_rect(
                decoder_output,
                decoder_width,
                trim.x,
                trim.y,
                trim.width,
                trim.height,
                ch,
            ))
        }
    } else {
        None
    };

    let (trimmed, trim_stride): (&[u8], usize) = if zero_copy_trim {
        let trim = plan.trim.unwrap();
        let offset = (trim.y as usize * decoder_width as usize + trim.x as usize) * ch;
        let stride = decoder_width as usize * ch;
        (&decoder_output[offset..], stride)
    } else if let Some(ref owned) = trim_owned {
        (owned.as_slice(), trim_w as usize * ch)
    } else {
        (decoder_output, decoder_width as usize * ch)
    };

    // --- Step 2: Orient ---
    let (oriented, orient_w, orient_h) = if plan.remaining_orientation.is_identity() {
        (None, trim_w, trim_h)
    } else {
        let packed_stride = trim_w as usize * ch;
        let packed: &[u8] = if trim_stride != packed_stride {
            unreachable!("zero-copy trim requires identity orientation");
        } else {
            trimmed
        };
        let (result, new_w, new_h) = orient_image(
            packed,
            trim_w,
            trim_h,
            plan.remaining_orientation,
            desc.layout().channels() as u8,
        );
        (Some(result), new_w, new_h)
    };

    // --- Step 3: Resize with compositing ---
    let canvas_w = plan.canvas.width;
    let canvas_h = plan.canvas.height;
    let (px, py) = plan.placement;
    let needs_canvas =
        canvas_w != plan.resize_to.width || canvas_h != plan.resize_to.height || px != 0 || py != 0;

    // Capture solid pixel for canvas fill before moving background into Resizer.
    let solid_fill: Option<Vec<u8>> = background
        .solid_pixel()
        .map(|pixel| premul_linear_f32_to_srgb_u8_pixel(pixel, &desc));

    // For non-solid backgrounds with canvas expansion, the background covers the full
    // canvas. Wrap it with OffsetBackground so the Resizer sees rows at the placement
    // offset, then recover the inner background for canvas fill.
    let use_offset = needs_canvas && solid_fill.is_none();

    let rw = plan.resize_to.width;
    let rh = plan.resize_to.height;

    let (resize_w, resize_h) = if plan.resize_is_identity {
        (orient_w, orient_h)
    } else {
        (rw, rh)
    };

    // Even for identity resize, run through Resizer to get composite applied.
    let actual_rw = if plan.resize_is_identity {
        orient_w
    } else {
        rw
    };
    let actual_rh = if plan.resize_is_identity {
        orient_h
    } else {
        rh
    };

    let (resized, mut background) = if use_offset {
        let offset_bg = OffsetBackground::new(background, px, py, canvas_w, canvas_h, ch);
        let builder = zenresize::ResizeConfig::builder(orient_w, orient_h, actual_rw, actual_rh)
            .filter(filter)
            .format(desc.clone());
        if let Some(ref data) = oriented {
            let config = builder.build();
            let mut resizer = Resizer::with_background(&config, offset_bg).at()?;
            let output = resizer.resize_u8(data);
            (output, Some(resizer.into_background().into_inner()))
        } else {
            let config = builder.in_stride(trim_stride).build();
            let mut resizer = Resizer::with_background(&config, offset_bg).at()?;
            let output = resizer.resize_u8(trimmed);
            (output, Some(resizer.into_background().into_inner()))
        }
    } else {
        let builder = zenresize::ResizeConfig::builder(orient_w, orient_h, actual_rw, actual_rh)
            .filter(filter)
            .format(desc.clone());
        let resized = if let Some(ref data) = oriented {
            let config = builder.build();
            Resizer::with_background(&config, background)
                .at()?
                .resize_u8(data)
        } else {
            let config = builder.in_stride(trim_stride).build();
            Resizer::with_background(&config, background)
                .at()?
                .resize_u8(trimmed)
        };
        (resized, None)
    };

    // --- Step 4: Canvas + Place ---
    let placed = if !needs_canvas {
        resized
    } else if let Some(ref pixel) = solid_fill {
        // Solid background: fill canvas with single pixel, place resized on top
        let mut canvas = fill_canvas(canvas_w, canvas_h, pixel.as_slice());
        place_on_canvas(
            &mut canvas,
            canvas_w,
            canvas_h,
            &resized,
            resize_w,
            resize_h,
            px,
            py,
            ch,
        );
        canvas
    } else if let Some(ref mut bg) = background {
        // Non-solid background: fill canvas from background rows, place resized on top
        let mut canvas = fill_canvas_from_background(bg, canvas_w, canvas_h, &desc);
        place_on_canvas(
            &mut canvas,
            canvas_w,
            canvas_h,
            &resized,
            resize_w,
            resize_h,
            px,
            py,
            ch,
        );
        canvas
    } else {
        // Fallback: canvas_color (shouldn't reach here with current logic)
        let fill_pixel = canvas_color_to_pixel(&plan.canvas_color, desc);
        let mut canvas = fill_canvas(canvas_w, canvas_h, &fill_pixel);
        place_on_canvas(
            &mut canvas,
            canvas_w,
            canvas_h,
            &resized,
            resize_w,
            resize_h,
            px,
            py,
            ch,
        );
        canvas
    };

    // --- Step 5: Edge Replicate ---
    Ok(if let Some(content) = plan.content_size {
        let mut buf = placed;
        replicate_edges(
            &mut buf,
            canvas_w,
            canvas_h,
            content.width,
            content.height,
            ch,
        );
        buf
    } else {
        placed
    })
}

/// Execute an [`IdealLayout`] with background compositing, assuming full decode.
///
/// Composited variant of [`execute()`]. See [`execute_layout_with_background()`]
/// for details on how compositing and canvas padding interact.
///
/// # Errors
///
/// Returns [`CompositeError::PremultipliedInput`] if `desc` uses premultiplied alpha.
pub fn execute_with_background<B: Background + Clone>(
    source_pixels: &[u8],
    ideal: &IdealLayout,
    desc: PixelFormat,
    filter: Filter,
    background: B,
) -> Result<Vec<u8>, At<CompositeError>> {
    let pre_orient = ideal
        .orientation
        .inverse()
        .transform_dimensions(ideal.layout.source.width, ideal.layout.source.height);

    let request = match ideal.source_crop {
        Some(crop) => {
            DecoderRequest::new(ideal.layout.resize_to, ideal.orientation).with_crop(crop)
        }
        None => DecoderRequest::new(ideal.layout.resize_to, ideal.orientation),
    };
    let offer = DecoderOffer::full_decode(pre_orient.width, pre_orient.height);
    let plan = ideal.finalize(&request, &offer);
    execute_layout_with_background(
        source_pixels,
        pre_orient.width,
        pre_orient.height,
        &plan,
        desc,
        filter,
        background,
    )
    .at()
}

/// Convenience: derive and execute a secondary plane with background compositing.
///
/// Composited variant of [`execute_secondary()`].
///
/// # Errors
///
/// Returns [`CompositeError::PremultipliedInput`] if `desc` uses premultiplied alpha.
#[allow(clippy::too_many_arguments)]
pub fn execute_secondary_with_background<B: Background + Clone>(
    source_pixels: &[u8],
    primary_ideal: &IdealLayout,
    primary_source: zenlayout::Size,
    secondary_source: zenlayout::Size,
    secondary_target: Option<zenlayout::Size>,
    desc: PixelFormat,
    filter: Filter,
    background: B,
) -> Result<Vec<u8>, At<CompositeError>> {
    let (sec_ideal, _sec_request) =
        primary_ideal.derive_secondary(primary_source, secondary_source, secondary_target);
    execute_with_background(source_pixels, &sec_ideal, desc, filter, background).at()
}

/// Apply an [`Orientation`] transform to an image buffer.
///
/// Returns `(transformed_pixels, new_width, new_height)`.
///
/// Input must be tightly packed (stride = width * channels).
pub fn orient_image(
    input: &[u8],
    width: u32,
    height: u32,
    orientation: Orientation,
    channels: u8,
) -> (Vec<u8>, u32, u32) {
    if orientation.is_identity() {
        return (input.to_vec(), width, height);
    }

    let ch = channels as usize;
    let out_size = orientation.transform_dimensions(width, height);
    let ow = out_size.width;
    let oh = out_size.height;
    let mut output = vec![0u8; ow as usize * oh as usize * ch];

    let w = width;
    let h = height;

    for sy in 0..height {
        for sx in 0..width {
            let (dx, dy) = forward_map(orientation, sx, sy, w, h);
            let src_off = (sy as usize * w as usize + sx as usize) * ch;
            let dst_off = (dy as usize * ow as usize + dx as usize) * ch;
            output[dst_off..dst_off + ch].copy_from_slice(&input[src_off..src_off + ch]);
        }
    }

    (output, ow, oh)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Forward-map a source pixel (sx, sy) to destination coordinates under the given orientation.
///
/// Formulas verified against `zenlayout/src/orientation.rs:526-536`.
#[inline]
fn forward_map(o: Orientation, x: u32, y: u32, w: u32, h: u32) -> (u32, u32) {
    match o {
        Orientation::Identity => (x, y),
        Orientation::FlipH => (w - 1 - x, y),
        Orientation::Rotate90 => (h - 1 - y, x),
        Orientation::Transpose => (y, x),
        Orientation::Rotate180 => (w - 1 - x, h - 1 - y),
        Orientation::FlipV => (x, h - 1 - y),
        Orientation::Rotate270 => (y, w - 1 - x),
        Orientation::Transverse => (h - 1 - y, w - 1 - x),
    }
}

/// Copy a sub-rectangle from a tightly-packed source buffer.
fn extract_rect(src: &[u8], src_width: u32, x: u32, y: u32, w: u32, h: u32, ch: usize) -> Vec<u8> {
    let src_stride = src_width as usize * ch;
    let dst_stride = w as usize * ch;
    let mut out = vec![0u8; dst_stride * h as usize];

    for row in 0..h as usize {
        let src_off = (y as usize + row) * src_stride + x as usize * ch;
        let dst_off = row * dst_stride;
        out[dst_off..dst_off + dst_stride].copy_from_slice(&src[src_off..src_off + dst_stride]);
    }
    out
}

/// Compact strided data into tightly packed.
fn compact_strided(src: &[u8], w: u32, h: u32, stride: usize, ch: usize) -> Vec<u8> {
    let row_len = w as usize * ch;
    let mut out = vec![0u8; row_len * h as usize];
    for row in 0..h as usize {
        let src_off = row * stride;
        let dst_off = row * row_len;
        out[dst_off..dst_off + row_len].copy_from_slice(&src[src_off..src_off + row_len]);
    }
    out
}

/// Convert a [`CanvasColor`] to pixel bytes for the given format.
#[allow(unreachable_patterns)] // non_exhaustive enums require wildcard arms
pub fn canvas_color_to_pixel(color: &CanvasColor, desc: PixelFormat) -> Vec<u8> {
    let ch = desc.layout().channels();
    match color {
        CanvasColor::Transparent => vec![0u8; ch],
        CanvasColor::Srgb { r, g, b, a } => match desc.layout().order() {
            ChannelOrder::Gray => vec![*r], // approximate: use red channel
            ChannelOrder::Rgb => vec![*r, *g, *b],
            _ => {
                // Rgba, Bgra, etc.
                vec![*r, *g, *b, *a]
            }
        },
        CanvasColor::Linear { r, g, b, a } => {
            let sr = linear_srgb::default::linear_to_srgb_u8(*r);
            let sg = linear_srgb::default::linear_to_srgb_u8(*g);
            let sb = linear_srgb::default::linear_to_srgb_u8(*b);
            let sa = (*a * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            match desc.layout().order() {
                ChannelOrder::Gray => vec![sr],
                ChannelOrder::Rgb => vec![sr, sg, sb],
                _ => {
                    // Rgba, Bgra, etc.
                    vec![sr, sg, sb, sa]
                }
            }
        }
        _ => vec![0u8; ch],
    }
}

/// Convert a premultiplied linear f32 pixel to sRGB u8 for canvas fill.
fn premul_linear_f32_to_srgb_u8_pixel(pixel: &[f32; 4], desc: &PixelFormat) -> Vec<u8> {
    // Unpremultiply
    let a = pixel[3];
    let (r, g, b) = if a > 1.0 / 1024.0 {
        let inv_a = 1.0 / a;
        (pixel[0] * inv_a, pixel[1] * inv_a, pixel[2] * inv_a)
    } else {
        (0.0, 0.0, 0.0)
    };
    // Linear to sRGB
    let sr = linear_srgb::default::linear_to_srgb_u8(r);
    let sg = linear_srgb::default::linear_to_srgb_u8(g);
    let sb = linear_srgb::default::linear_to_srgb_u8(b);
    let sa = (a * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
    match desc.layout().order() {
        ChannelOrder::Gray => vec![sr],
        ChannelOrder::Rgb => vec![sr, sg, sb],
        _ => vec![sr, sg, sb, sa],
    }
}

/// Fill a canvas buffer with a repeated pixel value.
pub fn fill_canvas(w: u32, h: u32, pixel: &[u8]) -> Vec<u8> {
    let ch = pixel.len();
    let total = w as usize * h as usize * ch;
    let mut buf = vec![0u8; total];

    if pixel.iter().all(|&b| b == 0) {
        return buf; // already zeroed
    }

    // Fill first row
    let row_len = w as usize * ch;
    for x in 0..w as usize {
        buf[x * ch..(x + 1) * ch].copy_from_slice(pixel);
    }
    // Copy first row to all subsequent rows
    for row in 1..h as usize {
        let (head, tail) = buf.split_at_mut(row * row_len);
        tail[..row_len].copy_from_slice(&head[..row_len]);
    }
    buf
}

/// Fill a canvas buffer from a non-solid [`Background`] (premul linear f32 → sRGB u8).
///
/// Each canvas row is fetched from the background via `fill_row(y)`, unpremultiplied,
/// gamma-corrected to sRGB, and written as u8 bytes.
fn fill_canvas_from_background<B: Background>(
    background: &mut B,
    w: u32,
    h: u32,
    desc: &PixelFormat,
) -> Vec<u8> {
    let ch = desc.layout().channels();
    let row_len_u8 = w as usize * ch;
    let row_len_f32 = w as usize * ch;
    let mut buf = vec![0u8; h as usize * row_len_u8];
    let mut row_f32 = vec![0.0f32; row_len_f32];
    let has_alpha = crate::format::format_has_alpha(desc);

    for y in 0..h {
        background.fill_row(&mut row_f32, y, ch as u8);
        let row_u8 = &mut buf[y as usize * row_len_u8..(y as usize + 1) * row_len_u8];
        premul_f32_row_to_srgb_u8(&row_f32, row_u8, has_alpha, ch);
    }
    buf
}

/// Convert a row of premultiplied linear f32 pixels to sRGB u8.
fn premul_f32_row_to_srgb_u8(src: &[f32], dst: &mut [u8], has_alpha: bool, ch: usize) {
    if has_alpha && ch == 4 {
        for (pixel_f32, pixel_u8) in src
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst.as_chunks_mut::<4>().0.iter_mut())
        {
            let a = pixel_f32[3];
            let (r, g, b) = if a > 1.0 / 1024.0 {
                let inv_a = 1.0 / a;
                (
                    pixel_f32[0] * inv_a,
                    pixel_f32[1] * inv_a,
                    pixel_f32[2] * inv_a,
                )
            } else {
                (0.0, 0.0, 0.0)
            };
            pixel_u8[0] = linear_srgb::default::linear_to_srgb_u8(r);
            pixel_u8[1] = linear_srgb::default::linear_to_srgb_u8(g);
            pixel_u8[2] = linear_srgb::default::linear_to_srgb_u8(b);
            pixel_u8[3] = (a * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        }
    } else {
        for (pixel_f32, pixel_u8) in src.chunks_exact(ch).zip(dst.chunks_exact_mut(ch)) {
            for i in 0..ch {
                pixel_u8[i] = linear_srgb::default::linear_to_srgb_u8(pixel_f32[i]);
            }
        }
    }
}

/// Blit an image onto a canvas at the given placement offset.
///
/// Handles negative placement (content extends past top-left) and clipping.
#[allow(clippy::too_many_arguments)]
pub fn place_on_canvas(
    canvas: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    image: &[u8],
    img_w: u32,
    img_h: u32,
    px: i32,
    py: i32,
    ch: usize,
) {
    let canvas_stride = canvas_w as usize * ch;
    let img_stride = img_w as usize * ch;

    // Source region (clipped to canvas bounds)
    let src_x0 = if px < 0 { (-px) as u32 } else { 0 };
    let src_y0 = if py < 0 { (-py) as u32 } else { 0 };

    let dst_x0 = px.max(0) as u32;
    let dst_y0 = py.max(0) as u32;

    let copy_w = img_w
        .saturating_sub(src_x0)
        .min(canvas_w.saturating_sub(dst_x0));
    let copy_h = img_h
        .saturating_sub(src_y0)
        .min(canvas_h.saturating_sub(dst_y0));

    if copy_w == 0 || copy_h == 0 {
        return;
    }

    let copy_bytes = copy_w as usize * ch;

    for row in 0..copy_h as usize {
        let src_off = (src_y0 as usize + row) * img_stride + src_x0 as usize * ch;
        let dst_off = (dst_y0 as usize + row) * canvas_stride + dst_x0 as usize * ch;
        canvas[dst_off..dst_off + copy_bytes]
            .copy_from_slice(&image[src_off..src_off + copy_bytes]);
    }
}

/// Replicate right and bottom edges for MCU alignment padding.
///
/// For content rows: replicate the rightmost content pixel across extension columns.
/// Then copy the last full row (already right-extended) into all rows below.
pub fn replicate_edges(
    buf: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    content_w: u32,
    content_h: u32,
    ch: usize,
) {
    if content_w >= canvas_w && content_h >= canvas_h {
        return; // nothing to replicate
    }

    let stride = canvas_w as usize * ch;

    // Right-extend: for each content row, replicate last content pixel
    if content_w < canvas_w {
        for row in 0..content_h.min(canvas_h) as usize {
            let last_pixel_off = row * stride + (content_w as usize - 1) * ch;
            // Copy the last content pixel to a temp buffer
            let mut pixel = [0u8; 16]; // max 4 channels * 4 bytes, but we're u8 so max 4
            pixel[..ch].copy_from_slice(&buf[last_pixel_off..last_pixel_off + ch]);
            // Fill extension columns
            for x in content_w as usize..canvas_w as usize {
                let off = row * stride + x * ch;
                buf[off..off + ch].copy_from_slice(&pixel[..ch]);
            }
        }
    }

    // Bottom-extend: copy the last content row (already right-extended) to all rows below
    if content_h < canvas_h {
        let last_row = (content_h as usize - 1) * stride;
        for row in content_h as usize..canvas_h as usize {
            let dst = row * stride;
            buf.copy_within(last_row..last_row + stride, dst);
        }
    }
}

// ─── LayoutPlan → ResizeConfig / StreamingResize helpers ─────────────

/// Build a [`ResizeConfig`] from a [`LayoutPlan`] with crop and padding.
///
/// Converts the plan's trim (→ [`zenresize::SourceRegion`]), resize target,
/// and canvas placement (→ [`zenresize::Padding`]) into a single config
/// suitable for [`zenresize::StreamingResize`] or [`zenresize::Resizer`].
///
/// When the plan has a non-identity orientation, the resize and padding
/// dimensions are pre-inverted so that a post-resize orientation transform
/// produces the correct final dimensions, and each margin of the oriented
/// canvas is padded on the side the orientation turns onto it. Use
/// [`streaming_from_plan()`] which automatically applies the orientation via
/// [`zenresize::OrientOutput`].
///
/// **Edge replication** (`content_size`) is not handled — call
/// [`replicate_edges()`] on the final output if needed.
///
/// # Arguments
///
/// * `decoder_width`, `decoder_height` — Dimensions of the decoder output
///   (before trim/orient/resize).
/// * `plan` — The finalized layout plan.
/// * `desc` — Pixel format for both input and output.
/// * `filter` — Resampling filter.
pub fn config_from_plan(
    decoder_width: u32,
    decoder_height: u32,
    plan: &LayoutPlan,
    desc: PixelFormat,
    filter: Filter,
) -> zenresize::ResizeConfig {
    let orient = plan.remaining_orientation;
    let swaps = orient.swaps_axes();

    let (trim_x, trim_y, trim_w, trim_h) = if let Some(trim) = plan.trim {
        (trim.x, trim.y, trim.width, trim.height)
    } else {
        (0, 0, decoder_width, decoder_height)
    };

    // resize_to is in post-orientation space. For streaming (resize→orient),
    // we need pre-orientation dimensions: swap if the orientation swaps axes.
    let (rw, rh) = if swaps {
        (plan.resize_to.height, plan.resize_to.width)
    } else {
        (plan.resize_to.width, plan.resize_to.height)
    };

    let mut builder = zenresize::ResizeConfig::builder(decoder_width, decoder_height, rw, rh)
        .filter(filter)
        .format(desc.clone());

    // Source region from trim (always in decoder/source coords — no swap needed)
    if plan.trim.is_some() {
        builder = builder.crop(trim_x, trim_y, trim_w, trim_h);
    }

    // Padding from canvas placement. Canvas and placement are
    // post-orientation, but the resizer pads before it orients: each margin
    // of the oriented canvas is padded on the side the orientation turns
    // onto it (a flip mirrors it, a quarter turn moves it to the adjacent
    // side).
    let (px, py) = plan.placement;
    let needs_canvas = plan.canvas.width != plan.resize_to.width
        || plan.canvas.height != plan.resize_to.height
        || px != 0
        || py != 0;
    if needs_canvas {
        let left = px.max(0) as u32;
        let top = py.max(0) as u32;
        let right = plan
            .canvas
            .width
            .saturating_sub(plan.resize_to.width.saturating_add(left));
        let bottom = plan
            .canvas
            .height
            .saturating_sub(plan.resize_to.height.saturating_add(top));
        let (pad_left, pad_top, pad_right, pad_bottom) = match orient {
            Orientation::FlipH => (right, top, left, bottom),
            Orientation::Rotate180 => (right, bottom, left, top),
            Orientation::FlipV => (left, bottom, right, top),
            Orientation::Transpose => (top, left, bottom, right),
            Orientation::Rotate90 => (top, right, bottom, left),
            Orientation::Transverse => (bottom, right, top, left),
            Orientation::Rotate270 => (bottom, left, top, right),
            _ => (left, top, right, bottom),
        };

        let color = canvas_color_to_f32(&plan.canvas_color, desc);
        builder = builder
            .padding(pad_top, pad_right, pad_bottom, pad_left)
            .padding_color(color);
    }

    builder.build()
}

/// Create a [`zenresize::StreamingResize`] from a [`LayoutPlan`].
///
/// Handles all layout operations including orientation. Non-identity
/// orientations are applied as a post-resize transform — the streaming
/// resizer buffers output internally for non-row-local transforms.
///
/// See [`config_from_plan()`] for details on geometry mapping.
///
/// # Example
///
/// ```ignore
/// let plan = ideal.finalize(&request, &offer);
/// let mut stream = streaming_from_plan(w, h, &plan, desc, filter);
/// for y in 0..h {
///     stream.push_row(&rows[y]).unwrap();
///     while let Some(out) = stream.next_output_row() {
///         encoder.write_row(out);
///     }
/// }
/// stream.finish();
/// while let Some(out) = stream.next_output_row() {
///     encoder.write_row(out);
/// }
/// ```
pub fn streaming_from_plan(
    decoder_width: u32,
    decoder_height: u32,
    plan: &LayoutPlan,
    desc: PixelFormat,
    filter: Filter,
) -> zenresize::StreamingResize {
    streaming_from_plan_batched(decoder_width, decoder_height, plan, desc, filter, 1)
}

/// Like [`streaming_from_plan()`] but with a batch hint for the ring buffer.
///
/// Use this when you'll push multiple rows at once via [`StreamingResize::push_rows()`].
/// The batch hint sizes the ring buffer to accommodate that many rows per push
/// without overflow.
pub fn streaming_from_plan_batched(
    decoder_width: u32,
    decoder_height: u32,
    plan: &LayoutPlan,
    desc: PixelFormat,
    filter: Filter,
    batch_hint: u32,
) -> zenresize::StreamingResize {
    let config = config_from_plan(decoder_width, decoder_height, plan, desc, filter);
    let orient = orient_from(plan.remaining_orientation);
    zenresize::StreamingResize::with_batch_hint(&config, batch_hint).with_orientation(orient)
}

/// Convert a [`CanvasColor`] to `[f32; 4]` in the output's color space (0.0–1.0).
pub(crate) fn canvas_color_to_f32(color: &CanvasColor, desc: PixelFormat) -> [f32; 4] {
    match color {
        CanvasColor::Transparent => [0.0, 0.0, 0.0, 0.0],
        CanvasColor::Srgb { r, g, b, a } => [
            *r as f32 / 255.0,
            *g as f32 / 255.0,
            *b as f32 / 255.0,
            *a as f32 / 255.0,
        ],
        CanvasColor::Linear { r, g, b, a } => {
            // Convert linear to output space
            if crate::format::format_transfer(&desc) == crate::Transfer::Linear {
                [*r, *g, *b, *a]
            } else {
                // Linear → sRGB (0.0–1.0 range)
                [
                    linear_srgb::default::linear_to_srgb_u8(*r) as f32 / 255.0,
                    linear_srgb::default::linear_to_srgb_u8(*g) as f32 / 255.0,
                    linear_srgb::default::linear_to_srgb_u8(*b) as f32 / 255.0,
                    *a,
                ]
            }
        }
        _ => [0.0, 0.0, 0.0, 0.0],
    }
}

#[cfg(test)]
mod tests;

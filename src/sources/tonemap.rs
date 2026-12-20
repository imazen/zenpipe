//! Streaming HDR/scene-referred -> SDR display tone-mapping [`Source`].
//!
//! Applies any [`zencodecs::engine::ToneMap`] (`BT.2408`, `BT.2446A/B/C`,
//! `Mobius`, `FilmicSpline`, `AgX` Default/Punchy/Golden/Custom CDL, `ACES AP1`,
//! `Hable`, `Narkowicz`, `Clamp`) strip-by-strip without full-frame materialization.

use alloc::boxed::Box;
use alloc::vec::Vec;
use whereat::at;

use crate::Source;
use crate::error::PipeError;
use crate::format::PixelFormat;
use crate::strip::Strip;
use zenpixels::{AlphaMode, ColorSpace, PixelBuf, Primaries, SampleLayout, SignalRange, Transfer};
use zenpixels_convert::{ColorServices, RowPlan};

/// Streaming tone-mapping source wrapping an upstream [`Source`].
///
/// For HDR (`PQ`/`HLG`) inputs, compiles a single streaming [`RowPlan`] once
/// and converts row-by-row in O(strip) memory. For linear-float or SDR inputs,
/// applies the pointwise curve strip-by-strip via
/// [`zencodecs::tonemap_agx::render_view_with_tonemap`].
pub struct ToneMapSource {
    upstream: Box<dyn Source>,
    render: zencodecs::engine::ToneMap,
    out_format: PixelFormat,
    row_plan: Option<RowPlan>,
    out_buf: Vec<u8>,
    width: u32,
    height: u32,
}

impl ToneMapSource {
    /// Wrap `upstream` in a streaming tone-mapping source.
    pub fn new(
        upstream: Box<dyn Source>,
        render: zencodecs::engine::ToneMap,
    ) -> crate::PipeResult<Self> {
        let src_fmt = upstream.format();
        let cs = ColorServices::default();
        let (out_format, row_plan) = if src_fmt.color().is_hdr() {
            let (fmt, plan) =
                zencodecs::tonemap_agx::build_hdr_to_sdr_row_plan(&src_fmt, &render, None, &cs)
                    .map_err(|e| at!(PipeError::Op(alloc::format!("ToneMapSource: {e}"))))?;
            (fmt, Some(plan))
        } else {
            let has_alpha = src_fmt.layout().order().has_alpha_slot();
            let layout = if has_alpha {
                SampleLayout::RGBA8
            } else {
                SampleLayout::RGB8
            };
            let alpha = if has_alpha {
                match src_fmt.color().alpha() {
                    AlphaMode::None => AlphaMode::Opaque,
                    AlphaMode::Premultiplied => AlphaMode::Straight,
                    other => other,
                }
            } else {
                AlphaMode::None
            };
            let primaries = match render.target_primaries {
                Primaries::Unknown => Primaries::Bt709,
                p => p,
            };
            let fmt = PixelFormat::new(
                layout,
                ColorSpace::rgb(primaries, Transfer::Srgb, SignalRange::Full, alpha, None),
            )
            .map_err(|e| at!(PipeError::Op(alloc::format!("ToneMapSource format: {e}"))))?;
            (fmt, None)
        };
        let width = upstream.width();
        let height = upstream.height();
        Ok(Self {
            upstream,
            render,
            out_format,
            row_plan,
            out_buf: Vec::new(),
            width,
            height,
        })
    }
}

impl Source for ToneMapSource {
    fn next(&mut self) -> crate::PipeResult<Option<Strip<'_>>> {
        use crate::strip::BufferResultExt as _;
        let Some(strip) = self.upstream.next()? else {
            return Ok(None);
        };
        let w = strip.width();
        let h = strip.height();
        if let Some(ref plan) = self.row_plan {
            let dst_bpp = self.out_format.layout().bytes_per_pixel();
            let dst_stride = (w as usize) * dst_bpp;
            let total = dst_stride * (h as usize);
            if self.out_buf.len() < total {
                self.out_buf.resize(total, 0);
            }
            for y in 0..h {
                let srow = strip.row(y);
                let d0 = (y as usize) * dst_stride;
                plan.convert_row(srow, &mut self.out_buf[d0..d0 + dst_stride], w)
                    .map_err(|e| at!(PipeError::Op(alloc::format!("ToneMapSource row: {e}"))))?;
            }
            let out_strip =
                Strip::from_bytes(&self.out_buf[..total], w, h, self.out_format.clone())
                    .pipe_err()?;
            Ok(Some(out_strip))
        } else {
            let cs = ColorServices::default();
            let rendered: PixelBuf =
                zencodecs::tonemap_agx::render_view_with_tonemap(strip, &self.render, &cs)
                    .map_err(|e| at!(PipeError::Op(alloc::format!("ToneMapSource strip: {e}"))))?;
            let bytes = rendered.into_vec().pipe_err()?;
            self.out_buf = bytes;
            let out_strip =
                Strip::from_bytes(&self.out_buf, w, h, self.out_format.clone()).pipe_err()?;
            Ok(Some(out_strip))
        }
    }

    fn width(&self) -> u32 {
        self.width
    }

    fn height(&self) -> u32 {
        self.height
    }

    fn format(&self) -> PixelFormat {
        self.out_format.clone()
    }
}

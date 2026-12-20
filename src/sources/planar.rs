//! Streaming [`Source`](crate::Source) adapter over planar video [`Frame`](zencodec_media::frame::Frame)s.
//!
//! Preserves the decoded video frame's true `Cicp` color primaries, transfer
//! characteristics, alpha presence, and sample precision (`U8` vs `U16`) rather
//! than coercing video frames to `RGBA8_SRGB`.

use whereat::at;
use zencodec_media::frame::Frame;
use zencodecs::engine::EffectiveRun;
use zenpixels::{
    AlphaMode, ChannelOrder, ColorSpace, PixelFormat, PlaneRole, Primaries, SampleLayout,
    SampleType, SignalRange, Transfer,
};

use crate::Source;
use crate::error::{PipeError, PipeResult};
use crate::sources::MaterializedSource;
use crate::strip::Strip;

/// Derive the native full-range packed [`PixelFormat`] that preserves a decoded
/// planar video [`Frame`]'s true CICP primaries, transfer, alpha, and bit depth.
#[must_use]
pub fn frame_native_pixel_format(frame: &Frame) -> PixelFormat {
    let interp = frame.interpretation();
    let mut has_alpha = false;
    let mut max_sample = SampleType::U8;
    for plane in interp.layout.planes() {
        if plane.role() == PlaneRole::Alpha {
            has_alpha = true;
        }
        if matches!(
            plane.sample(),
            SampleType::U16 | SampleType::F16 | SampleType::F32
        ) {
            max_sample = SampleType::U16;
        }
    }
    let order = if has_alpha {
        ChannelOrder::Rgba
    } else {
        ChannelOrder::Rgb
    };
    let alpha = if has_alpha {
        AlphaMode::Straight
    } else {
        AlphaMode::None
    };
    let (primaries, transfer) = match interp.color.resolved {
        Some(cicp) => {
            let p = Primaries::from_cicp(cicp.color_primaries).unwrap_or(Primaries::Bt709);
            let t = Transfer::from_cicp(cicp.transfer_characteristics).unwrap_or(Transfer::Srgb);
            // Treat standard BT.709 8-bit SDR frames as sRGB/BT.709 so downstream
            // encoders/resizers stay in fast native paths without precision loss.
            let t = match t {
                Transfer::Unknown => Transfer::Srgb,
                other => other,
            };
            (p, t)
        }
        None => (Primaries::Bt709, Transfer::Srgb),
    };
    let layout = SampleLayout::new(max_sample, order);
    let color = ColorSpace::rgb(primaries, transfer, SignalRange::Full, alpha, None);
    PixelFormat::new(layout, color).unwrap_or(if has_alpha {
        PixelFormat::RGBA8_SRGB
    } else {
        PixelFormat::RGB8_SRGB
    })
}

/// Strip [`Source`] backed by one decoded planar video [`Frame`].
///
/// Renders planar YCbCr/RGB planes through `zencodec_render::media::VideoRenderPlan`
/// into the frame's native packed [`PixelFormat`] (preserving CICP primaries,
/// transfer, and bit depth) and emits rows in streaming strips.
pub struct PlanarStripSource {
    inner: MaterializedSource,
}

impl PlanarStripSource {
    /// Construct a [`PlanarStripSource`] for `frame` using its native color space
    /// and precision (`frame_native_pixel_format`), yielding `strip_height`-row strips.
    pub fn from_frame(frame: &Frame, eff: &EffectiveRun, strip_height: u32) -> PipeResult<Self> {
        let fmt = frame_native_pixel_format(frame);
        Self::from_frame_with_format(frame, fmt, eff, strip_height)
    }

    /// Construct a [`PlanarStripSource`] rendering `frame` into an explicit packed
    /// `output_format`, yielding `strip_height`-row strips.
    pub fn from_frame_with_format(
        frame: &Frame,
        output_format: PixelFormat,
        eff: &EffectiveRun,
        strip_height: u32,
    ) -> PipeResult<Self> {
        let buf = zencodecs::media::pump::render_frame_to_pixel_buf(frame, output_format, eff)
            .map_err(|e| {
                at!(PipeError::Op(alloc::format!(
                    "planar frame render failed: {e}"
                )))
            })?;
        let inner = MaterializedSource::from_pixel_buf(buf)?.with_strip_height(strip_height.max(1));
        Ok(Self { inner })
    }
}

impl Source for PlanarStripSource {
    fn next(&mut self) -> PipeResult<Option<Strip<'_>>> {
        self.inner.next()
    }

    fn width(&self) -> u32 {
        self.inner.width()
    }

    fn height(&self) -> u32 {
        self.inner.height()
    }

    fn format(&self) -> PixelFormat {
        self.inner.format()
    }

    fn color_origin(&self) -> Option<zenpixels::ColorOrigin> {
        self.inner.color_origin()
    }
}

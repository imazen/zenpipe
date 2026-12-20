//! Full `zentone 0.3` + custom AgX display rendering over `zenpixels-convert`.
//!
//! Bridges every [`ToneMapMethod`](crate::engine::ToneMapMethod) — including
//! ITU broadcast curves (`BT.2408`, `BT.2446A/B/C`), display-referred
//! `Mobius`, `FilmicSpline`, Blender `AgX` (`Default`, `Punchy`, `Golden`),
//! custom ASC-CDL-graded [`AgxCustomLook`], `ACES AP1`, `Hable`, `Narkowicz`,
//! and `Clamp` — into [`zenpixels_convert::ConvertPolicy`], [`PixelPlan`], and
//! [`RowPlan`].

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;

use whereat::{At, at};
use zenpixels::{
    AlphaMode, ChannelOrder, ColorSpace, DiffuseWhite, HlgRendering, Nits, PeakSource, PixelBuf,
    PixelFormat, PixelView, Primaries, SampleLayout, SampleType, SignalRange, Transfer,
};
use zenpixels_convert::tonemap::{
    PreparedMapper, Requirements, StripMapper, ToneMapContext, ToneMapper,
};
use zenpixels_convert::{ColorServices, ConvertError, ConvertPolicy, GamutPolicy, PixelPlan};
use zentone::{
    AgxLook, Bt2408, Bt2446B, Bt2446C, DEFAULT_MOBIUS_KNEE, FilmicSpline, Mobius, ToneMap,
    ToneMapCurve,
};

use crate::engine::{
    AgxCustomLook, EngineError, EngineResult, Failure, GamutMode, Stage, ToneMap as ToneMapSpec,
    ToneMapMethod,
};

const AGX_MIN_EV: f32 = -12.473_93;
const AGX_MAX_EV: f32 = 4.026_069;
const AGX_RECIP_EV: f32 = 1.0 / (AGX_MAX_EV - AGX_MIN_EV);

#[inline]
fn agx_contrast_poly(x: f32) -> f32 {
    let u = x - 0.5;
    let u2 = u * u;
    let u4 = u2 * u2;
    let u6 = u4 * u2;
    let w0 = 0.294_219_17 + 1.796_245_8 * u;
    let w1 = 2.460_932_5 - 5.508_311_7 * u;
    let w2 = -10.508_557 + 13.853_117 * u;
    let w3 = 15.829_216 - 18.239_342 * u;
    (w0 + w1 * u2 + w2 * u4 + w3 * u6).max(0.0)
}

#[inline]
fn pow_pos(v: f32, p: f32) -> f32 {
    if v <= 0.0 || !v.is_finite() {
        0.0
    } else if (p - 1.0).abs() < 1e-6 {
        v
    } else {
        libm::powf(v, p)
    }
}

/// Custom Blender AgX + ASC CDL display mapper anchored to a [`DiffuseWhite`].
///
/// Operates in scene-linear BT.709 light (`1.0 = diffuse_white`), applying
/// pre-exposure (`2^exposure_ev`), Blender AgX inset matrix, log2 normalization
/// over `[-12.47393, +4.026069]` EV, re-centered 6th-degree contrast spline,
/// full ASC CDL `(c * slope + offset)^power` + BT.709 luma saturation, AgX
/// outset matrix, `[0, 1]` clamp, and `2.2` display EOTF -> display-linear RGB.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnchoredAgxCustom {
    /// Custom AgX + ASC CDL look parameters.
    pub look: AgxCustomLook,
    /// Diffuse white anchor (`1.0` in curve coordinates).
    pub diffuse_white: DiffuseWhite,
}

impl AnchoredAgxCustom {
    /// Construct a custom AgX mapper with explicit look and diffuse white.
    #[must_use]
    pub const fn new(look: AgxCustomLook, diffuse_white: DiffuseWhite) -> Self {
        Self {
            look,
            diffuse_white,
        }
    }

    #[inline]
    fn eval_rgb(&self, rgb: [f32; 3], scale: f32) -> [f32; 3] {
        let exp_scale = scale * libm::exp2f(self.look.exposure_ev);
        let r = if rgb[0].is_finite() {
            (rgb[0] * exp_scale).max(0.0)
        } else {
            0.0
        };
        let g = if rgb[1].is_finite() {
            (rgb[1] * exp_scale).max(0.0)
        } else {
            0.0
        };
        let b = if rgb[2].is_finite() {
            (rgb[2] * exp_scale).max(0.0)
        } else {
            0.0
        };

        // Blender AgX OCIO inset matrix (row-major, rows sum to 1.0).
        let z0r = 0.856_627_15 * r + 0.095_121_24 * g + 0.048_251_606 * b;
        let z0g = 0.137_318_97 * r + 0.761_242 * g + 0.101_439_04 * b;
        let z0b = 0.111_898_21 * r + 0.076_799_42 * g + 0.811_302_36 * b;

        let z2r =
            (libm::log2f(z0r.max(1e-10)).clamp(AGX_MIN_EV, AGX_MAX_EV) - AGX_MIN_EV) * AGX_RECIP_EV;
        let z2g =
            (libm::log2f(z0g.max(1e-10)).clamp(AGX_MIN_EV, AGX_MAX_EV) - AGX_MIN_EV) * AGX_RECIP_EV;
        let z2b =
            (libm::log2f(z0b.max(1e-10)).clamp(AGX_MIN_EV, AGX_MAX_EV) - AGX_MIN_EV) * AGX_RECIP_EV;

        let cr = agx_contrast_poly(z2r);
        let cg = agx_contrast_poly(z2g);
        let cb = agx_contrast_poly(z2b);

        // ASC CDL in AgX log-contrast space: ((c * slope + offset).max(0))^power.
        let zr = pow_pos(
            (cr * self.look.slope[0] + self.look.offset[0]).max(0.0),
            self.look.power[0],
        );
        let zg = pow_pos(
            (cg * self.look.slope[1] + self.look.offset[1]).max(0.0),
            self.look.power[1],
        );
        let zb = pow_pos(
            (cb * self.look.slope[2] + self.look.offset[2]).max(0.0),
            self.look.power[2],
        );

        let luma = 0.2126 * zr + 0.7152 * zg + 0.0722 * zb;
        let sat = self.look.saturation;
        let lr = sat * (zr - luma) + luma;
        let lg = sat * (zg - luma) + luma;
        let lb = sat * (zb - luma) + luma;

        // Blender AgX outset matrix + clamp [0, 1] + 2.2 display EOTF -> display-linear.
        let or = (1.197_441_1 * lr - 0.144_261_51 * lg - 0.053_179_564 * lb).clamp(0.0, 1.0);
        let og = (-0.196_474_63 * lr + 1.354_095_1 * lg - 0.157_620_5 * lb).clamp(0.0, 1.0);
        let ob = (-0.146_557_42 * lr - 0.108_284_06 * lg + 1.254_841_5 * lb).clamp(0.0, 1.0);

        [pow_pos(or, 2.2), pow_pos(og, 2.2), pow_pos(ob, 2.2)]
    }
}

impl ToneMap for AnchoredAgxCustom {
    #[inline]
    fn map_rgb(&self, rgb: [f32; 3]) -> [f32; 3] {
        self.eval_rgb(rgb, 1.0)
    }

    #[inline]
    fn map_strip(&self, strip: &mut [[f32; 3]]) {
        for px in strip.iter_mut() {
            *px = self.eval_rgb(*px, 1.0);
        }
    }
}

#[derive(Debug)]
struct AgxCustomExecutor {
    mapper: AnchoredAgxCustom,
    in_scale: f32,
}

impl StripMapper for AgxCustomExecutor {
    fn map_strip(&self, input: &[f32], output: &mut [f32]) {
        let (in_px, _) = input.as_chunks::<3>();
        let (out_px, _) = output.as_chunks_mut::<3>();
        for (dst, &src) in out_px.iter_mut().zip(in_px.iter()) {
            *dst = self.mapper.eval_rgb(src, self.in_scale);
        }
    }
}

impl ToneMapper for AnchoredAgxCustom {
    fn requirements(&self) -> Requirements {
        Requirements::NONE
    }

    fn prepare(
        &self,
        ctx: &ToneMapContext,
        pulse: Option<&dyn zencodec::Pulse>,
    ) -> Result<PreparedMapper, At<ConvertError>> {
        if let Some(p) = pulse {
            p.check().map_err(|r| at!(ConvertError::Cancelled(r)))?;
        }
        let in_scale = if ctx.source_peak_nits.is_finite() && ctx.source_peak_nits > 0.0 {
            ctx.source_peak_nits / self.diffuse_white.nits()
        } else {
            1.0
        };
        Ok(PreparedMapper::Streaming(Box::new(AgxCustomExecutor {
            mapper: *self,
            in_scale,
        })))
    }

    fn name(&self) -> &'static str {
        "agx-custom"
    }

    fn working_primaries_for(&self, _target: Primaries) -> Primaries {
        Primaries::Bt709
    }

    fn baked_peaks(&self) -> Option<(f32, f32)> {
        None
    }
}

/// Construct a [`zenpixels_convert::tonemap::ToneMapper`] for any [`ToneMapSpec`].
#[must_use]
pub fn build_tone_mapper(render: &ToneMapSpec) -> Arc<dyn ToneMapper> {
    match render.method {
        ToneMapMethod::Bt2408 => Arc::new(Bt2408::pipeline_managed()),
        ToneMapMethod::Bt2446A => Arc::new(zenpixels_convert::tonemap::Bt2446A::pipeline_managed()),
        ToneMapMethod::Bt2446B => Arc::new(Bt2446B::pipeline_managed()),
        ToneMapMethod::Bt2446C => Arc::new(Bt2446C::pipeline_managed()),
        ToneMapMethod::Mobius => Arc::new(Mobius::pipeline_managed(DEFAULT_MOBIUS_KNEE)),
        ToneMapMethod::FilmicSpline => {
            Arc::new(FilmicSpline::pipeline_managed().with_diffuse_white(render.white))
        }
        ToneMapMethod::AgxDefault => {
            Arc::new(ToneMapCurve::Agx(AgxLook::Default).with_diffuse_white(render.white))
        }
        ToneMapMethod::AgxPunchy => {
            Arc::new(ToneMapCurve::Agx(AgxLook::Punchy).with_diffuse_white(render.white))
        }
        ToneMapMethod::AgxGolden => {
            Arc::new(ToneMapCurve::Agx(AgxLook::Golden).with_diffuse_white(render.white))
        }
        ToneMapMethod::AgxCustom => Arc::new(AnchoredAgxCustom::new(
            render.agx_custom.unwrap_or_default(),
            render.white,
        )),
        ToneMapMethod::AcesAp1 => Arc::new(ToneMapCurve::AcesAp1.with_diffuse_white(render.white)),
        ToneMapMethod::HableFilmic => {
            Arc::new(ToneMapCurve::HableFilmic.with_diffuse_white(render.white))
        }
        ToneMapMethod::Narkowicz => {
            Arc::new(ToneMapCurve::Narkowicz.with_diffuse_white(render.white))
        }
        ToneMapMethod::Clamp => Arc::new(ToneMapCurve::Clamp.with_diffuse_white(render.white)),
    }
}

fn target_srgb_format(
    src_fmt: &PixelFormat,
    target_primaries: Primaries,
) -> EngineResult<PixelFormat> {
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
    let cs = ColorSpace::rgb(
        target_primaries,
        Transfer::Srgb,
        SignalRange::Full,
        alpha,
        None,
    );
    PixelFormat::new(layout, cs).map_err(|e| {
        at!(EngineError::simple(
            Stage::Prepare,
            Failure::InvalidRequest,
            "invalid tone-map target pixel format",
        )
        .with_cause(e))
    })
}

fn gamut_policy_for(mode: GamutMode) -> GamutPolicy {
    match mode {
        GamutMode::Clip => GamutPolicy::Clip,
        GamutMode::Preserve | GamutMode::Compress => GamutPolicy::SoftCompress,
    }
}

/// Apply any [`ToneMapSpec`] directly to a slice of linear-light RGB triplets
/// where `1.0` equals `render.white` (diffuse white) for scene-referred curves
/// and peak-aware curves use `(source_peak_nits, render.target_peak)`.
fn apply_curve_direct(render: &ToneMapSpec, source_peak_nits: f32, pixels: &mut [[f32; 3]]) {
    let src_peak = Nits::new_positive(source_peak_nits.max(render.target_peak.nits() + 1.0))
        .unwrap_or_else(|| Nits::new_positive_or_panic(1000.0));
    let dst_peak = render.target_peak;
    let white_nits = render.white.nits();
    match render.method {
        ToneMapMethod::Bt2408 => {
            // Bt2408::map_strip expects linear RGB where 1.0 = diffuse white (or peak-scaled).
            // Bt2408::new(src, dst) operates in relative-to-dst or absolute nits; scale by white_nits / dst_peak.
            let curve = Bt2408::new(src_peak, dst_peak);
            let scale = white_nits / dst_peak.nits();
            if (scale - 1.0).abs() > 1e-5 {
                for p in pixels.iter_mut() {
                    p[0] *= scale;
                    p[1] *= scale;
                    p[2] *= scale;
                }
            }
            curve.map_strip(pixels);
        }
        ToneMapMethod::Bt2446A => {
            let curve = zenpixels_convert::tonemap::Bt2446A::with_peaks(src_peak, dst_peak);
            let norm = white_nits / src_peak.nits();
            for p in pixels.iter_mut() {
                p[0] = (p[0] * norm).max(0.0);
                p[1] = (p[1] * norm).max(0.0);
                p[2] = (p[2] * norm).max(0.0);
            }
            curve.map_strip_bt2020_peak_normalized(pixels);
        }
        ToneMapMethod::Bt2446B => {
            let curve = Bt2446B::new(src_peak, dst_peak);
            let norm = white_nits / dst_peak.nits();
            if (norm - 1.0).abs() > 1e-5 {
                for p in pixels.iter_mut() {
                    p[0] *= norm;
                    p[1] *= norm;
                    p[2] *= norm;
                }
            }
            curve.map_strip(pixels);
        }
        ToneMapMethod::Bt2446C => {
            let curve = Bt2446C::new(src_peak, dst_peak);
            let norm = white_nits / dst_peak.nits();
            if (norm - 1.0).abs() > 1e-5 {
                for p in pixels.iter_mut() {
                    p[0] *= norm;
                    p[1] *= norm;
                    p[2] *= norm;
                }
            }
            curve.map_strip(pixels);
        }
        ToneMapMethod::Mobius => {
            let curve = Mobius::new(src_peak.nits() / dst_peak.nits(), DEFAULT_MOBIUS_KNEE);
            let norm = white_nits / dst_peak.nits();
            if (norm - 1.0).abs() > 1e-5 {
                for p in pixels.iter_mut() {
                    p[0] *= norm;
                    p[1] *= norm;
                    p[2] *= norm;
                }
            }
            curve.map_strip(pixels);
        }
        ToneMapMethod::FilmicSpline => {
            let curve = FilmicSpline::for_peaks(src_peak, render.white);
            curve.map_strip(pixels);
        }
        ToneMapMethod::AgxDefault => ToneMapCurve::Agx(AgxLook::Default).map_strip(pixels),
        ToneMapMethod::AgxPunchy => ToneMapCurve::Agx(AgxLook::Punchy).map_strip(pixels),
        ToneMapMethod::AgxGolden => ToneMapCurve::Agx(AgxLook::Golden).map_strip(pixels),
        ToneMapMethod::AgxCustom => {
            let curve = AnchoredAgxCustom::new(render.agx_custom.unwrap_or_default(), render.white);
            curve.map_strip(pixels);
        }
        ToneMapMethod::AcesAp1 => ToneMapCurve::AcesAp1.map_strip(pixels),
        ToneMapMethod::HableFilmic => ToneMapCurve::HableFilmic.map_strip(pixels),
        ToneMapMethod::Narkowicz => ToneMapCurve::Narkowicz.map_strip(pixels),
        ToneMapMethod::Clamp => ToneMapCurve::Clamp.map_strip(pixels),
    }
}

/// Apply any [`ToneMapSpec`] (`BT.2408`, `BT.2446A/B/C`, `Mobius`, `FilmicSpline`,
/// `AgX` default/punchy/golden/custom, `ACES AP1`, `Hable`, `Narkowicz`, `Clamp`)
/// to an arbitrary HDR (`PQ`/`HLG`), scene-linear (`Linear` F32), or SDR [`PixelView`].
pub fn render_view_with_tonemap(
    view: PixelView<'_>,
    render: &ToneMapSpec,
    color_services: &ColorServices,
) -> EngineResult<PixelBuf> {
    if let Some(custom) = render.agx_custom
        && !custom.validate()
    {
        return Err(at!(EngineError::simple(
            Stage::Admit,
            Failure::InvalidRequest,
            "invalid AgxCustomLook parameters (must be finite, slope >= 0, power > 0, saturation >= 0)",
        )));
    }
    let dst_fmt = target_srgb_format(view.format(), render.target_primaries)?;
    let mapper = build_tone_mapper(render);
    let policy = ConvertPolicy::display_sdr(render.white, render.target_peak)
        .with_accelerators(crate::DEFAULT_ACCELERATORS)
        .with_color_services(color_services)
        .with_gamut(gamut_policy_for(render.gamut))
        .with_hlg_rendering(render.hlg.unwrap_or(HlgRendering::REFERENCE_1000_NIT))
        .with_tone_mapper(Arc::clone(&mapper));

    if view.format().color().is_hdr() {
        match PixelPlan::convert_with_peak(&view, dst_fmt.clone(), &policy, render.source_peak) {
            Ok(out) => return Ok(out),
            Err(e)
                if matches!(e.error(), ConvertError::MissingDeclaredPeak)
                    && render.source_peak == PeakSource::Declared =>
            {
                // Follow ITU-R BT.2408 / zencodecs::tonemap 1000-nit fallback when
                // an HDR buffer lacks embedded MaxCLL / mastering-display peak.
                return PixelPlan::convert_with_peak(
                    &view,
                    dst_fmt,
                    &policy,
                    PeakSource::Fixed(Nits::new_positive_or_panic(1000.0)),
                )
                .map_err(|e2| {
                    at!(EngineError::simple(
                        Stage::Execute,
                        Failure::UnsupportedEffect,
                        "HDR tone-map execution failed (1000-nit fallback)",
                    )
                    .with_cause(e2))
                });
            }
            Err(e) => {
                return Err(at!(EngineError::simple(
                    Stage::Execute,
                    Failure::UnsupportedEffect,
                    "HDR tone-map execution failed",
                )
                .with_cause(e)));
            }
        }
    }

    // Scene-linear (e.g. reconstructed UltraHDR F32) or SDR input: convert into
    // working linear F32 primaries, apply the chosen tone-mapper directly, and
    // encode to display sRGB / P3 / BT.2020 with gamut mapping.
    let work_primaries = mapper.working_primaries_for(render.target_primaries);
    let has_alpha = view.format().layout().order().has_alpha_slot();
    let lin_layout = if has_alpha {
        SampleLayout::new(SampleType::F32, ChannelOrder::Rgba)
    } else {
        SampleLayout::new(SampleType::F32, ChannelOrder::Rgb)
    };
    let lin_alpha = if has_alpha {
        AlphaMode::Straight
    } else {
        AlphaMode::None
    };
    let lin_fmt = PixelFormat::new(
        lin_layout,
        ColorSpace::rgb(
            work_primaries,
            Transfer::Linear,
            SignalRange::Full,
            lin_alpha,
            Some(render.white),
        ),
    )
    .map_err(|e| {
        at!(EngineError::simple(
            Stage::Prepare,
            Failure::InvalidRequest,
            "failed to build linear tone-map working format",
        )
        .with_cause(e))
    })?;

    let to_lin_policy = ConvertPolicy::permissive()
        .with_accelerators(crate::DEFAULT_ACCELERATORS)
        .with_color_services(color_services);
    let mut lin_buf = PixelPlan::convert(&view, lin_fmt.clone(), &to_lin_policy).map_err(|e| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::UnsupportedEffect,
            "linear working-space conversion failed before tone-mapping",
        )
        .with_cause(e))
    })?;

    // Determine effective scene peak nits for peak-aware mappers on linear F32 buffers.
    let source_peak_nits = match render.source_peak {
        PeakSource::Fixed(n) => n.nits(),
        PeakSource::Measured => {
            let mut max_val = 1.0_f32;
            let v = lin_buf.as_view();
            let stride_ch = if has_alpha { 4 } else { 3 };
            for y in 0..v.height() {
                if let Ok(floats) = bytemuck::try_cast_slice::<u8, f32>(v.row(y)) {
                    for chunk in floats.chunks_exact(stride_ch) {
                        max_val = max_val.max(chunk[0]).max(chunk[1]).max(chunk[2]);
                    }
                }
            }
            (max_val * render.white.nits()).max(render.target_peak.nits())
        }
        PeakSource::Declared | _ => render.white.nits().max(render.target_peak.nits()),
    };

    let w = lin_buf.width() as usize;
    let h = lin_buf.height();
    let mut rgb_row = Vec::with_capacity(w);
    rgb_row.resize(w, [0.0_f32; 3]);

    {
        let mut vm = lin_buf.as_view_mut();
        for y in 0..h {
            let row_bytes = vm.row_mut(y);
            let floats: &mut [f32] = bytemuck::cast_slice_mut(row_bytes);
            if has_alpha {
                for x in 0..w {
                    rgb_row[x] = [floats[x * 4], floats[x * 4 + 1], floats[x * 4 + 2]];
                }
            } else {
                for x in 0..w {
                    rgb_row[x] = [floats[x * 3], floats[x * 3 + 1], floats[x * 3 + 2]];
                }
            }
            apply_curve_direct(render, source_peak_nits, &mut rgb_row);
            if has_alpha {
                for x in 0..w {
                    floats[x * 4] = rgb_row[x][0];
                    floats[x * 4 + 1] = rgb_row[x][1];
                    floats[x * 4 + 2] = rgb_row[x][2];
                }
            } else {
                for x in 0..w {
                    floats[x * 3] = rgb_row[x][0];
                    floats[x * 3 + 1] = rgb_row[x][1];
                    floats[x * 3 + 2] = rgb_row[x][2];
                }
            }
        }
    }

    let out_policy = ConvertPolicy::permissive()
        .with_accelerators(crate::DEFAULT_ACCELERATORS)
        .with_color_services(color_services)
        .with_gamut(gamut_policy_for(render.gamut));
    PixelPlan::convert(&lin_buf.as_view(), dst_fmt, &out_policy).map_err(|e| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::UnsupportedEffect,
            "display-encoding conversion after tone-mapping failed",
        )
        .with_cause(e))
    })
}

/// Build a streaming [`zenpixels_convert::RowPlan`] for HDR (`PQ`/`HLG`) -> SDR
/// strip-by-strip tone mapping without full-frame materialization.
pub fn build_hdr_to_sdr_row_plan(
    src_fmt: &PixelFormat,
    render: &ToneMapSpec,
    hdr_peak: Option<Nits>,
    color_services: &ColorServices,
) -> EngineResult<(PixelFormat, zenpixels_convert::RowPlan)> {
    if let Some(custom) = render.agx_custom
        && !custom.validate()
    {
        return Err(at!(EngineError::simple(
            Stage::Admit,
            Failure::InvalidRequest,
            "invalid AgxCustomLook parameters",
        )));
    }
    let dst_fmt = target_srgb_format(src_fmt, render.target_primaries)?;
    let mapper = build_tone_mapper(render);
    let policy = ConvertPolicy::display_sdr(render.white, render.target_peak)
        .with_accelerators(crate::DEFAULT_ACCELERATORS)
        .with_color_services(color_services)
        .with_gamut(gamut_policy_for(render.gamut))
        .with_hlg_rendering(render.hlg.unwrap_or(HlgRendering::REFERENCE_1000_NIT))
        .with_tone_mapper(mapper);
    let effective_peak = hdr_peak.or(match render.source_peak {
        PeakSource::Fixed(n) => Some(n),
        _ => Some(Nits::new_positive_or_panic(1000.0)),
    });
    let plan = zenpixels_convert::RowPlan::build(src_fmt, &dst_fmt, &policy, effective_peak)
        .map_err(|e| {
            at!(EngineError::simple(
                Stage::Prepare,
                Failure::UnsupportedEffect,
                "failed to build streaming HDR->SDR tone-map RowPlan",
            )
            .with_cause(e))
        })?;
    Ok((dst_fmt, plan))
}

/// Sample 129 EV stops (`-10.0 ..= +6.0`, step `0.125`) through `render` for
/// Neutral `[1,1,1]`, Saturated Red `[1,0.04,0.04]`, Green `[0.04,1,0.04]`, and
/// Blue `[0.04,0.04,1]`, returning sRGB-encoded `[0, 1]` values for UI plotting.
///
/// Each entry is `[ev, n_r, n_g, n_b, r_r, r_g, r_b, g_r, g_g, g_b, b_r, b_g, b_b]`.
#[must_use]
pub fn sample_response_curve(render: &ToneMapSpec) -> Vec<[f32; 13]> {
    let source_peak_nits = match render.source_peak {
        PeakSource::Fixed(n) => n.nits(),
        _ => 1000.0_f32.max(render.target_peak.nits()),
    };
    let bases = [
        [1.0_f32, 1.0, 1.0],
        [1.0, 0.04, 0.04],
        [0.04, 1.0, 0.04],
        [0.04, 0.04, 1.0],
    ];
    let mut out = Vec::with_capacity(129);
    let mut samples = [[0.0_f32; 3]; 4];
    for step in 0..=128 {
        let ev = -10.0 + (step as f32) * 0.125;
        let gain = libm::exp2f(ev);
        for (i, base) in bases.iter().enumerate() {
            samples[i] = [base[0] * gain, base[1] * gain, base[2] * gain];
        }
        apply_curve_direct(render, source_peak_nits, &mut samples);
        let mut row = [0.0_f32; 13];
        row[0] = ev;
        for (i, s) in samples.iter().enumerate() {
            row[1 + i * 3] = linear_srgb::default::linear_to_srgb(s[0].clamp(0.0, 1.0));
            row[2 + i * 3] = linear_srgb::default::linear_to_srgb(s[1].clamp(0.0, 1.0));
            row[3 + i * 3] = linear_srgb::default::linear_to_srgb(s[2].clamp(0.0, 1.0));
        }
        out.push(row);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agx_custom_default_matches_zentone_agx_default() {
        let custom = AnchoredAgxCustom::new(AgxCustomLook::default_agx(), DiffuseWhite::BT2408);
        for rgb in [
            [0.0, 0.0, 0.0],
            [0.18, 0.18, 0.18],
            [1.0, 0.5, 0.25],
            [8.0, 1.0, 0.2],
        ] {
            let a = custom.map_rgb(rgb);
            let b = ToneMapCurve::Agx(AgxLook::Default).map_rgb(rgb);
            for i in 0..3 {
                assert!(
                    (a[i] - b[i]).abs() < 1e-3,
                    "AgX custom default mismatch at {rgb:?}[{i}]: {a:?} vs {b:?}"
                );
            }
        }
    }

    #[test]
    fn agx_custom_desaturates_bright_red_highlight_toward_white() {
        let spec = ToneMapSpec::sdr(
            ToneMapMethod::AgxCustom,
            PeakSource::Fixed(Nits::new_positive_or_panic(4000.0)),
            DiffuseWhite::BT2408,
            Nits::new_positive_or_panic(203.0),
        )
        .unwrap()
        .with_agx_custom(AgxCustomLook::punchy());
        let curve = sample_response_curve(&spec);
        assert_eq!(curve.len(), 129);
        let top = curve.last().unwrap();
        // Saturated red at +6 EV (64x diffuse white) should roll smoothly toward white (G, B > 0.6)
        assert!(top[4] > 0.9, "red R at +6EV: {}", top[4]);
        assert!(
            top[5] > 0.55 && top[6] > 0.55,
            "AgX must desaturate extreme red highlight toward white, got {:?}",
            &top[4..7]
        );
    }
}

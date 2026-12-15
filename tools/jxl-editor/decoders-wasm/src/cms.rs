//! Color management for the independent decoder previews.

use jxl_oxide::{ColorManagementSystem, PreparedTransform, RenderingIntent};
use lcms::api::{ColorSpace, Format, Intent, Plan, PlanOptions, Profile, flags};
use std::error::Error;

type CmsError = Box<dyn Error + Send + Sync>;

pub(crate) fn apply_icc_to_srgb_rgba8(
    icc: &[u8],
    rgba: &mut [u8],
    is_cmyk: bool,
) -> Result<String, String> {
    let source = Profile::open(icc).map_err(|error| error.to_string())?;
    let (input_format, bits, label) = match (is_cmyk, source.color_space()) {
        (true, ColorSpace::Cmyk) => (Format::CMYK_8, 0, "external CMYK->sRGB"),
        (false, ColorSpace::Rgb) => (Format::RGBA_8, flags::COPY_ALPHA, "external ICC->sRGB"),
        (true, _) => return Err("CMYK samples require a CMYK ICC profile.".into()),
        (false, _) => return Ok("none (non-RGB/CMYK ICC)".into()),
    };
    let options = PlanOptions::new()
        .intent(Intent::Perceptual)
        .flags(flags::NO_CACHE | bits);
    let plan = Plan::with_options(
        &source,
        &Profile::srgb(),
        input_format,
        Format::RGBA_8,
        &options,
    )
    .map_err(|error| error.to_string())?;
    let mut out = Vec::new();
    out.try_reserve_exact(rgba.len())
        .map_err(|error| error.to_string())?;
    out.resize(rgba.len(), 0);
    if is_cmyk {
        // JXL stores reflectance. Little CMS integer CMYK stores ink.
        for value in &mut *rgba {
            *value = 255 - *value;
        }
    }
    plan.transform(rgba, &mut out);
    if is_cmyk {
        for pixel in out.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
    }
    rgba.copy_from_slice(&out);
    Ok(format!("lcms ({label})"))
}

pub(crate) struct OxideCms;

impl ColorManagementSystem for OxideCms {
    fn prepare_transform(
        &self,
        from_icc: &[u8],
        to_icc: &[u8],
        intent: RenderingIntent,
    ) -> Result<Box<dyn PreparedTransform>, CmsError> {
        let from = Profile::open(from_icc)?;
        let to = Profile::open(to_icc)?;
        let intent = match intent {
            RenderingIntent::Perceptual => Intent::Perceptual,
            RenderingIntent::Relative => Intent::RelativeColorimetric,
            RenderingIntent::Saturation => Intent::Saturation,
            RenderingIntent::Absolute => Intent::AbsoluteColorimetric,
        };
        let opts = PlanOptions::new()
            .intent(intent)
            .flags(flags::NO_CACHE | flags::NO_OPTIMIZE);
        let plan = Plan::with_options(
            &from,
            &to,
            float_format(from.color_space())?,
            float_format(to.color_space())?,
            &opts,
        )?;
        Ok(Box::new(OxideTransform(plan)))
    }
}

fn float_format(space: ColorSpace) -> Result<Format, CmsError> {
    match space {
        ColorSpace::Gray => Ok(Format::GRAY_FLT),
        ColorSpace::Rgb => Ok(Format::RGB_FLT),
        ColorSpace::Cmyk => Ok(Format::CMYK_FLT),
        ColorSpace::Lab => Ok(Format::LAB_FLT),
        ColorSpace::Xyz => Ok(Format::XYZ_FLT),
        _ => Err(format!("Unsupported ICC color space: {space}").into()),
    }
}

struct OxideTransform(Plan);

impl PreparedTransform for OxideTransform {
    fn num_input_channels(&self) -> usize {
        self.0.input_format().channels()
    }

    fn num_output_channels(&self) -> usize {
        self.0.output_format().channels()
    }

    fn transform(&self, channels: &mut [&mut [f32]]) -> Result<(), CmsError> {
        const CHUNK: usize = 256;
        let input_channels = self.num_input_channels();
        let output_channels = self.num_output_channels();
        let channels = channels
            .get_mut(..input_channels.max(output_channels))
            .ok_or("ICC transform received too few channels")?;
        let len = channels[0].len();
        if channels.iter().any(|plane| plane.len() != len) {
            return Err("ICC transform received channels of different lengths".into());
        }

        // jxl-oxide has already inverted reflectance to normalized ink.
        // Little CMS floating-point CMYK uses percent ink.
        let input_scale = if self.0.input_format() == Format::CMYK_FLT {
            100.0
        } else {
            1.0
        };
        let output_scale = if self.0.output_format() == Format::CMYK_FLT {
            0.01
        } else {
            1.0
        };
        let mut scratch = self.0.scratch();
        let mut input = [0.0; 4 * CHUNK];
        let mut output = [0.0; 4 * CHUNK];
        for start in (0..len).step_by(CHUNK) {
            let count = (len - start).min(CHUNK);
            let end = start + count;
            let input = &mut input[..count * input_channels];
            let output = &mut output[..count * output_channels];
            for (c, plane) in channels[..input_channels].iter().enumerate() {
                for (pixel, &sample) in input
                    .chunks_exact_mut(input_channels)
                    .zip(&plane[start..end])
                {
                    pixel[c] = sample * input_scale;
                }
            }
            self.0.apply_pixels(&mut scratch, input, output);
            for (c, plane) in channels[..output_channels].iter_mut().enumerate() {
                for (pixel, sample) in output
                    .chunks_exact(output_channels)
                    .zip(&mut plane[start..end])
                {
                    *sample = pixel[c] * output_scale;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_rgb_copies_alpha() {
        let profile = Profile::srgb().save().unwrap();
        let mut pixels = [0, 128, 255, 10, 240, 120, 0, 173];
        let before = pixels;
        apply_icc_to_srgb_rgba8(&profile, &mut pixels, false).unwrap();
        assert_eq!(pixels, before);
    }

    #[test]
    fn oxide_cms_preserves_extra_channels_and_chunk_boundaries() {
        let source = Profile::srgb().save().unwrap();
        let target = Profile::lab4().save().unwrap();
        let transform = OxideCms
            .prepare_transform(&source, &target, RenderingIntent::Relative)
            .unwrap();
        let src = [
            vec![0.125; 257],
            vec![0.5; 257],
            vec![0.75; 257],
            vec![0.25; 257],
        ];
        let mut whole = src.clone();
        let mut split = src.clone();
        {
            let [r, g, b, alpha] = &mut whole;
            transform.transform(&mut [r, g, b, alpha]).unwrap();
        }
        {
            let [r, g, b, alpha] = &mut split;
            for part in [0..1, 1..257] {
                transform
                    .transform(&mut [
                        &mut r[part.clone()],
                        &mut g[part.clone()],
                        &mut b[part.clone()],
                        &mut alpha[part],
                    ])
                    .unwrap();
            }
        }
        assert_eq!(whole, split);
        assert_eq!(whole[3], src[3]);
        assert_ne!(whole[0], src[0]);
    }
}

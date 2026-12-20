//! End-to-end custom-format (`ImageFormat::Custom`) encode/decode round-trip test (#88).
//!
//! Uses a minimal mock `"imij"` format (4-byte magic `"IMIJ"`, u32 width, u32 height,
//! raw RGBA8 pixels) implementing `zencodec::encode::EncoderConfig` and
//! `zencodec::decode::DecoderConfig` to verify:
//! 1. `AllowedFormats` denies unregistered custom formats by default and gates both
//!    `can_encode` and `can_decode` symmetrically when registered via
//!    `with_registered_custom_encode` / `with_registered_custom_decode`.
//! 2. `EncodeRequest::with_custom_encoder` works for both one-shot and streaming encodes.
//! 3. `DecodeRequest::with_custom_decoder` probes and decodes custom formats losslessly.

use std::borrow::Cow;
use std::fmt;

use zencodec::advanced::ImageFormatDefinition;
use zencodec::decode::{
    Decode, DecodeCapabilities, DecodeJob, DecodeOutput, DecoderConfig, OutputInfo,
    Unsupported as DecodeUnsupported,
};
use zencodec::encode::{
    EncodeCapabilities, EncodeDeclaration, EncodeJob, EncodeOutput, Encoder, EncoderConfig,
    Unsupported as EncodeUnsupported,
};
use zencodec::{ImageFormat, ImageInfo, Metadata, ResourceLimits, SharedPulse};
use zencodecs::{AllowedFormats, CodecError, DecodeRequest, EncodeRequest, Limits};
use zenpixels::{PixelBuf, PixelFormat, PixelView};

const MAGIC: &[u8; 4] = b"IMIJ";

fn detect_imij(data: &[u8]) -> bool {
    data.len() >= 12 && &data[..4] == MAGIC
}

static IMIJ_DEF: ImageFormatDefinition = ImageFormatDefinition::new(
    "imij",
    None,
    "Mock IMIJ",
    "imij",
    &["imij"],
    "image/x-imij",
    &["image/x-imij"],
    false, // animation
    true,  // alpha
    true,  // lossless
    false, // lossy
    4,
    detect_imij,
);

const IMIJ_FORMAT: ImageFormat = ImageFormat::Custom(&IMIJ_DEF);
static IMIJ_FORMATS: &[ImageFormat] = &[IMIJ_FORMAT];
static IMIJ_PIXEL_FORMATS: &[PixelFormat] = &[PixelFormat::RGBA8_SRGB];
static IMIJ_ENC_CAPS: EncodeCapabilities = EncodeCapabilities::new().with_lossless(true);
static IMIJ_DEC_CAPS: DecodeCapabilities = DecodeCapabilities::new();

#[derive(Debug)]
struct MockErr(String);

impl fmt::Display for MockErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for MockErr {}

#[derive(Clone, Debug, Default)]
struct MockImijEncoderConfig;

struct MockImijEncodeJob {
    metadata: Option<Metadata>,
}

struct MockImijEncoder;

impl EncoderConfig for MockImijEncoderConfig {
    type Error = MockErr;
    type Job = MockImijEncodeJob;

    fn format() -> ImageFormat {
        IMIJ_FORMAT
    }

    fn supported_pixel_formats() -> &'static [PixelFormat] {
        IMIJ_PIXEL_FORMATS
    }

    fn capabilities() -> &'static EncodeCapabilities {
        &IMIJ_ENC_CAPS
    }

    fn job(self) -> Self::Job {
        MockImijEncodeJob { metadata: None }
    }
}

impl EncodeJob for MockImijEncodeJob {
    type Error = MockErr;
    type Enc = MockImijEncoder;
    type RowEnc = EncodeUnsupported<MockErr>;
    type AnimationFrameEnc = EncodeUnsupported<MockErr>;

    fn with_pulse(self, _pulse: SharedPulse) -> Self {
        self
    }

    fn with_unfiltered_metadata(mut self, meta: Metadata) -> Self {
        self.metadata = Some(meta);
        self
    }

    fn with_limits(self, _limits: ResourceLimits) -> Self {
        self
    }

    fn encoder(self) -> Result<Self::Enc, Self::Error> {
        Ok(MockImijEncoder)
    }

    fn row_encoder(self, _decl: &EncodeDeclaration) -> Result<Self::RowEnc, Self::Error> {
        Err(MockErr("row_encoder unsupported".into()))
    }

    fn animation_frame_encoder(self) -> Result<Self::AnimationFrameEnc, Self::Error> {
        Err(MockErr("animation unsupported".into()))
    }
}

impl Encoder for MockImijEncoder {
    type Error = MockErr;

    fn reject(op: zencodec::UnsupportedOperation) -> Self::Error {
        MockErr(format!("unsupported: {op:?}"))
    }

    fn encode(self, pixels: PixelView<'_>) -> Result<EncodeOutput, Self::Error> {
        let w = pixels.width();
        let h = pixels.height();
        let mut out = Vec::with_capacity(12 + (w * h * 4) as usize);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        let row_bytes = (w as usize) * 4;
        for y in 0..h {
            out.extend_from_slice(&pixels.row(y)[..row_bytes]);
        }
        Ok(EncodeOutput::new(out, IMIJ_FORMAT))
    }
}

#[derive(Clone, Debug, Default)]
struct MockImijDecoderConfig;

struct MockImijDecodeJob;

struct MockImijDecoder<'a> {
    data: Cow<'a, [u8]>,
}

impl DecoderConfig for MockImijDecoderConfig {
    type Error = MockErr;
    type Job<'a> = MockImijDecodeJob;

    fn formats() -> &'static [ImageFormat] {
        IMIJ_FORMATS
    }

    fn supported_pixel_formats() -> &'static [PixelFormat] {
        IMIJ_PIXEL_FORMATS
    }

    fn capabilities() -> &'static DecodeCapabilities {
        &IMIJ_DEC_CAPS
    }

    fn job<'a>(self) -> Self::Job<'a> {
        MockImijDecodeJob
    }
}

impl<'a> DecodeJob<'a> for MockImijDecodeJob {
    type Error = MockErr;
    type Dec = MockImijDecoder<'a>;
    type StreamDec = DecodeUnsupported<MockErr>;
    type AnimationFrameDec = DecodeUnsupported<MockErr>;

    fn with_pulse(self, _pulse: SharedPulse) -> Self {
        self
    }

    fn with_limits(self, _limits: ResourceLimits) -> Self {
        self
    }

    fn probe(&self, data: &[u8]) -> Result<ImageInfo, Self::Error> {
        if !detect_imij(data) {
            return Err(MockErr("bad IMIJ magic".into()));
        }
        let w = u32::from_le_bytes(data[4..8].try_into().unwrap());
        let h = u32::from_le_bytes(data[8..12].try_into().unwrap());
        Ok(ImageInfo::new(w, h, IMIJ_FORMAT).with_alpha(true))
    }

    fn output_info(&self, data: &[u8]) -> Result<OutputInfo, Self::Error> {
        let info = self.probe(data)?;
        Ok(OutputInfo::full_decode(
            info.width,
            info.height,
            PixelFormat::RGBA8_SRGB,
        ))
    }

    fn decoder(
        self,
        data: Cow<'a, [u8]>,
        _preferred: &[PixelFormat],
    ) -> Result<Self::Dec, Self::Error> {
        Ok(MockImijDecoder { data })
    }

    fn wrap_sink_error(err: zencodec::decode::BoxedError) -> Self::Error {
        MockErr(err.to_string())
    }

    fn streaming_decoder(
        self,
        _data: Cow<'a, [u8]>,
        _preferred: &[PixelFormat],
    ) -> Result<Self::StreamDec, Self::Error> {
        Err(MockErr("streaming unsupported".into()))
    }

    fn animation_frame_decoder(
        self,
        _data: Cow<'a, [u8]>,
        _preferred: &[PixelFormat],
    ) -> Result<Self::AnimationFrameDec, Self::Error> {
        Err(MockErr("animation unsupported".into()))
    }
}

impl Decode for MockImijDecoder<'_> {
    type Error = MockErr;

    fn decode(self) -> Result<DecodeOutput, Self::Error> {
        let data = self.data.as_ref();
        if !detect_imij(data) {
            return Err(MockErr("bad IMIJ magic".into()));
        }
        let w = u32::from_le_bytes(data[4..8].try_into().unwrap());
        let h = u32::from_le_bytes(data[8..12].try_into().unwrap());
        let payload = data[12..].to_vec();
        let buf = PixelBuf::from_bytes(payload, w, h, PixelFormat::RGBA8_SRGB)
            .map_err(|e| MockErr(e.to_string()))?;
        let info = ImageInfo::new(w, h, IMIJ_FORMAT).with_alpha(true);
        Ok(DecodeOutput::new(buf, info))
    }
}

#[test]
fn allowed_formats_gates_custom_encode_and_decode_symmetrically() {
    let default_all = AllowedFormats::all();
    assert!(!default_all.can_encode(IMIJ_FORMAT));
    assert!(!default_all.can_decode(IMIJ_FORMAT));

    let registered = AllowedFormats::none()
        .with_registered_custom_encode(&IMIJ_DEF, true)
        .with_registered_custom_decode(&IMIJ_DEF, true);
    assert!(registered.can_encode(IMIJ_FORMAT));
    assert!(registered.can_decode(IMIJ_FORMAT));

    let disabled = registered
        .with_encode(IMIJ_FORMAT, false)
        .with_decode(IMIJ_FORMAT, false);
    assert!(!disabled.can_encode(IMIJ_FORMAT));
    assert!(!disabled.can_decode(IMIJ_FORMAT));
}

#[test]
fn custom_imij_one_shot_and_streaming_roundtrip() {
    let (w, h) = (4u32, 3u32);
    let mut raw = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            raw.extend_from_slice(&[(x * 50) as u8, (y * 70) as u8, ((x + y) * 30) as u8, 200]);
        }
    }
    let fmt = PixelFormat::RGBA8_SRGB;
    let view = PixelView::new(&raw, w, h, (w * 4) as usize, &fmt).unwrap();
    let enc_cfg = MockImijEncoderConfig;
    let dec_cfg = MockImijDecoderConfig;

    // 1. Denied when not registered in AllowedFormats
    let denied = EncodeRequest::new(IMIJ_FORMAT)
        .with_custom_encoder(&enc_cfg)
        .encode(view.clone());
    assert!(matches!(
        denied.unwrap_err().error(),
        CodecError::DisabledFormat(f) if *f == IMIJ_FORMAT
    ));

    let registry = AllowedFormats::none()
        .with_registered_custom_encode(&IMIJ_DEF, true)
        .with_registered_custom_decode(&IMIJ_DEF, true);

    // 2. One-shot custom encode + probe + decode round-trip
    let encoded = EncodeRequest::new(IMIJ_FORMAT)
        .with_registry(registry)
        .with_lossless(true)
        .with_custom_encoder(&enc_cfg)
        .encode(view.clone())
        .unwrap();
    assert_eq!(encoded.format(), IMIJ_FORMAT);

    let probed = DecodeRequest::new(encoded.data())
        .with_format(IMIJ_FORMAT)
        .with_registry(registry)
        .with_custom_decoder(&dec_cfg)
        .probe()
        .unwrap();
    assert_eq!((probed.width, probed.height), (w, h));
    assert_eq!(probed.format, IMIJ_FORMAT);

    let decoded = DecodeRequest::new(encoded.data())
        .with_format(IMIJ_FORMAT)
        .with_registry(registry)
        .with_limits(Limits::default())
        .with_custom_decoder(&dec_cfg)
        .decode_full_frame()
        .unwrap();
    assert_eq!(decoded.pixels().as_contiguous_bytes(), Some(raw.as_slice()));

    // 3. Streaming custom encode matches one-shot bytes identically
    let mut se = EncodeRequest::new(IMIJ_FORMAT)
        .with_registry(registry)
        .with_lossless(true)
        .with_custom_encoder(&enc_cfg)
        .build_streaming_encoder(w, h)
        .unwrap();
    se.encoder.begin(w, h, PixelFormat::RGBA8_SRGB).unwrap();
    se.encoder.push_rows(view).unwrap();
    let streamed = se.encoder.finish().unwrap();
    assert_eq!(streamed.data(), encoded.data());
}

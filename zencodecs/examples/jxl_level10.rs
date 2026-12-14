use zencodecs::config::CodecConfig;
use zencodecs::{DecodeRequest, ImageFormat, JxlCodestreamLevel, JxlDecoderConfig};

fn decode_level10(bytes: &[u8]) -> zencodecs::Result<zencodecs::DecodeOutput> {
    let decoder =
        JxlDecoderConfig::new().with_max_still_codestream_level(JxlCodestreamLevel::Level10);
    let config = CodecConfig::default().with_jxl_decoder(decoder);
    DecodeRequest::new(bytes)
        .with_format(ImageFormat::Jxl)
        .with_codec_config(&config)
        .decode_full_frame()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or("usage: jxl_level10 <image.jxl>")?;
    let bytes = std::fs::read(path)?;
    let image = decode_level10(&bytes)?;
    println!("{} × {}", image.width(), image.height());
    Ok(())
}

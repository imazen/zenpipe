# zencodecs (Python)

Fast, color-honest multi-format image decoding, encoding, and transcoding for Python — powered by the pure-Rust `zencodecs` suite (`#![forbid(unsafe_code)]`, GIL released on every codec call).

## Quick start

```python
import numpy as np
import zencodecs

# Fast header-only probe (no pixel decode)
info = zencodecs.probe("photo.avif")
print(info.width, info.height, info.format, info.has_alpha, info.is_animated)

# Decode directly to a NumPy array (auto-orients EXIF by default)
arr = zencodecs.decode_array("photo.jpg")

# Or keep full metadata (ICC, EXIF, XMP, CICP) + color info
img = zencodecs.decode("photo.jxl")
print(img.dtype, img.primaries, img.transfer, img.icc_profile is not None)
np_arr = np.asarray(img)  # zero-copy __array__ protocol

# Encode to any supported format (JPEG, PNG, WebP, GIF, AVIF, JXL, TIFF, BMP, QOI, TGA, PNM, HDR, Farbfeld)
webp_bytes = zencodecs.encode(img, "webp", quality=85, effort=4)
avif_bytes = zencodecs.encode(arr, "avif", quality=80, avif_backend="svt")
zencodecs.save(img, "out.jxl", lossless=True)

# Direct transcode (uses lossless JPEG <-> JXL coefficient-domain fast path)
jxl_lossless = zencodecs.transcode("photo.jpg", "jxl", lossless=True)
jpeg_exact = zencodecs.transcode(jxl_lossless, "jpeg", lossless=True)

# Animation decode & encode (GIF, WebP, APNG, AVIF, JXL)
frames = zencodecs.decode_frames("anim.webp")
apng_bytes = zencodecs.encode_animation(frames, "png", loop_count=0)
```

## Development build

```bash
cd python/zencodecs-py
uv venv && source .venv/bin/activate
uv pip install maturin numpy pytest pillow
maturin develop --release
pytest
```

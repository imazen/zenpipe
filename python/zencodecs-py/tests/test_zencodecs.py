"""Comprehensive test suite for zencodecs Python bindings."""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from io import BytesIO
from pathlib import Path

import numpy as np
import pytest
from PIL import Image as PilImage

import zencodecs


def make_rgb_gradient(h: int = 32, w: int = 48) -> np.ndarray:
    y = np.linspace(0, 255, h, dtype=np.uint8)[:, None]
    x = np.linspace(0, 255, w, dtype=np.uint8)[None, :]
    b = ((x.astype(np.uint16) ^ y.astype(np.uint16)) & 0xFF).astype(np.uint8)
    return np.stack([np.broadcast_to(x, (h, w)), np.broadcast_to(y, (h, w)), b], axis=-1).copy()


def make_rgba_gradient(h: int = 32, w: int = 48) -> np.ndarray:
    rgb = make_rgb_gradient(h, w)
    alpha = np.full((h, w, 1), 255, dtype=np.uint8)
    alpha[: h // 2, : w // 2, 0] = 140
    return np.concatenate([rgb, alpha], axis=-1)


def make_gray_gradient(h: int = 24, w: int = 36) -> np.ndarray:
    y = np.linspace(0, 255, h, dtype=np.uint8)[:, None]
    x = np.linspace(0, 255, w, dtype=np.uint8)[None, :]
    return ((x.astype(np.uint16) + y.astype(np.uint16)) // 2).astype(np.uint8)


def test_supported_formats_exposes_full_suite() -> None:
    fmts = zencodecs.supported_formats()
    for name in (
        "jpeg",
        "png",
        "webp",
        "gif",
        "avif",
        "jxl",
        "tiff",
        "bmp",
        "qoi",
        "tga",
        "pnm",
        "hdr",
        "farbfeld",
    ):
        assert fmts[name]["decode"] is True, f"{name} decode should be enabled"
        assert fmts[name]["encode"] is True, f"{name} encode should be enabled"
    assert fmts["heic"]["decode"] is True
    for anim in ("gif", "webp", "png", "avif", "jxl"):
        assert fmts[anim]["animation_encode"] is True


@pytest.mark.parametrize(
    "fmt",
    ["png", "webp", "jxl", "tiff", "bmp", "qoi", "tga", "pnm", "farbfeld"],
)
def test_lossless_rgb8_roundtrip_bit_exact(fmt: str) -> None:
    src = make_rgb_gradient(24, 32)
    encoded = zencodecs.encode(src, fmt, lossless=True)
    assert len(encoded) > 0

    info = zencodecs.probe(encoded)
    assert info.width == 32
    assert info.height == 24
    assert info.format == fmt

    decoded = zencodecs.decode(encoded)
    assert decoded.width == 32
    assert decoded.height == 24
    got = decoded.pixels
    if fmt == "farbfeld":
        # Farbfeld is natively 16-bit RGBA per spec (v8 -> v8 * 257)
        assert decoded.dtype == "uint16"
        assert got.shape == (24, 32, 4)
        np.testing.assert_array_equal(got[:, :, :3], src.astype(np.uint16) * 257)
        assert np.all(got[:, :, 3] == 65535)
        # Explicit dtype="uint8" downconverts bit-exact back to u8
        got8 = zencodecs.decode_array(encoded, dtype="uint8")
        assert got8.dtype == np.uint8
        np.testing.assert_array_equal(got8[:, :, :3], src)
        assert np.all(got8[:, :, 3] == 255)
    else:
        assert decoded.dtype == "uint8"
        if got.ndim == 3 and got.shape[2] == 4:
            # BMP/etc. may decode to RGBA8 with opaque alpha
            np.testing.assert_array_equal(got[:, :, :3], src)
            assert np.all(got[:, :, 3] == 255)
        else:
            np.testing.assert_array_equal(got, src)


@pytest.mark.parametrize("fmt", ["png", "webp", "jxl", "tiff", "qoi", "farbfeld"])
def test_lossless_rgba8_roundtrip_preserves_alpha(fmt: str) -> None:
    src = make_rgba_gradient(20, 28)
    encoded = zencodecs.encode(src, fmt, lossless=True)
    info = zencodecs.probe(encoded)
    assert (info.width, info.height) == (28, 20)

    got = zencodecs.decode_array(encoded)
    assert got.shape == src.shape
    if fmt == "farbfeld":
        assert got.dtype == np.uint16
        np.testing.assert_array_equal(got, src.astype(np.uint16) * 257)
        got8 = zencodecs.decode_array(encoded, dtype="uint8")
        np.testing.assert_array_equal(got8, src)
    else:
        assert got.dtype == np.uint8
        np.testing.assert_array_equal(got, src)


@pytest.mark.parametrize("fmt", ["jpeg", "webp", "avif", "jxl", "gif"])
def test_lossy_encode_decode_roundtrip_and_quality_control(fmt: str) -> None:
    src = make_rgb_gradient(48, 64)
    hi = zencodecs.encode(src, fmt, quality=92, speed="realtime")
    lo = zencodecs.encode(src, fmt, quality=35, speed="fastest")
    assert len(hi) > 0 and len(lo) > 0
    if fmt != "gif":
        assert len(hi) > len(lo), f"{fmt}: q=92 ({len(hi)}B) should exceed q=35 ({len(lo)}B)"

    dec = zencodecs.decode(hi)
    assert (dec.width, dec.height) == (64, 48)
    arr = np.asarray(dec)
    assert arr.shape[:2] == (48, 64)
    # High quality lossy roundtrip should stay visually close
    diff = np.abs(arr[:, :, :3].astype(np.int16) - src.astype(np.int16)).mean()
    assert diff < 12.0, f"{fmt} mean abs error too high: {diff}"


@pytest.mark.parametrize("backend", ["rav1e", "svt"])
def test_avif_backend_selection(backend: str) -> None:
    src = make_rgb_gradient(32, 32)
    encoded = zencodecs.encode(src, "avif", quality=80, effort=2, avif_backend=backend)
    info = zencodecs.probe(encoded)
    assert info.format == "avif"
    assert (info.width, info.height) == (32, 32)
    dec = zencodecs.decode_array(encoded)
    assert dec.shape[:2] == (32, 32)


def test_avif_svt_lossless_bit_exact() -> None:
    src = make_rgb_gradient(24, 32)
    encoded = zencodecs.encode(src, "avif", lossless=True, avif_backend="svt")
    dec = zencodecs.decode_array(encoded)
    assert dec.shape == src.shape
    np.testing.assert_array_equal(dec, src)


def test_jpeg_subsampling_and_progressive() -> None:
    src = make_rgb_gradient(32, 32)
    baseline = zencodecs.encode(src, "jpeg", quality=85, chroma_subsampling="444", progressive=False)
    progressive = zencodecs.encode(
        src, "jpeg", quality=85, chroma_subsampling="420", progressive=True
    )
    assert zencodecs.probe(baseline).is_progressive is False
    assert zencodecs.probe(progressive).is_progressive is True


def test_uint16_and_float32_and_grayscale_roundtrips() -> None:
    # 16-bit PNG & TIFF roundtrip
    src16 = (np.linspace(0, 65535, 16 * 20 * 3, dtype=np.uint16)).reshape(16, 20, 3)
    for fmt in ("png", "tiff"):
        enc = zencodecs.encode(src16, fmt, lossless=True)
        dec = zencodecs.decode(enc)
        assert dec.dtype == "uint16"
        np.testing.assert_array_equal(dec.pixels, src16)

    # 16-bit lossy JXL roundtrip
    jxl16 = zencodecs.encode(src16, "jxl", quality=95)
    dec_jxl16 = zencodecs.decode(jxl16)
    assert dec_jxl16.dtype == "uint16"
    assert dec_jxl16.pixels.shape == src16.shape
    assert float(np.mean(np.abs(dec_jxl16.pixels.astype(np.int32) - src16.astype(np.int32)))) < 300.0

    # float32 bit-exact TIFF + HDR Radiance roundtrip
    srcf = np.linspace(0.0, 2.5, 16 * 16 * 3, dtype=np.float32).reshape(16, 16, 3)
    tif_f32 = zencodecs.encode(srcf, "tiff")
    dec_tif_f32 = zencodecs.decode(tif_f32)
    assert dec_tif_f32.dtype == "float32"
    np.testing.assert_array_equal(dec_tif_f32.pixels, srcf)

    hdr_bytes = zencodecs.encode(srcf, "hdr")
    dec_hdr = zencodecs.decode(hdr_bytes)
    assert dec_hdr.dtype == "float32"
    assert dec_hdr.is_hdr is True
    assert dec_hdr.pixels.shape in ((16, 16, 3), (16, 16, 4))
    if dec_hdr.pixels.shape[2] == 4:
        assert np.all(dec_hdr.pixels[:, :, 3] == 1.0)
    assert float(np.max(np.abs(dec_hdr.pixels[:, :, :3] - srcf))) < 0.02

    # Grayscale 2D array
    gray = make_gray_gradient(24, 32)
    png_gray = zencodecs.encode(gray, "png")
    dec_gray = zencodecs.decode(png_gray)
    assert dec_gray.pixels.ndim == 2
    np.testing.assert_array_equal(dec_gray.pixels, gray)

    # Explicit dtype conversion on decode
    as_f32 = zencodecs.decode_array(png_gray, dtype="float32")
    assert as_f32.dtype == np.float32
    assert 0.0 <= float(as_f32.min()) and float(as_f32.max()) <= 1.01


def test_non_contiguous_strided_numpy_array_encode() -> None:
    full = make_rgb_gradient(64, 64)
    cropped = full[4:36:2, 8:56:2, :]  # strided non-contiguous view (16x24x3)
    assert not cropped.flags["C_CONTIGUOUS"]
    encoded = zencodecs.encode(cropped, "png", lossless=True)
    got = zencodecs.decode_array(encoded)
    np.testing.assert_array_equal(got, cropped)


def test_metadata_roundtrip_and_decoded_image_reencode() -> None:
    src = make_rgb_gradient(24, 24)
    xmp = b'<x:xmpmeta xmlns:x="adobe:ns:meta/">zencodecs-py-test</x:xmpmeta>'
    png = zencodecs.encode(src, "png", xmp=xmp, cicp=(1, 13, 0, True))
    info = zencodecs.probe(png)
    assert info.xmp is not None and b"zencodecs-py-test" in info.xmp
    assert info.cicp == (1, 13, 0, True)

    decoded = zencodecs.decode(png)
    # Re-encoding DecodedImage preserves XMP by default
    webp = decoded.encode("webp", lossless=True)
    webp_info = zencodecs.probe(webp)
    assert webp_info.xmp is not None and b"zencodecs-py-test" in webp_info.xmp

    # Stripping metadata removes XMP
    stripped = decoded.encode("webp", lossless=True, metadata_policy="strip")
    assert zencodecs.probe(stripped).xmp is None


def test_transcode_and_lossless_jpeg_jxl_roundtrip() -> None:
    src = make_rgb_gradient(48, 48)
    jpeg = zencodecs.encode(src, "jpeg", quality=85)

    # Lossy transcode JPEG -> WebP
    webp = zencodecs.transcode(jpeg, "webp", quality=85)
    assert zencodecs.probe(webp).format == "webp"

    # Byte-exact lossless JPEG -> JXL -> JPEG transcode!
    jxl_lossless = zencodecs.transcode(jpeg, "jxl", lossless=True, effort=5)
    assert zencodecs.probe(jxl_lossless).format == "jxl"
    jpeg_reconstructed = zencodecs.transcode(jxl_lossless, "jpeg", lossless=True)
    assert jpeg_reconstructed == jpeg, "lossless JPEG -> JXL -> JPEG must be byte-identical"


@pytest.mark.parametrize("fmt", ["gif", "webp", "png", "avif", "jxl"])
def test_animation_encode_and_decode_roundtrip(fmt: str) -> None:
    f0 = np.full((16, 20, 4), [220, 40, 40, 255], dtype=np.uint8)
    f1 = np.full((16, 20, 4), [40, 220, 40, 255], dtype=np.uint8)
    f2 = np.full((16, 20, 4), [40, 40, 220, 255], dtype=np.uint8)

    anim_bytes = zencodecs.encode_animation(
        [(f0, 80), (f1, 120), (f2, 160)],
        fmt,
        loop_count=0,
        quality=85,
    )
    info = zencodecs.probe(anim_bytes)
    assert info.format == fmt
    assert (info.width, info.height) == (20, 16)
    assert info.is_animated is True

    frames = zencodecs.decode_frames(anim_bytes)
    assert len(frames) == 3
    for i, fr in enumerate(frames):
        assert fr.frame_index == i
        assert (fr.width, fr.height) == (20, 16)
        assert fr.pixels.shape[:2] == (16, 20)


def test_file_path_save_probe_decode_and_pillow_oracle(tmp_path: Path) -> None:
    src = make_rgb_gradient(32, 40)
    for ext in ("png", "jpg", "webp", "bmp", "tiff"):
        out_path = tmp_path / f"sample.{ext}"
        written = zencodecs.save(src, out_path, quality=92, lossless=(ext == "png"))
        assert written == out_path.stat().st_size

        info = zencodecs.probe(out_path)
        assert (info.width, info.height) == (40, 32)

        # Independent decode oracle: Pillow must read every file we wrote!
        with PilImage.open(out_path) as pil_img:
            pil_arr = np.asarray(pil_img.convert("RGB"))
        zen_arr = zencodecs.decode_array(out_path)
        assert pil_arr.shape == zen_arr.shape == (32, 40, 3)
        if ext in ("png", "bmp", "tiff"):
            np.testing.assert_array_equal(zen_arr, pil_arr)
        else:
            assert np.abs(zen_arr.astype(np.int16) - pil_arr.astype(np.int16)).mean() < 3.0

    # Roundtrip from PIL.Image directly into zencodecs.encode and back via .to_pil()
    pil_in = PilImage.fromarray(src)
    png_bytes = zencodecs.encode(pil_in, "png")
    dec = zencodecs.decode(png_bytes)
    pil_out = dec.to_pil()
    np.testing.assert_array_equal(np.asarray(pil_out), src)


def test_exif_orientation_correct_vs_preserve() -> None:
    # Build a 24x12 JPEG with EXIF Orientation = 6 (Rotate90 CW) via Pillow
    src = make_rgb_gradient(12, 24)  # height=12, width=24
    pil_img = PilImage.fromarray(src)
    exif = pil_img.getexif()
    exif[274] = 6  # Rotate 90 CW
    buf = BytesIO()
    pil_img.save(buf, format="JPEG", exif=exif.tobytes(), quality=95)
    jpeg_bytes = buf.getvalue()

    preserved = zencodecs.decode(jpeg_bytes, orientation="preserve")
    assert (preserved.width, preserved.height) == (24, 12)
    assert preserved.orientation == 6

    corrected = zencodecs.decode(jpeg_bytes, orientation="correct")
    assert (corrected.width, corrected.height) == (12, 24)
    assert corrected.orientation == 1


def test_limits_and_typed_exceptions() -> None:
    with pytest.raises(zencodecs.UnrecognizedFormatError):
        zencodecs.probe(b"not-a-valid-image-at-all")

    with pytest.raises(zencodecs.UnsupportedFormatError):
        zencodecs.encode(make_rgb_gradient(8, 8), "definitely_not_a_codec")

    png = zencodecs.encode(make_rgb_gradient(32, 32), "png")
    with pytest.raises(zencodecs.LimitExceededError):
        zencodecs.decode(png, max_pixels=100)
    with pytest.raises(zencodecs.LimitExceededError):
        zencodecs.probe(png, max_width=16)


def test_multithreaded_gil_release_decode_encode() -> None:
    src = make_rgb_gradient(64, 64)
    samples = [
        zencodecs.encode(src, "jpeg", quality=85),
        zencodecs.encode(src, "png"),
        zencodecs.encode(src, "webp", quality=85),
        zencodecs.encode(src, "jxl", quality=85),
    ]

    def worker(blob: bytes) -> tuple[int, int]:
        arr = zencodecs.decode_array(blob)
        out = zencodecs.encode(arr, "webp", quality=80)
        info = zencodecs.probe(out)
        return (info.width, info.height)

    with ThreadPoolExecutor(max_workers=4) as pool:
        results = list(pool.map(worker, samples * 4))
    assert results == [(64, 64)] * 16


def test_cms_converts_display_p3_to_srgb() -> None:
    # Saturated green in Display P3 (CICP: Display P3 primaries=12, sRGB transfer=13, RGB=0, full=True)
    src = np.full((16, 16, 3), [40, 200, 40], dtype=np.uint8)
    png_p3 = zencodecs.encode(src, "png", cicp=(12, 13, 0, True))

    raw = zencodecs.decode(png_p3, cms=False)
    assert raw.cicp == (12, 13, 0, True)
    np.testing.assert_array_equal(raw.pixels, src)

    srgb = zencodecs.decode(png_p3, cms=True)
    assert srgb.cicp == (1, 13, 0, True)
    assert srgb.primaries == "bt709"
    # Converting Display P3 green [40, 200, 40] into smaller sRGB gamut shifts channels measurably
    assert not np.array_equal(srgb.pixels, src)
    assert int(srgb.pixels[0, 0, 1]) > int(src[0, 0, 1])


def test_transcode_metadata_policies() -> None:
    src = make_rgb_gradient(16, 16)
    xmp = b'<x:xmpmeta xmlns:x="adobe:ns:meta/">strip-test</x:xmpmeta>'
    png = zencodecs.encode(src, "png", xmp=xmp)

    kept = zencodecs.transcode(png, "webp", lossless=True, metadata_policy="preserve")
    assert zencodecs.probe(kept).xmp is not None

    stripped = zencodecs.transcode(png, "webp", lossless=True, metadata_policy="strip")
    assert zencodecs.probe(stripped).xmp is None

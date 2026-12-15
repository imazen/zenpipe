"""Fast, color-honest multi-format image decoding, encoding, and transcoding.

Powered by the pure-Rust ``zencodecs`` crate (JPEG/UltraHDR, PNG/APNG, WebP, GIF,
AVIF, JPEG XL, HEIC, TIFF, BMP, QOI, TGA, PNM, Radiance HDR, Farbfeld, and lcms).
All heavy decode/encode/transcode work releases the Python GIL.
"""

from __future__ import annotations

import os
from pathlib import Path
from typing import Iterable, Optional, Sequence, Tuple, Union

import numpy as np

from zencodecs._zencodecs import (
    AnimationFrame,
    CodecError,
    DecodedImage as _DecodedImage,
    ImageInfo,
    InvalidInputError,
    LimitExceededError,
    UnrecognizedFormatError,
    UnsupportedFormatError,
    decode_bytes as _decode_bytes,
    decode_frames_bytes as _decode_frames_bytes,
    encode_animation_arrays as _encode_animation_arrays,
    encode_pixels as _encode_pixels,
    probe_bytes as _probe_bytes,
    supported_formats,
    transcode_bytes as _transcode_bytes,
)

SourceLike = Union[bytes, bytearray, memoryview, str, os.PathLike]
ImageInput = Union["DecodedImage", np.ndarray, object]
CicpTuple = Tuple[int, int, int, bool]


def _read_source(source: SourceLike) -> bytes:
    if isinstance(source, bytes):
        return source
    if isinstance(source, (bytearray, memoryview)):
        return bytes(source)
    if isinstance(source, (str, os.PathLike)):
        return Path(source).read_bytes()
    raise TypeError(
        f"source must be bytes, bytearray, memoryview, str, or PathLike, got {type(source).__name__}"
    )


def _infer_format_from_path(path: Union[str, os.PathLike]) -> str:
    ext = Path(path).suffix.lstrip(".").lower()
    if not ext:
        raise UnsupportedFormatError(
            f"cannot infer image format from path without extension: {path!r}; pass format= explicitly"
        )
    return ext


class DecodedImage:
    """Decoded image carrying canonical NumPy pixels plus color and container metadata."""

    __slots__ = ("_inner", "_cached_pixels")

    def __init__(self, inner: _DecodedImage) -> None:
        self._inner = inner
        self._cached_pixels: Optional[np.ndarray] = None

    @property
    def width(self) -> int:
        return self._inner.width

    @property
    def height(self) -> int:
        return self._inner.height

    @property
    def channels(self) -> int:
        return self._inner.channels

    @property
    def dtype(self) -> str:
        return self._inner.dtype

    @property
    def format(self) -> str:
        return self._inner.format

    @property
    def pixel_format(self) -> str:
        return self._inner.pixel_format

    @property
    def primaries(self) -> str:
        return self._inner.primaries

    @property
    def transfer(self) -> str:
        return self._inner.transfer

    @property
    def is_hdr(self) -> bool:
        return self._inner.is_hdr

    @property
    def info(self) -> ImageInfo:
        return self._inner.info

    @property
    def orientation(self) -> int:
        return self._inner.orientation

    @property
    def icc_profile(self) -> Optional[bytes]:
        return self._inner.icc_profile

    @property
    def exif(self) -> Optional[bytes]:
        return self._inner.exif

    @property
    def xmp(self) -> Optional[bytes]:
        return self._inner.xmp

    @property
    def cicp(self) -> Optional[CicpTuple]:
        return self._inner.cicp

    @property
    def pixels(self) -> np.ndarray:
        if self._cached_pixels is None:
            self._cached_pixels = self._inner.pixels
        return self._cached_pixels

    def to_numpy(self) -> np.ndarray:
        return self.pixels

    def __array__(
        self,
        dtype: object = None,
        copy: Optional[bool] = None,
    ) -> np.ndarray:
        arr = self.pixels
        if dtype is not None:
            return arr.astype(dtype, copy=True if copy is None else copy)
        if copy:
            return arr.copy()
        return arr

    def encode(
        self,
        format: str,
        *,
        quality: Optional[float] = None,
        lossless: bool = False,
        effort: Optional[int] = None,
        speed: Optional[str] = None,
        icc_profile: Optional[bytes] = None,
        exif: Optional[bytes] = None,
        xmp: Optional[bytes] = None,
        cicp: Optional[CicpTuple] = None,
        metadata_policy: str = "preserve",
        avif_backend: Optional[str] = None,
        chroma_subsampling: Optional[str] = None,
        progressive: Optional[bool] = None,
        max_memory_bytes: Optional[int] = None,
    ) -> bytes:
        """Encode this image, preserving its ICC/EXIF/XMP/CICP metadata by default."""
        return _encode_pixels(
            self._inner,
            format,
            quality=quality,
            lossless=lossless,
            effort=effort,
            speed=speed,
            icc_profile=icc_profile,
            exif=exif,
            xmp=xmp,
            cicp=cicp,
            metadata_policy=metadata_policy,
            avif_backend=avif_backend,
            chroma_subsampling=chroma_subsampling,
            progressive=progressive,
            max_memory_bytes=max_memory_bytes,
        )

    def save(
        self,
        path: Union[str, os.PathLike],
        *,
        format: Optional[str] = None,
        **kwargs: object,
    ) -> int:
        """Encode and write this image to disk. Returns bytes written."""
        fmt = format if format is not None else _infer_format_from_path(path)
        data = self.encode(fmt, **kwargs)  # type: ignore[arg-type]
        Path(path).write_bytes(data)
        return len(data)

    def to_pil(self) -> object:
        """Convert to a ``PIL.Image.Image`` (requires Pillow). Attaches ICC/EXIF."""
        from PIL import Image as PilImage

        arr = self.pixels
        if arr.dtype != np.uint8:
            if arr.dtype == np.uint16 and arr.ndim == 2:
                img = PilImage.fromarray(arr, mode="I;16")
            else:
                raise InvalidInputError(
                    f"Pillow does not support {arr.dtype} with shape {arr.shape}; "
                    "pass dtype='uint8' to zencodecs.decode() first"
                )
        else:
            img = PilImage.fromarray(arr)
        if self.icc_profile is not None:
            img.info["icc_profile"] = self.icc_profile
        if self.exif is not None:
            img.info["exif"] = self.exif
        return img

    def __repr__(self) -> str:
        return repr(self._inner)


def probe(
    source: SourceLike,
    *,
    format: Optional[str] = None,
    max_width: Optional[int] = None,
    max_height: Optional[int] = None,
    max_pixels: Optional[int] = None,
) -> ImageInfo:
    """Inspect image dimensions, format, and metadata without decoding pixels."""
    return _probe_bytes(
        _read_source(source),
        format=format,
        max_width=max_width,
        max_height=max_height,
        max_pixels=max_pixels,
    )


def decode(
    source: SourceLike,
    *,
    format: Optional[str] = None,
    dtype: Optional[str] = None,
    orientation: str = "correct",
    cms: bool = False,
    hdr_gain_map: bool = False,
    max_width: Optional[int] = None,
    max_height: Optional[int] = None,
    max_pixels: Optional[int] = None,
    max_memory_bytes: Optional[int] = None,
) -> DecodedImage:
    """Decode an image from bytes or a file path into a :class:`DecodedImage`."""
    inner = _decode_bytes(
        _read_source(source),
        format=format,
        dtype=dtype,
        orientation=orientation,
        cms=cms,
        hdr_gain_map=hdr_gain_map,
        max_width=max_width,
        max_height=max_height,
        max_pixels=max_pixels,
        max_memory_bytes=max_memory_bytes,
    )
    return DecodedImage(inner)


def decode_array(
    source: SourceLike,
    *,
    format: Optional[str] = None,
    dtype: Optional[str] = None,
    orientation: str = "correct",
    cms: bool = False,
    hdr_gain_map: bool = False,
    max_width: Optional[int] = None,
    max_height: Optional[int] = None,
    max_pixels: Optional[int] = None,
    max_memory_bytes: Optional[int] = None,
) -> np.ndarray:
    """Decode an image directly to a NumPy ndarray (H, W) or (H, W, C)."""
    return decode(
        source,
        format=format,
        dtype=dtype,
        orientation=orientation,
        cms=cms,
        hdr_gain_map=hdr_gain_map,
        max_width=max_width,
        max_height=max_height,
        max_pixels=max_pixels,
        max_memory_bytes=max_memory_bytes,
    ).pixels


def encode(
    image: ImageInput,
    format: str,
    *,
    quality: Optional[float] = None,
    lossless: bool = False,
    effort: Optional[int] = None,
    speed: Optional[str] = None,
    icc_profile: Optional[bytes] = None,
    exif: Optional[bytes] = None,
    xmp: Optional[bytes] = None,
    cicp: Optional[CicpTuple] = None,
    metadata_policy: str = "preserve",
    avif_backend: Optional[str] = None,
    chroma_subsampling: Optional[str] = None,
    progressive: Optional[bool] = None,
    max_memory_bytes: Optional[int] = None,
) -> bytes:
    """Encode a :class:`DecodedImage`, NumPy array, or Pillow Image to ``bytes``."""
    target = (
        image._inner
        if isinstance(image, DecodedImage)
        else (image if isinstance(image, (_DecodedImage, np.ndarray)) else np.asarray(image))
    )
    return _encode_pixels(
        target,
        format,
        quality=quality,
        lossless=lossless,
        effort=effort,
        speed=speed,
        icc_profile=icc_profile,
        exif=exif,
        xmp=xmp,
        cicp=cicp,
        metadata_policy=metadata_policy,
        avif_backend=avif_backend,
        chroma_subsampling=chroma_subsampling,
        progressive=progressive,
        max_memory_bytes=max_memory_bytes,
    )


def save(
    image: ImageInput,
    path: Union[str, os.PathLike],
    *,
    format: Optional[str] = None,
    **kwargs: object,
) -> int:
    """Encode and write an image to ``path``. Format is inferred from the extension if omitted."""
    fmt = format if format is not None else _infer_format_from_path(path)
    data = encode(image, fmt, **kwargs)  # type: ignore[arg-type]
    Path(path).write_bytes(data)
    return len(data)


def transcode(
    source: SourceLike,
    format: str,
    *,
    quality: Optional[float] = None,
    lossless: bool = False,
    effort: Optional[int] = None,
    metadata_policy: str = "preserve",
    allow_first_frame: bool = False,
    convert_to_srgb: bool = False,
    max_pixels: Optional[int] = None,
    max_memory_bytes: Optional[int] = None,
) -> bytes:
    """Transcode encoded image bytes directly to ``format`` (with fast lossless JPEG<->JXL)."""
    return _transcode_bytes(
        _read_source(source),
        format,
        quality=quality,
        lossless=lossless,
        effort=effort,
        metadata_policy=metadata_policy,
        allow_first_frame=allow_first_frame,
        convert_to_srgb=convert_to_srgb,
        max_pixels=max_pixels,
        max_memory_bytes=max_memory_bytes,
    )


def decode_frames(
    source: SourceLike,
    *,
    format: Optional[str] = None,
    max_frames: Optional[int] = None,
    max_pixels: Optional[int] = None,
) -> list[AnimationFrame]:
    """Decode all frames of an animated image (GIF, WebP, APNG, AVIF, JXL)."""
    return _decode_frames_bytes(
        _read_source(source),
        format=format,
        max_frames=max_frames,
        max_pixels=max_pixels,
    )


def encode_animation(
    frames: Iterable[Union[AnimationFrame, np.ndarray, Tuple[np.ndarray, int]]],
    format: str,
    *,
    durations_ms: Optional[Sequence[int]] = None,
    default_duration_ms: int = 100,
    loop_count: Optional[int] = 0,
    quality: Optional[float] = None,
    lossless: bool = False,
    effort: Optional[int] = None,
    speed: Optional[str] = None,
) -> bytes:
    """Encode an animated sequence to GIF, WebP, PNG (APNG), AVIF, or JXL."""
    arrays: list[np.ndarray] = []
    durs: list[int] = []
    frame_list = list(frames)
    for idx, item in enumerate(frame_list):
        if isinstance(item, AnimationFrame):
            arrays.append(item.pixels)
            durs.append(durations_ms[idx] if durations_ms is not None else item.duration_ms)
        elif isinstance(item, tuple) and len(item) == 2:
            arr_like, dur = item
            arrays.append(arr_like if isinstance(arr_like, np.ndarray) else np.asarray(arr_like))
            durs.append(int(dur))
        else:
            arrays.append(item if isinstance(item, np.ndarray) else np.asarray(item))
            durs.append(
                int(durations_ms[idx]) if durations_ms is not None else int(default_duration_ms)
            )
    return _encode_animation_arrays(
        arrays,
        durs,
        format,
        loop_count=loop_count,
        quality=quality,
        lossless=lossless,
        effort=effort,
        speed=speed,
    )


__all__ = [
    "AnimationFrame",
    "CodecError",
    "DecodedImage",
    "ImageInfo",
    "InvalidInputError",
    "LimitExceededError",
    "UnrecognizedFormatError",
    "UnsupportedFormatError",
    "decode",
    "decode_array",
    "decode_frames",
    "encode",
    "encode_animation",
    "probe",
    "save",
    "supported_formats",
    "transcode",
]

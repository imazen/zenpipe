# Performance

## zenfilters packed sRGB u8 passthrough

Paired Zenbench measurements of the byte-to-plane scatter in isolation.
Both variants reuse the output planes and apply the same normalization.
Runs used release defaults, 12 rounds per case, and the same source and
destination lengths. CPU placement was unverified on Apple M6. These
means are for 349,441 pixels and exclude filter execution and allocation.

| Output planes | Apple M6 | Ryzen 9 7950X |
| --- | ---: | ---: |
| RGB from RGB | 219.8 → 53.9 µs | 345.3 → 61.1 µs |
| RGB from RGBA | 220.5 → 56.5 µs | 369.2 → 63.5 µs |
| RGBA from RGBA | 244.0 → 81.9 µs | 464.2 → 82.7 µs |

The ARM run used Rust 1.99.1. The x86 run used Rust 1.100.1. Fixed-size
pixel arrays expose a constant interleave width to the optimizer. The
RGBA loop writes alpha in the same pass as RGB.

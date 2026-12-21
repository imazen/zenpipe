//! Watermark layout: gravity, margins, constraint modes.
//!
//! Pure geometry types live in [`zenlayout::watermark`] and are re-exported
//! here for backwards compatibility. Compositing is done by the pipeline
//! (via [`NodeOp::Overlay`](crate::graph::NodeOp::Overlay) or
//! [`NodeOp::Materialize`](crate::graph::NodeOp::Materialize) nodes).

pub use zenlayout::watermark::{FitBox, FitMode, Gravity, WatermarkLayout, WatermarkPlacement};

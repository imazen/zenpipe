use zencodec::encode::{
    BoxedError, DynEncodeJob, DynEncoder, DynRowEncoder, EncodeDeclaration, EncodeOutput,
    EncodePlan, OutputBuffer, OutputTiming,
};
use zenpixels::{PixelFormat, PixelView, PixelViewMut};

#[derive(Clone, Copy, Default)]
pub enum Failure {
    #[default]
    None,
    Push,
    Finish,
}

/// Deliberately permissive about protocol state: the sink must enforce its own
/// state even when a downstream implementation accepts another declaration.
#[derive(Default)]
pub struct TestEncoder {
    pub failure: Failure,
    pub buffered: bool,
    pub output: OutputBuffer,
}

impl TestEncoder {
    fn result(self) -> EncodeOutput {
        EncodeOutput::new(self.output.into_remaining(), zencodec::ImageFormat::Pnm)
    }
}

impl TestEncoder {
    fn preferred_strip_height(&self) -> u32 {
        1
    }

    fn encode(mut self, pixels: PixelView<'_>) -> Result<EncodeOutput, BoxedError> {
        self.output.vec_mut().push(b'H');
        self.push_rows(pixels)?;
        self.finish()
    }

    fn begin(&mut self, _: u32, _: u32, _: PixelFormat) -> Result<OutputTiming, BoxedError> {
        self.output.vec_mut().push(b'H');
        Ok(if self.buffered {
            OutputTiming::AT_FINISH
        } else {
            OutputTiming::streaming(0)
        })
    }

    fn pending_output(&self) -> &[u8] {
        if self.buffered {
            &[]
        } else {
            self.output.pending()
        }
    }

    fn consume_output(&mut self, n: usize) {
        self.output.consume(n);
    }

    fn take_output(&mut self, into: &mut Vec<u8>) {
        if !self.buffered {
            self.output.take_into(into);
        }
    }

    fn push_rows(&mut self, rows: PixelView<'_>) -> Result<(), BoxedError> {
        if matches!(self.failure, Failure::Push) {
            return Err("injected push failure".into());
        }
        for y in 0..rows.height() {
            self.output.vec_mut().extend_from_slice(rows.row(y));
        }
        Ok(())
    }

    fn finish(mut self) -> Result<EncodeOutput, BoxedError> {
        if matches!(self.failure, Failure::Finish) {
            return Err("injected finish failure".into());
        }
        self.output.vec_mut().push(b'F');
        Ok(self.result())
    }
}

impl DynEncoder for TestEncoder {
    fn encode(self: Box<Self>, pixels: PixelView<'_>) -> Result<EncodeOutput, BoxedError> {
        TestEncoder::encode(*self, pixels)
    }
    fn encode_in_place(self: Box<Self>, _: PixelViewMut<'_>) -> Result<EncodeOutput, BoxedError> {
        Err("unused test path".into())
    }
}

impl DynEncodeJob for TestEncoder {
    fn set_pulse(&mut self, _: zencodec::how_far::SharedPulse) {
        panic!("unused test path");
    }
    fn set_limits(&mut self, _: zencodec::ResourceLimits) {
        panic!("unused test path");
    }
    fn set_unfiltered_metadata(&mut self, _: zencodec::Metadata) {
        panic!("unused test path");
    }
    fn set_canvas_size(&mut self, _: u32, _: u32) {
        panic!("unused test path");
    }
    fn set_loop_count(&mut self, _: Option<u32>) {
        panic!("unused test path");
    }
    fn extensions(&self) -> Option<&dyn std::any::Any> {
        None
    }
    fn extensions_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        None
    }
    fn into_encoder(self: Box<Self>) -> Result<Box<dyn DynEncoder>, BoxedError> {
        Ok(self)
    }
    fn into_row_encoder(
        mut self: Box<Self>,
        decl: &EncodeDeclaration,
    ) -> Result<Box<dyn DynRowEncoder>, BoxedError> {
        let timing = self.begin(decl.width, decl.height, decl.pixel_format.clone())?;
        Ok(Box::new(TestRows {
            inner: *self,
            plan: EncodePlan::rows(timing),
        }))
    }
    fn into_animation_frame_encoder(
        self: Box<Self>,
    ) -> Result<Box<dyn zencodec::encode::DynAnimationFrameEncoder>, BoxedError> {
        Err("unused test path".into())
    }
}

struct TestRows {
    inner: TestEncoder,
    plan: EncodePlan,
}
impl DynRowEncoder for TestRows {
    fn plan(&self) -> &EncodePlan {
        &self.plan
    }
    fn preferred_strip_height(&self) -> u32 {
        self.inner.preferred_strip_height()
    }
    fn push_rows(&mut self, rows: PixelView<'_>) -> Result<(), BoxedError> {
        self.inner.push_rows(rows)
    }
    fn pending_output(&self) -> &[u8] {
        self.inner.pending_output()
    }
    fn consume_output(&mut self, n: usize) {
        self.inner.consume_output(n);
    }
    fn take_output(&mut self, into: &mut Vec<u8>) {
        self.inner.take_output(into);
    }
    fn finish_output(
        self: Box<Self>,
    ) -> Result<zencodec::output_patch::OutputFinish<EncodeOutput>, BoxedError> {
        self.inner
            .finish()
            .map(zencodec::output_patch::OutputFinish::forward)
    }
}

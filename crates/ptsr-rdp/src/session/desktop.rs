//! The active read loop. Kept independent of the login backend: the gateway
//! harness compiles this same source with an in-memory stream and no devices.
use super::{ActiveFrames, DesktopState, Failure, Step, TlsStream};
use ptsr_model::rdp::Screen;
use std::task::Poll;

pub struct Desktop {
    pub(super) frames: ActiveFrames<TlsStream>,
    pub(super) state: DesktopState,
    pub(super) closed: bool,
}

impl Desktop {
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub(super) fn close(&mut self) {
        self.closed = true;
        self.finish_channels();
    }

    pub fn advance(&mut self, screen: &Screen) -> Result<Step, Failure> {
        if self.closed {
            return Ok(Step::Closed);
        }
        let result = after_inbound(self.advance_once(screen), || self.send_audio_input());
        if !matches!(result, Ok(Step::Idle | Step::Updated)) {
            self.close();
        }
        result
    }

    fn advance_once(&mut self, screen: &Screen) -> Result<Step, Failure> {
        match self.frames.poll_frame()? {
            Poll::Pending => Ok(Step::Idle),
            Poll::Ready(None) => Ok(Step::Closed),
            Poll::Ready(Some(action)) => self.process_frame(screen, action),
        }
    }
}

/// A pending inbound read still owes the microphone a tick. Always return
/// control to the input/graphics loop after one bounded capture batch.
pub(super) fn after_inbound(
    inbound: Result<Step, Failure>,
    send_audio: impl FnOnce() -> Result<(), Failure>,
) -> Result<Step, Failure> {
    let step = inbound?;
    if step != Step::Closed {
        send_audio()?;
    }
    Ok(step)
}

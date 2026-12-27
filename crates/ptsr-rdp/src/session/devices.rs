use super::ActiveStage;
#[cfg(any(windows, target_os = "linux"))]
use super::{Failure, urbdrc::UsbDvc};

/// The listener and the stage on which it is installed have one owner.
pub(super) struct Channels {
    stage: ActiveStage,
    #[cfg(any(windows, target_os = "linux"))]
    usb: Option<UsbDvc>,
    #[cfg(all(debug_assertions, any(windows, target_os = "linux")))]
    inert: bool,
}

impl Channels {
    pub(super) fn new(stage: ActiveStage) -> Self {
        Self {
            stage,
            #[cfg(any(windows, target_os = "linux"))]
            usb: None,
            #[cfg(all(debug_assertions, any(windows, target_os = "linux")))]
            inert: false,
        }
    }
}

impl std::ops::Deref for Channels {
    type Target = ActiveStage;

    fn deref(&self) -> &ActiveStage {
        &self.stage
    }
}

impl std::ops::DerefMut for Channels {
    fn deref_mut(&mut self) -> &mut ActiveStage {
        &mut self.stage
    }
}

#[cfg(any(windows, target_os = "linux"))]
impl Channels {
    #[cfg(debug_assertions)]
    pub(super) fn inert(stage: ActiveStage) -> Self {
        Self {
            inert: true,
            ..Self::new(stage)
        }
    }

    pub(super) fn attach_usb(
        &mut self,
        usb: UsbDvc,
    ) -> Result<(), ptsr_model::rdp::peripheral::Refusal> {
        use ptsr_model::rdp::peripheral::Refusal;
        if self.usb.is_some() {
            return Err(Refusal::Denied);
        }
        let dynamic = self
            .stage
            .get_svc_processor_mut::<ironrdp_dvc::DrdynvcClient>()
            .ok_or(Refusal::Unsupported)?;
        #[cfg(debug_assertions)]
        let usb = {
            let mut usb = usb;
            usb.probe_target = self.inert;
            usb
        };
        usb.attach(dynamic)?;
        self.usb = Some(usb);
        Ok(())
    }

    pub(super) fn send_usb(
        &mut self,
        write: impl FnOnce(&[u8]) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        if let Some(usb) = &self.usb
            && usb.pump(&mut self.stage, write)?
        {
            self.release_usb();
        }
        Ok(())
    }

    pub(super) fn release_usb(&mut self) {
        self.usb = None;
    }
}

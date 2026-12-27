//! In-memory cross-crate receiver. No hardware, sockets or login.
use super::*;
use crate::session::peripheral::PeripheralBackend;
use crate::session::{ActiveStageBuilder, auth, devices::Channels};
use ironrdp_svc::{StaticChannelSet, SvcProcessor};
use std::sync::atomic::AtomicUsize;

struct Inert(Arc<AtomicUsize>);
impl Endpoint for Inert {
    fn probe_only(&self) -> bool {
        true
    }

    fn active_configuration(&self) -> Option<Vec<u8>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Some(vec![1])
    }

    fn read(&self, request: Read) -> Transfer {
        assert!(matches!(request, Read::ActiveConfiguration));
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Some(vec![1]) })
    }
}

pub fn catalog(base: Arc<dyn PeripheralBackend>, reads: Arc<AtomicUsize>) -> Arc<UsbCatalog> {
    UsbCatalog::inert(base, Arc::new(move |_| Ok(Box::new(Inert(reads.clone())))))
}

/// Only accepts an inert endpoint. No TLS wire is constructed.
pub struct Receiver {
    pub(in crate::session) stage: Channels,
}

#[test]
fn d6_shared_stage_owner() {
    use std::any::TypeId;
    fn check<T: 'static>(_: fn(&crate::session::Desktop) -> &T, _: &T) {
        assert_eq!(TypeId::of::<T>(), TypeId::of::<Channels>());
    }
    let mut peer = Receiver::shared();
    let denied = peer.receive(b"\x10\x07URBDRC\0");
    assert_eq!(denied.last().unwrap(), &[16, 7, 1, 0, 0, 192]);
    check(|desktop| &desktop.state.stage, &peer.stage);
}

impl Receiver {
    pub fn shared() -> Self {
        let mut static_channels = StaticChannelSet::new();
        static_channels.insert(auth::dynamic_channels());
        let key = static_channels.keys().next().unwrap();
        static_channels.attach_channel_id_by_key(key, 1004);
        let stage = ActiveStageBuilder {
            static_channels,
            user_channel_id: 1001,
            io_channel_id: 1003,
            message_channel_id: None,
            share_id: 1,
            compression_type: None,
            enable_server_pointer: false,
            pointer_software_rendering: false,
        }
        .build();
        Self {
            stage: Channels::inert(stage),
        }
    }

    pub fn receive(&mut self, frame: &[u8]) -> Vec<Vec<u8>> {
        let dynamic = self.stage.get_svc_processor_mut::<DrdynvcClient>().unwrap();
        let mut output: Vec<_> = dynamic
            .process(frame)
            .unwrap()
            .into_iter()
            .map(|m| m.encode_unframed_pdu().unwrap())
            .collect();
        self.stage
            .send_usb(|bytes| {
                output.push(bytes.to_vec());
                Ok(())
            })
            .unwrap();
        output
    }
}

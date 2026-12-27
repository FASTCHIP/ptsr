//! Two strictly scoped lab firmware profiles. Never select by class or VID/PID alone.
use std::pin::Pin;
use std::time::Duration;

use nusb::transfer::{ControlIn, ControlType, Recipient};
use nusb::{DeviceInfo, Interface, MaybeFuture, Speed};
use ptsr_model::rdp::peripheral::{Descriptor, Permit, Refusal};

// USB 1.1 full speed, no strings, one configuration, interface 0 only,
// no alternate settings, class-specific descriptors or non-control endpoints.
pub(super) const DEVICE: [u8; 18] = [
    18, 1, 0x10, 1, 0xff, 0x54, 1, 8, 9, 0x12, 1, 0, 0, 1, 0, 0, 0, 1,
];
pub(super) const CONFIG: [u8; 18] = [
    9, 2, 18, 0, 1, 1, 0, 0x80, 25, 9, 4, 0, 0, 0, 0xff, 0x54, 1, 0,
];

pub(super) const BULK_DEVICE: [u8; 18] = [
    18, 1, 0x10, 1, 0xff, 0x54, 2, 8, 9, 0x12, 2, 0, 0, 1, 0, 0, 0, 1,
];
pub(super) const BULK_CONFIG: [u8; 32] = [
    9, 2, 32, 0, 1, 1, 0, 0x80, 25, 9, 4, 0, 0, 2, 0xff, 0x54, 2, 0, 7, 5, 0x81, 2, 64, 0, 0, 7, 5,
    2, 2, 64, 0, 0,
];
pub(super) fn descriptor(id: u32) -> Option<Descriptor> {
    Descriptor::ep0_fixture(id)
}

pub(super) fn matches(device: &[u8], active: &[u8], speed: Option<Speed>) -> bool {
    device == DEVICE && active == CONFIG && speed == Some(Speed::Full)
}

pub(super) fn candidate(info: &DeviceInfo) -> bool {
    #[cfg(windows)]
    if !info
        .driver()
        .is_some_and(|d| d.eq_ignore_ascii_case("winusb"))
    {
        return false;
    }
    matches!(
        (info.vendor_id(), info.product_id(), info.protocol()),
        (0x1209, 1, 1) | (0x1209, 2, 2)
    ) && (info.usb_version(), info.device_version()) == (0x0110, 0x0100)
        && info.speed() == Some(Speed::Full)
        && (info.class(), info.subclass(), info.protocol()) == (0xff, 0x54, info.protocol())
        && info.interfaces().count() == 1
        && info.interfaces().all(|i| {
            (i.interface_number(), i.class(), i.subclass(), i.protocol())
                == (0, 0xff, 0x54, info.protocol())
        })
}

#[derive(Clone, Copy)]
pub(super) enum Read {
    Device,
    BulkDevice,
    BulkConfiguration,
    Configuration,
    ActiveConfiguration,
    DeviceStatus,
    InterfaceStatus,
    AlternateSetting,
}

impl Read {
    pub(super) fn expected(self) -> &'static [u8] {
        match self {
            Self::Device => &DEVICE,
            Self::BulkDevice => &BULK_DEVICE,
            Self::BulkConfiguration => &BULK_CONFIG,
            Self::Configuration => &CONFIG,
            Self::ActiveConfiguration => &[1],
            // Single bus-powered interface, no wakeup or alternate setting.
            Self::DeviceStatus | Self::InterfaceStatus => &[0, 0],
            Self::AlternateSetting => &[0],
        }
    }
}

pub(super) type Transfer = Pin<Box<dyn Future<Output = Option<Vec<u8>>> + Send>>;

pub(super) trait Endpoint: Send {
    #[cfg(debug_assertions)]
    fn probe_only(&self) -> bool {
        false
    }

    fn active_configuration(&self) -> Option<Vec<u8>>;
    fn read(&self, request: Read) -> Transfer;
    fn bulk(&self, _input: bool, _n: usize, _data: &[u8]) -> Option<Transfer> {
        None
    }
}

impl Read {
    fn setup(self) -> ControlIn {
        // Never forward a server-supplied setup packet or buffer length.
        let (code, value, length) = match self {
            Read::Device | Read::BulkDevice => (6, 0x0100, 18),
            Read::BulkConfiguration => (6, 0x0200, 32),
            Read::Configuration => (6, 0x0200, 18),
            Read::ActiveConfiguration => (8, 0, 1),
            Read::DeviceStatus | Read::InterfaceStatus => (0, 0, 2),
            Read::AlternateSetting => (10, 0, 1),
        };
        ControlIn {
            control_type: ControlType::Standard,
            recipient: match self {
                Read::InterfaceStatus | Read::AlternateSetting => Recipient::Interface,
                _ => Recipient::Device,
            },
            request: code,
            value,
            index: 0,
            length,
        }
    }
}

impl Endpoint for Interface {
    fn bulk(&self, input: bool, length: usize, data: &[u8]) -> Option<Transfer> {
        use nusb::transfer::{Buffer, Bulk, In, Out};
        if input {
            let mut ep = self.endpoint::<Bulk, In>(0x81).ok()?;
            if ep.max_packet_size() != 64 {
                return None;
            }
            ep.submit(Buffer::new(length.next_multiple_of(64)));
            Some(Box::pin(async move {
                let completed = ep.next_complete().await;
                completed.status.ok()?;
                (completed.actual_len <= length && completed.buffer.len() == completed.actual_len)
                    .then(|| completed.buffer.into_vec())
            }))
        } else {
            let mut ep = self.endpoint::<Bulk, Out>(2).ok()?;
            if ep.max_packet_size() != 64 || data.len() != length {
                return None;
            }
            ep.submit(Buffer::from(data.to_vec()));
            Some(Box::pin(async move {
                let completed = ep.next_complete().await;
                completed.status.ok()?;
                (completed.actual_len == length).then(Vec::new)
            }))
        }
    }

    fn active_configuration(&self) -> Option<Vec<u8>> {
        self.control_in(
            Read::ActiveConfiguration.setup(),
            Duration::from_millis(250),
        )
        .wait()
        .ok()
    }

    fn read(&self, request: Read) -> Transfer {
        let transfer = self.control_in(request.setup(), Duration::from_millis(250));
        Box::pin(async move { transfer.await.ok() })
    }
}

pub(super) fn open(info: DeviceInfo, permit: &Permit) -> Result<Box<dyn Endpoint>, Refusal> {
    if !permit.pending() || !candidate(&info) {
        return Err(Refusal::Mismatch);
    }
    let device = info.open().wait().map_err(|_| Refusal::Unavailable)?;
    let active = device
        .active_configuration()
        .map_err(|_| Refusal::Mismatch)?;
    let bulk = info.product_id() == 2;
    let expected = if bulk {
        Descriptor::bulk_pair(permit.descriptor().id())
    } else {
        descriptor(permit.descriptor().id())
    };
    let exact = if bulk {
        device.device_descriptor().as_bytes() == BULK_DEVICE
            && active.as_bytes() == BULK_CONFIG
            && device.speed() == Some(Speed::Full)
    } else {
        matches(
            device.device_descriptor().as_bytes(),
            active.as_bytes(),
            device.speed(),
        )
    };
    if expected.as_ref() != Some(permit.descriptor())
        || !exact
        || device.configurations().count() != 1
    {
        return Err(Refusal::Mismatch);
    }
    if !permit.pending() {
        return Err(Refusal::Revoked);
    }
    let interface = device
        .claim_interface(0)
        .wait()
        .map_err(|_| Refusal::AdapterError)?;
    if interface.get_alt_setting() != 0 || !permit.pending() {
        return Err(Refusal::Unavailable);
    }
    Ok(Box::new(interface))
}

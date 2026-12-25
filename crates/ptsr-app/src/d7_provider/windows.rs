//! Passive OS inventory only. Device IDs never leave the worker. No APDU,
//! key, certificate enumeration, system authentication or persistent storage.
use super::{Counts, LIMIT, Reply, Start, WAIT};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Devices::{
    Enumeration::DeviceInformation,
    SmartCards::{SmartCardReader, SmartCardReaderStatus},
};

static BUSY: AtomicBool = AtomicBool::new(false);
struct Slot;
impl Drop for Slot {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

pub(super) fn start(mut reply: Reply) -> Start {
    // One worker maximum, including cancellation in progress or a stalled driver.
    if BUSY.swap(true, Ordering::AcqRel) {
        return Err(std::io::ErrorKind::WouldBlock.into());
    }
    let slot = Slot;
    std::thread::Builder::new()
        .name("local-readers".into())
        .spawn(move || {
            let _slot = slot;
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
            else {
                return;
            };
            if let Some(counts) = runtime.block_on(inspect(&mut reply)) {
                let _ = reply.send(counts);
            }
        })
        .map(|_| ())
        .map_err(|_| std::io::Error::other("reader worker unavailable"))
}

async fn inspect(reply: &mut Reply) -> Option<Counts> {
    let end = tokio::time::Instant::now() + WAIT;
    macro_rules! read {
        ($call:expr) => {{
            if reply.is_closed() || tokio::time::Instant::now() >= end {
                return None;
            }
            match $call {
                Ok(op) => tokio::select! {
                    biased;
                    _ = reply.closed() => { let _ = op.Cancel(); return None; },
                    _ = tokio::time::sleep_until(end) => { let _ = op.Cancel(); return None; },
                    value = op.clone() => value.ok(),
                },
                Err(_) => None,
            }
        }};
    }
    if reply.is_closed() {
        return None;
    }
    let filter = SmartCardReader::GetDeviceSelector().ok()?;
    if filter.is_empty() {
        return None;
    }
    let collection = read!(DeviceInformation::FindAllAsyncAqsFilter(&filter))?;
    let size = collection.Size().ok()?;
    if size > LIMIT {
        return None;
    }
    let mut counts = Counts {
        unchecked: size,
        ..Default::default()
    };
    for i in 0..size {
        let Ok(info) = collection.GetAt(i) else {
            continue;
        };
        if !info.IsEnabled().unwrap_or(false) {
            continue;
        }
        let Ok(id) = info.Id() else { continue };
        if id.is_empty() {
            continue;
        }
        let Some(reader) = read!(SmartCardReader::FromIdAsync(&id)) else {
            continue;
        };
        if reader.DeviceId().ok().as_ref() != Some(&id)
            || read!(reader.GetStatusAsync()) != Some(SmartCardReaderStatus::Ready)
        {
            continue;
        }
        let Some(cards) = read!(reader.FindAllCardsAsync()) else {
            continue;
        };
        let Ok(number) = cards.Size() else { continue };
        if number == 0 {
            counts.empty += 1;
        } else {
            counts.occupied += 1;
        }
        counts.unchecked -= 1;
    }
    Some(counts)
}

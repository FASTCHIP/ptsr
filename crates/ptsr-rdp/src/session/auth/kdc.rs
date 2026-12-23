//! Limits for legacy exchange requests. No KDC connection is opened here.

pub(super) const LIMIT: usize = 1_048_576;

/// Keep framing regression coverage on an in-memory stream only.
#[cfg(test)]
pub(super) fn transfer(
    mut socket: impl std::io::Read + std::io::Write,
    mut request: &[u8],
    deadline: std::time::Instant,
    cancelled: &std::sync::atomic::AtomicBool,
) -> std::io::Result<Vec<u8>> {
    use std::io::{self, ErrorKind};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};
    let deadline = deadline.min(Instant::now() + Duration::from_secs(2));
    let remaining = || -> io::Result<Duration> {
        if cancelled.load(Ordering::Acquire) {
            return Err(ErrorKind::Interrupted.into());
        }
        deadline
            .checked_duration_since(Instant::now())
            .filter(|t| !t.is_zero())
            .ok_or_else(|| ErrorKind::TimedOut.into())
    };
    let retry = |e: &io::Error| {
        matches!(
            e.kind(),
            ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted
        )
    };
    while !request.is_empty() {
        remaining()?;
        match socket.write(request) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => request = &request[n..],
            Err(e) if retry(&e) => continue,
            Err(e) => return Err(e),
        }
    }
    let mut read = |mut dst: &mut [u8]| -> io::Result<()> {
        while !dst.is_empty() {
            remaining()?;
            match socket.read(dst) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(n) => dst = &mut dst[n..],
                Err(e) if retry(&e) => continue,
                Err(e) => return Err(e),
            }
        }
        remaining().map(|_| ())
    };
    let mut prefix = [0; 4];
    read(&mut prefix)?;
    let size = u32::from_be_bytes(prefix) as usize;
    if !(1..=LIMIT).contains(&size) {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut reply = vec![0; size + 4];
    reply[..4].copy_from_slice(&prefix);
    read(&mut reply[4..])?;
    Ok(reply)
}

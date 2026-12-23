//! Blocking peer operations run on spawn_blocking, never on a Tokio worker.
//! Keep the original async stream and its runtime; no relay socket or redial.
use super::{cancelled, peer};
use std::cell::{Cell, RefCell};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::runtime::Handle;
use tokio::sync::watch;

struct Tunnel<S> {
    stream: RefCell<Option<S>>,
    address: SocketAddr,
    runtime: Handle,
    stop: watch::Receiver<bool>,
    read: Cell<Option<Duration>>,
    write: Cell<Option<Duration>>,
}

pub(super) fn channel<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    stream: S,
    address: SocketAddr,
    stop: watch::Receiver<bool>,
) -> peer::Channel {
    peer::Channel::new(Box::new(Tunnel {
        stream: RefCell::new(Some(stream)),
        address,
        runtime: Handle::current(),
        stop,
        read: Cell::new(Some(Duration::from_secs(8))),
        write: Cell::new(Some(Duration::from_secs(8))),
    }))
}

fn wait<T>(
    runtime: &Handle,
    stop: &mut watch::Receiver<bool>,
    limit: Option<Duration>,
    io: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    runtime.block_on(async {
        tokio::select! {
            biased;
            _ = cancelled(stop) => Err(ErrorKind::ConnectionAborted.into()),
            result = async {
                match limit {
                    Some(d) => tokio::time::timeout(d, io).await.map_err(|_| io::Error::from(ErrorKind::TimedOut))?,
                    None => io.await,
                }
            } => result,
        }
    })
}

impl<S: AsyncRead + Unpin> Read for Tunnel<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let stream = self
            .stream
            .get_mut()
            .as_mut()
            .ok_or(ErrorKind::NotConnected)?;
        if buf.is_empty() {
            return Ok(0);
        }
        wait(
            &self.runtime,
            &mut self.stop,
            self.read.get(),
            stream.read(buf),
        )
    }
}

impl<S: AsyncWrite + Unpin> Write for Tunnel<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let stream = self
            .stream
            .get_mut()
            .as_mut()
            .ok_or(ErrorKind::NotConnected)?;
        if buf.is_empty() {
            return Ok(0);
        }
        wait(
            &self.runtime,
            &mut self.stop,
            self.write.get(),
            stream.write(buf),
        )
    }

    fn flush(&mut self) -> io::Result<()> {
        let stream = self
            .stream
            .get_mut()
            .as_mut()
            .ok_or(ErrorKind::NotConnected)?;
        wait(
            &self.runtime,
            &mut self.stop,
            self.write.get(),
            stream.flush(),
        )
    }
}

fn set_limit(slot: &Cell<Option<Duration>>, limit: Option<Duration>) -> io::Result<()> {
    if limit == Some(Duration::ZERO) {
        return Err(ErrorKind::InvalidInput.into());
    }
    slot.set(limit);
    Ok(())
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> peer::Transport for Tunnel<S> {
    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.address)
    }

    fn set_read_timeout(&self, limit: Option<Duration>) -> io::Result<()> {
        set_limit(&self.read, limit)
    }

    fn set_write_timeout(&self, limit: Option<Duration>) -> io::Result<()> {
        set_limit(&self.write, limit)
    }

    fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        if how != Shutdown::Both {
            return Err(ErrorKind::Unsupported.into());
        }
        // Channel::drop can also run on an async worker. GwClient::drop aborts
        // its background task without blocking that worker on a close handshake.
        self.stream.borrow_mut().take();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peer::Transport;

    #[tokio::test]
    async fn mstsgu_local_address_deadlines_and_disconnect() {
        let (stream, _other) = tokio::io::duplex(1);
        let (signal, stop) = watch::channel(false);
        let address = SocketAddr::from(([192, 0, 2, 1], 5000));
        tokio::task::spawn_blocking(move || {
            let mut link = Tunnel {
                stream: RefCell::new(Some(stream)),
                address,
                runtime: Handle::current(),
                stop,
                read: Cell::new(None),
                write: Cell::new(None),
            };
            assert_eq!(link.local_addr().unwrap(), address);
            let short = Some(Duration::from_millis(10));
            link.set_read_timeout(short).unwrap();
            link.set_write_timeout(short).unwrap();
            assert_eq!(link.read(&mut [0]).unwrap_err().kind(), ErrorKind::TimedOut);
            assert_eq!(link.write(&[1]).unwrap(), 1);
            assert_eq!(link.write(&[2]).unwrap_err().kind(), ErrorKind::TimedOut);
            drop(signal);
            assert_eq!(
                link.flush().unwrap_err().kind(),
                ErrorKind::ConnectionAborted
            );
            link.shutdown(Shutdown::Both).unwrap();
            assert_eq!(
                link.read(&mut [0]).unwrap_err().kind(),
                ErrorKind::NotConnected
            );
        })
        .await
        .unwrap();
    }
}

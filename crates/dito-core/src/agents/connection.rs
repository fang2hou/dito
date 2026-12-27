use std::io::{self, ErrorKind};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::UnixStream;
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

/// The stream of one agent, which closes two gaps rmcp leaves open. An answer the agent does not read would hold the
/// connection open after agent access is switched off, and a tool that waits would hear only seconds later that its
/// agent has left.
pub(super) struct Connection {
    stream: UnixStream,
    switched_off: Pin<Box<WaitForCancellationFutureOwned>>,
    left: CancellationToken,
}

impl Connection {
    /// `left` is cancelled when the agent stops sending. An answer that is ready by then is still written, because an
    /// agent may close only its own direction.
    pub(super) fn new(stream: UnixStream, switched_off: CancellationToken, left: CancellationToken) -> Self {
        Self { stream, switched_off: Box::pin(switched_off.cancelled_owned()), left }
    }
}

impl AsyncRead for Connection {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let read = ready!(Pin::new(&mut self.stream).poll_read(cx, buf));
        if read.is_err() || buf.filled().len() == before {
            self.left.cancel();
        }
        Poll::Ready(read)
    }
}

impl AsyncWrite for Connection {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        if self.switched_off.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(ErrorKind::BrokenPipe.into()));
        }
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

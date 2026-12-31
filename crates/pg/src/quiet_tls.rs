//! TLS that ends a session by closing the connection, without TLS's own
//! goodbye (`close_notify`).
//!
//! On disconnect the client sends Postgres's `Terminate`, then shuts the stream
//! down, and the TLS layer sends `close_notify`. The server exits as soon as it
//! reads `Terminate`, with the `close_notify` still unread, so the operating
//! system answers with a reset instead of a normal close. Most paths don't mind,
//! but `kubectl port-forward` treats a reset from the database as fatal and quits
//! ("lost connection to pod"). `Terminate` already ends the conversation, so
//! skipping `close_notify` loses nothing; the TCP connection still closes.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres::tls::{ChannelBinding, MakeTlsConnect, TlsConnect, TlsStream};

#[derive(Clone)]
pub struct QuietClose<M>(pub M);

impl<S, M: MakeTlsConnect<S>> MakeTlsConnect<S> for QuietClose<M>
where
    M::TlsConnect: Send + 'static,
    <M::TlsConnect as TlsConnect<S>>::Future: Send + 'static,
    S: Send + 'static,
{
    type Stream = QuietStream<M::Stream>;
    type TlsConnect = QuietConnect<M::TlsConnect>;
    type Error = M::Error;

    fn make_tls_connect(&mut self, domain: &str) -> Result<Self::TlsConnect, Self::Error> {
        self.0.make_tls_connect(domain).map(QuietConnect)
    }
}

pub struct QuietConnect<T>(T);

impl<S, T> TlsConnect<S> for QuietConnect<T>
where
    T: TlsConnect<S> + Send + 'static,
    T::Future: Send + 'static,
    S: Send + 'static,
{
    type Stream = QuietStream<T::Stream>;
    type Error = T::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Stream, Self::Error>> + Send>>;

    fn connect(self, stream: S) -> Self::Future {
        let connecting = self.0.connect(stream);
        Box::pin(async move { connecting.await.map(QuietStream) })
    }
}

pub struct QuietStream<S>(S);

impl<S: AsyncRead + Unpin> AsyncRead for QuietStream<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for QuietStream<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    /// Flush what's written (the `Terminate`), but send no `close_notify`; the
    /// connection closes when the stream is dropped.
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
}

impl<S: TlsStream + Unpin> TlsStream for QuietStream<S> {
    fn channel_binding(&self) -> ChannelBinding {
        self.0.channel_binding()
    }
}

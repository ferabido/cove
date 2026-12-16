//! A byte stream over a reader: what a download hands to an interface.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures_core::Stream;
use tokio::io::{AsyncRead, ReadBuf};

use super::ObjectReader;

/// The size of the chunks.
const CHUNK: usize = 64 * 1024;

/// The content of a file as chunks, read as the consumer takes them (memory stays at one chunk).
pub struct ByteStream {
    reader: ObjectReader,
    done: bool,
}

impl ByteStream {
    pub(crate) fn new(reader: ObjectReader) -> Self {
        Self { reader, done: false }
    }
}

impl Stream for ByteStream {
    type Item = io::Result<Vec<u8>>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.done {
            return Poll::Ready(None);
        }
        let mut buffer = vec![0_u8; CHUNK];
        let mut read = ReadBuf::new(&mut buffer);
        match Pin::new(&mut self.reader).poll_read(cx, &mut read) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(error)) => {
                self.done = true;
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(Ok(())) => {
                let filled = read.filled().len();
                if filled == 0 {
                    self.done = true;
                    return Poll::Ready(None);
                }
                buffer.truncate(filled);
                Poll::Ready(Some(Ok(buffer)))
            }
        }
    }
}

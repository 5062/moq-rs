// SPDX-FileCopyrightText: 2024-2026 Cloudflare Inc., Luke Curley, Mike English and contributors
// SPDX-FileCopyrightText: 2023-2024 Luke Curley and contributors
// SPDX-License-Identifier: MIT OR Apache-2.0

use std::io;

use crate::coding::{Encode, EncodeError};

use super::{SessionError, SessionId};
use crate::trace;
use bytes::Buf;

pub struct Writer {
    session_id: SessionId,
    stream: web_transport::SendStream,
    buffer: bytes::BytesMut,
    /// Absolute stream offset of the next byte to write.
    ///
    /// Only the tracing build advances or reads it.
    #[cfg(feature = "trace")]
    offset: u64,
}

impl Writer {
    /// Wait for FIN acknowledgement, peer STOP_SENDING or session closure.
    pub async fn closed(&mut self) -> Result<Option<u32>, SessionError> {
        Ok(self.stream.closed().await?)
    }

    pub fn new(session_id: SessionId, stream: web_transport::SendStream) -> Self {
        // WebTransport prefixes each stream, so application byte zero sits at a
        // non-zero transport offset.
        #[cfg(feature = "trace")]
        let offset = stream.stream_id().map_or(0, |id| id.offset());
        Self {
            session_id,
            stream,
            buffer: Default::default(),
            #[cfg(feature = "trace")]
            offset,
        }
    }

    /// The id of the session that owns this stream.
    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    /// Absolute byte offset of the next byte to be written on this stream.
    pub(crate) fn offset(&self) -> u64 {
        #[cfg(feature = "trace")]
        {
            self.offset
        }
        #[cfg(not(feature = "trace"))]
        {
            0
        }
    }

    /// Transport stream identifier, when the transport exposes one.
    pub(crate) fn stream_id(&self) -> Option<u64> {
        #[cfg(feature = "trace")]
        {
            self.stream.stream_id().map(|id| id.id())
        }
        #[cfg(not(feature = "trace"))]
        {
            None
        }
    }

    /// Count bytes the transport accepted, as soon as it accepts them, so the
    /// offset stays exact even when a later write in the same call fails.
    #[cfg_attr(not(feature = "trace"), allow(unused_variables))]
    fn advance(&mut self, amount: usize) {
        #[cfg(feature = "trace")]
        {
            self.offset += amount as u64;
        }
    }

    pub async fn encode<T: Encode>(&mut self, msg: &T) -> Result<(), SessionError> {
        self.buffer.clear();
        tracing::trace!(
            "[WRITER] encode: encoding {} to buffer",
            std::any::type_name::<T>()
        );

        msg.encode(&mut self.buffer)?;
        let encoded_len = self.buffer.len();
        tracing::trace!(
            "[WRITER] encode: encoded {} ({} bytes), sending to stream",
            std::any::type_name::<T>(),
            encoded_len
        );

        let mut total_written = 0;
        while !self.buffer.is_empty() {
            let written = trace::transport_call(self.stream.write_buf(&mut self.buffer)).await?;
            total_written += written;
            self.advance(written);
            tracing::trace!(
                "[WRITER] encode: wrote {} bytes to stream (total={}/{}, remaining={})",
                written,
                total_written,
                encoded_len,
                self.buffer.len()
            );
        }

        tracing::trace!(
            "[WRITER] encode: finished sending {} ({} bytes total)",
            std::any::type_name::<T>(),
            total_written
        );

        Ok(())
    }

    pub async fn write(&mut self, buf: &[u8]) -> Result<(), SessionError> {
        tracing::trace!("[WRITER] write: writing {} bytes to stream", buf.len());

        let mut cursor = io::Cursor::new(buf);
        let total_len = buf.len();
        let mut total_written = 0;

        while cursor.has_remaining() {
            let size = trace::transport_call(self.stream.write_buf(&mut cursor)).await?;
            if size == 0 {
                tracing::error!(
                    session_id = %self.session_id,
                    "[WRITER] write: ERROR - wrote 0 bytes with {} bytes remaining",
                    cursor.remaining()
                );
                return Err(EncodeError::More(cursor.remaining()).into());
            }
            total_written += size;
            self.advance(size);
            tracing::trace!(
                "[WRITER] write: wrote {} bytes (total={}/{}, remaining={})",
                size,
                total_written,
                total_len,
                cursor.remaining()
            );
        }

        tracing::trace!("[WRITER] write: finished writing {} bytes", total_written);

        Ok(())
    }

    pub(super) fn finish(&mut self) -> Result<(), SessionError> {
        self.stream.finish()?;
        Ok(())
    }

    pub(super) fn reset(&mut self, code: u32) {
        self.stream.reset(code);
    }
}

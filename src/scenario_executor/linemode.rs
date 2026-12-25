use std::{
    io::IoSlice,
    pin::Pin,
    task::{ready, Poll},
};

use rhai::{Dynamic, Engine, NativeCallContext};
use tokio::io::ReadBuf;
use tracing::{debug, warn};

use crate::scenario_executor::utils1::{ExtractHandleOrFail, HandleExt, IsControlFrame, SimpleErr};

use super::{
    types::{
        BufferFlag, BufferFlags, DatagramRead, DatagramSocket, DatagramWrite, Handle, PacketRead,
        PacketReadResult, PacketWrite, StreamRead, StreamSocket, StreamWrite,
    },
    utils1::RhResult,
};

struct ReadLineChunks {
    inner: StreamRead,
    separator: u8,
    separator_n: usize,
    inline: bool,
    /// Do not finish the message of a last line that has no separator at the end
    strict: bool,
    /// Do not warn when finishing the message of such a line
    no_incomplete_line_warning: bool,

    /// Bytes read from the inner stream, but not yet scanned
    unprocessed_bytes: usize,
    /// Bytes that match `self.separator`, but not yet returned upstream as a part of a slice
    separator_bytes_in_a_row: usize,
    /// Offset. Relevant when one inner read leads to multiple returned frames.
    offset: usize,
    /// Last returned chunk was a non-final one, i.e. the message is not finished yet
    unfinished_message: bool,
    /// Inner stream has already returned EOF
    eof: bool,
}

impl ReadLineChunks {
    pub fn new(
        inner: StreamRead,
        separator: u8,
        separator_n: usize,
        inline: bool,
        strict: bool,
        no_incomplete_line_warning: bool,
    ) -> Self {
        Self {
            inner,
            separator,
            separator_n,
            inline,
            strict,
            no_incomplete_line_warning,
            unprocessed_bytes: 0,
            separator_bytes_in_a_row: 0,
            offset: 0,
            unfinished_message: false,
            eof: false,
        }
    }
}

impl PacketRead for ReadLineChunks {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut [u8],
    ) -> Poll<std::io::Result<PacketReadResult>> {
        let this = self.get_mut();
        assert!(this.separator_n < buf.len());

        if this.unprocessed_bytes == 0 {
            if this.eof {
                return Poll::Ready(Ok(PacketReadResult {
                    flags: BufferFlag::Eof.into(),
                    buffer_subset: 0..0,
                }));
            }
            assert!(this.separator_bytes_in_a_row < this.separator_n);

            // if there is unfinished possible separator in the middle,
            // prepend it to the buffer
            this.offset = this.separator_bytes_in_a_row;
            buf[0..this.offset].fill(this.separator);

            let sr = Pin::new(&mut this.inner);
            let mut rb = ReadBuf::new(&mut buf[this.offset..]);

            ready!(tokio::io::AsyncRead::poll_read(sr, cx, &mut rb))?;
            this.unprocessed_bytes = rb.filled().len();
            if this.unprocessed_bytes == 0 {
                this.eof = true;
                if this.unfinished_message && !this.strict {
                    // The last line has no separator at the end.
                    // Finish its message instead of leaving it incomplete
                    // (strict mode leaves it unfinished on purpose).
                    if !this.no_incomplete_line_warning {
                        warn!("Sending possibly incomplete line.");
                    }
                    this.unfinished_message = false;
                    return Poll::Ready(Ok(PacketReadResult {
                        flags: BufferFlag::Text.into(),
                        buffer_subset: 0..0,
                    }));
                }
                return Poll::Ready(Ok(PacketReadResult {
                    flags: BufferFlag::Eof.into(),
                    buffer_subset: 0..0,
                }));
            }
            // wind back to the beginning of the buffer
            // where we have put in-middle-of-possible-separator debt
            this.unprocessed_bytes += this.separator_bytes_in_a_row;
            this.offset = 0;
            // we have turned those bytes into actual separator characters in the buffer
            this.separator_bytes_in_a_row = 0;
        }

        let chunk_start = this.offset;
        let mut chunk_end = this.offset;

        for &b in buf[this.offset..(this.offset + this.unprocessed_bytes)].iter() {
            this.unprocessed_bytes -= 1;
            this.offset += 1;
            if b == this.separator {
                this.separator_bytes_in_a_row += 1;
                if this.separator_bytes_in_a_row == this.separator_n {
                    if this.inline {
                        chunk_end += this.separator_n;
                    }
                    let ret = Poll::Ready(Ok(PacketReadResult {
                        flags: BufferFlag::Text.into(),
                        buffer_subset: chunk_start..chunk_end,
                    }));
                    this.separator_bytes_in_a_row = 0;
                    this.unfinished_message = false;
                    return ret;
                }
            } else {
                chunk_end += 1;
                chunk_end += this.separator_bytes_in_a_row;
                this.separator_bytes_in_a_row = 0;
            }
        }

        this.unfinished_message = true;
        Poll::Ready(Ok(PacketReadResult {
            flags: BufferFlag::Text | BufferFlag::NonFinalChunk,
            buffer_subset: chunk_start..chunk_end,
        }))
    }
}

struct WriteLineChunks {
    w: StreamWrite,
    separator: Vec<u8>,
    intramessage_separator_substitution: Option<u8>,
    buffer_offset: usize,
    separator_offset: usize,

    /// message_has_currently_this_number_of_repeated_separator_bytes_at_the_last_chunk_end
    mhctnorsbatlce: usize,
    nonfirst_chunk: bool,
    /// Separator bytes redacted from the chunk that may needed to be reinserted at the beginning of the next chunk
    indebted_separator_bytes: usize,
    chunk_already_processed: bool,
    /// Does not cache big amount of data, only separator things
    debt: Option<Vec<u8>>,
    trim_bytes_from_start: usize,
    trim_bytes_from_end: usize,
}

impl WriteLineChunks {
    pub fn new(inner: StreamWrite, separator: u8, separator_n: usize, subst: Option<u8>) -> Self {
        assert!(separator_n > 0);
        Self {
            w: inner,
            separator: vec![separator; separator_n],
            buffer_offset: 0,
            separator_offset: 0,
            intramessage_separator_substitution: subst,
            mhctnorsbatlce: 0,
            nonfirst_chunk: false,
            indebted_separator_bytes: 0,
            chunk_already_processed: false,
            debt: None,
            trim_bytes_from_start: 0,
            trim_bytes_from_end: 0,
        }
    }
}

impl PacketWrite for WriteLineChunks {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut [u8],
        flags: BufferFlags,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();

        // Payloads of control frames (WebSocket close reason, ping and pong data)
        // are not part of the line stream.
        if flags.is_control() && !flags.contains(BufferFlag::Eof) {
            return Poll::Ready(Ok(()));
        }
        let buf: &mut [u8] = if flags.contains(BufferFlag::Eof) {
            &mut []
        } else {
            buf
        };

        #[allow(clippy::if_same_then_else)]
        let required_separator_len = if flags.contains(BufferFlag::NonFinalChunk) {
            0
        } else if flags.contains(BufferFlag::Eof) {
            0
        } else {
            this.separator.len()
        };

        if let (Some(subst), false) = (
            this.intramessage_separator_substitution,
            this.chunk_already_processed,
        ) {
            let sb = this.separator[0];

            this.trim_bytes_from_start = 0;
            this.trim_bytes_from_end = 0;

            if !this.nonfirst_chunk {
                while buf[this.trim_bytes_from_start..].first() == Some(&sb) {
                    this.trim_bytes_from_start += 1;
                }
                if !buf[this.trim_bytes_from_start..].is_empty() {
                    this.nonfirst_chunk = true;
                }
            }

            let mut there_is_nonseparator_byte = false;
            for x in buf.iter_mut() {
                if *x == sb {
                    this.mhctnorsbatlce += 1;
                    if this.mhctnorsbatlce >= this.separator.len() {
                        *x = subst;
                        there_is_nonseparator_byte = true;
                        this.mhctnorsbatlce = 0;
                    }
                } else {
                    this.mhctnorsbatlce = 0;
                    there_is_nonseparator_byte = true;
                }
            }

            if there_is_nonseparator_byte && this.indebted_separator_bytes > 0 {
                this.debt = Some(vec![sb; this.indebted_separator_bytes]);
                this.indebted_separator_bytes = 0;
            }

            while buf[this.trim_bytes_from_start..(buf.len() - this.trim_bytes_from_end)].last()
                == Some(&sb)
            {
                this.indebted_separator_bytes += 1;
                this.trim_bytes_from_end += 1;
            }
            assert!(this.indebted_separator_bytes < this.separator.len());

            if !flags.contains(BufferFlag::NonFinalChunk) {
                this.nonfirst_chunk = false;
                this.indebted_separator_bytes = 0;
            }

            this.chunk_already_processed = true;
        }

        loop {
            if let Some(ref debt) = this.debt {
                let n = ready!(tokio::io::AsyncWrite::poll_write(
                    Pin::new(&mut this.w.writer),
                    cx,
                    debt
                ))?;
                if n >= debt.len() {
                    this.debt = None;
                } else {
                    this.debt = Some(debt[n..].to_vec());
                }
            }
            let buf = &buf[this.trim_bytes_from_start..(buf.len() - this.trim_bytes_from_end)];
            assert!(buf.len() >= this.buffer_offset);
            let buf_chunk = &buf[this.buffer_offset..];
            if buf_chunk.is_empty() && this.separator_offset == required_separator_len {
                if !flags.contains(BufferFlag::NonFinalChunk) {
                    ready!(tokio::io::AsyncWrite::poll_flush(
                        Pin::new(&mut this.w.writer),
                        cx
                    ))?;
                }
                if flags.contains(BufferFlag::Eof) {
                    ready!(tokio::io::AsyncWrite::poll_shutdown(
                        Pin::new(&mut this.w.writer),
                        cx
                    ))?;
                }
                this.buffer_offset = 0;
                this.separator_offset = 0;
                break;
            }
            let bufs: [IoSlice; 2] = [
                IoSlice::new(buf_chunk),
                IoSlice::new(&this.separator[this.separator_offset..required_separator_len]),
            ];
            let mut n = ready!(tokio::io::AsyncWrite::poll_write_vectored(
                Pin::new(&mut this.w.writer),
                cx,
                &bufs,
            ))?;
            let n_from_chunk = n.min(buf_chunk.len());
            this.buffer_offset += n_from_chunk;
            n -= n_from_chunk;
            this.separator_offset += n;
        }
        this.chunk_already_processed = false;
        Poll::Ready(Ok(()))
    }
}

//@ Convert downstream stream socket into upstream packet socket using a byte separator
//@
//@ If you want just source or sink conversion part, create incomplete socket, use this function, then extract the needed part from resulting incomplete socket.
fn line_chunks(
    ctx: NativeCallContext,
    opts: Dynamic,
    x: Handle<StreamSocket>,
) -> RhResult<Handle<DatagramSocket>> {
    let x = ctx.lutbar(x)?;

    #[derive(serde::Deserialize)]
    struct LineChunksOpts {
        //@ Use this byte as a separator. Defaults to 10 (\n).
        separator: Option<u8>,

        //@ Use this number of repetitions of the specified byte to consider it as a separator. Defaults to 1.
        separator_n: Option<usize>,

        //@ When framing messages, look for byte sequences within the message that may alias with
        //@ the separator and substitute last byte of such pseudo-separators with this byte value.
        //@
        //@ If active, leading and trailing separator bytes are also removed from the datagrams
        substitute: Option<u8>,

        //@ When framing messages, preserve separators as a part of the content at the end of each message.
        #[serde(default)]
        inline: bool,

        //@ If the input ends without a separator, do not finish the message of the last line,
        //@ so a possibly incomplete line is not delivered as a complete message.
        //@ By default such a line is sent as a complete message, with a warning.
        #[serde(default)]
        strict: bool,

        //@ Do not print a warning when sending a last line that has no separator at the end.
        #[serde(default)]
        no_incomplete_line_warning: bool,
    }
    let opts: LineChunksOpts = rhai::serde::from_dynamic(&opts)?;

    let separator = opts.separator.unwrap_or(b'\n');
    let separator_n = opts.separator_n.unwrap_or(1);
    if separator_n == 0 {
        return Err(ctx.err("Zero separator_n specified"));
    }

    debug!(inner=?x, "line_chunks: parsed opts");

    let mut wrapped = DatagramSocket {
        read: None,
        write: None,
        close: x.close,
        fd: x.fd,
    };

    if let Some(r) = x.read {
        wrapped.read = Some(DatagramRead {
            src: Box::pin(ReadLineChunks::new(
                r,
                separator,
                separator_n,
                opts.inline,
                opts.strict,
                opts.no_incomplete_line_warning,
            )),
        })
    }

    if let Some(w) = x.write {
        wrapped.write = Some(DatagramWrite {
            snk: Box::pin(WriteLineChunks::new(
                w,
                separator,
                separator_n,
                opts.substitute,
            )),
        })
    }

    debug!(?wrapped, "line_chunks");
    Ok(Some(wrapped).wrap())
}

pub fn register(engine: &mut Engine) {
    engine.register_fn("line_chunks", line_chunks);
}

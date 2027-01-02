use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};

use rmcp::{
    RoleClient,
    service::{RoleServer, RxJsonRpcMessage},
    transport::{
        Transport,
        async_rw::{AsyncRwTransport, JsonRpcMessageCodec},
    },
};
use tokio::io::{AsyncRead, ReadBuf};
use tokio_util::{bytes::BytesMut, codec::Decoder};

/// An `AsyncRead` that yields at most `chunk_size` bytes per `poll_read`.
struct ChunkedReader {
    data: Vec<u8>,
    pos: usize,
    chunk_size: usize,
}

impl ChunkedReader {
    fn new(data: Vec<u8>, chunk_size: usize) -> Self {
        Self {
            data,
            pos: 0,
            chunk_size: chunk_size.max(1),
        }
    }
}

impl AsyncRead for ChunkedReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let rem = &self.data[self.pos..];
        if rem.is_empty() {
            return Poll::Ready(Ok(()));
        }
        let n = rem.len().min(self.chunk_size).min(buf.remaining());
        buf.put_slice(&rem[..n]);
        self.pos += n;
        Poll::Ready(Ok(()))
    }
}

/// An `AsyncRead` that returns `Poll::Pending` once after every chunk so
/// cancellation between partial reads is exercised deterministically.
struct YieldingChunkedReader {
    inner: ChunkedReader,
    yield_next: bool,
}

impl YieldingChunkedReader {
    fn new(data: Vec<u8>, chunk_size: usize) -> Self {
        Self {
            inner: ChunkedReader::new(data, chunk_size),
            yield_next: true,
        }
    }
}

impl AsyncRead for YieldingChunkedReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.yield_next {
            self.yield_next = false;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        self.yield_next = true;
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

#[tokio::test]
async fn async_rw_handles_newlines_at_every_alignment_offset() -> anyhow::Result<()> {
    // Exercise every length 0..=160 so every SWAR lane (32-byte loop, 8-byte
    // tail, 1..7-byte remainder) and `\r\n` boundary is hit.
    for pad_len in 0..=160usize {
        let mut payload = String::with_capacity(pad_len + 96);
        payload.push_str(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"t","arguments":{"p":""#,
        );
        payload.extend(std::iter::repeat_n('a', pad_len));
        payload.push_str(r#""}}}"#);

        for ending in ["\n", "\r\n"] {
            let mut line = payload.as_bytes().to_vec();
            line.extend_from_slice(ending.as_bytes());
            let (writer, _peer) = tokio::io::duplex(1024);
            let mut transport = AsyncRwTransport::<RoleClient, _, _>::new(line.as_slice(), writer);
            let msg = transport
                .receive()
                .await
                .expect("should decode message at every alignment");
            assert_eq!(serde_json::to_value(&msg).unwrap()["id"], 1);
            assert!(transport.receive().await.is_none());
        }
    }
    Ok(())
}

#[tokio::test]
async fn async_rw_handles_crlf_split_across_buf_reader_boundary() -> anyhow::Result<()> {
    // Place `\r` at the exact last byte of an 8 KiB `BufReader` fill (index 8191)
    // and `\n` as the first byte of the next fill, followed immediately by a
    // second complete message.
    let prefix = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"t\",\"arguments\":{\"p\":\"";
    let suffix = b"\"}}}";
    let target_len = 8192 - 1; // leaving 1 byte for `\r` at byte index 8191
    let mut first = Vec::with_capacity(8192);
    first.extend_from_slice(prefix);
    first.extend(std::iter::repeat_n(
        b'x',
        target_len - prefix.len() - suffix.len(),
    ));
    first.extend_from_slice(suffix);
    first.push(b'\r');
    assert_eq!(first.len(), 8192);

    let mut stream = first;
    stream.extend_from_slice(b"\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n");

    let (writer, _peer) = tokio::io::duplex(1024);
    let mut transport = AsyncRwTransport::<RoleClient, _, _>::new(stream.as_slice(), writer);

    let m1 = transport.receive().await.expect("first message");
    assert_eq!(serde_json::to_value(&m1).unwrap()["id"], 1);
    let m2 = transport.receive().await.expect("second message");
    assert_eq!(serde_json::to_value(&m2).unwrap()["id"], 2);
    assert!(transport.receive().await.is_none());
    Ok(())
}

#[tokio::test]
async fn async_rw_ignores_invalid_utf8_syntax_and_preserves_bom_and_crlf() -> anyhow::Result<()> {
    use tokio::io::AsyncReadExt;

    let mut input = Vec::new();
    // Raw invalid UTF-8 bytes followed by newline -> silently ignored as parse error.
    input.extend_from_slice(&[0xFF, 0xFE, b'\n']);
    // Blank CRLF line -> skipped.
    input.extend_from_slice(b"\r\n");
    // Valid message with UTF-8 BOM and CRLF.
    input.extend_from_slice(b"\xEF\xBB\xBF{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\r\n");

    let (writer, mut peer) = tokio::io::duplex(4096);
    let mut transport = AsyncRwTransport::<RoleClient, _, _>::new(input.as_slice(), writer);

    let m = transport
        .receive()
        .await
        .expect("message after invalid UTF-8");
    assert_eq!(serde_json::to_value(&m).unwrap()["id"], 2);
    assert!(transport.receive().await.is_none());

    drop(transport);
    let mut reply = Vec::new();
    peer.read_to_end(&mut reply).await?;
    assert!(
        reply.is_empty(),
        "no error reply should be emitted for ignored invalid UTF-8 syntax"
    );
    Ok(())
}

#[tokio::test]
async fn async_rw_cancellation_preserves_partial_multi_chunk_line() -> anyhow::Result<()> {
    let pad = "9".repeat(200);
    let stream = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"tools/call\",\"params\":{{\"name\":\"sum\",\"arguments\":{{\"a\":1,\"b\":\"{pad}\"}}}}}}\n\
         {{\"jsonrpc\":\"2.0\",\"id\":43,\"method\":\"ping\"}}\n"
    );

    let reader = YieldingChunkedReader::new(stream.into_bytes(), 17);
    let (writer, _peer) = tokio::io::duplex(1024);
    let mut transport = AsyncRwTransport::<RoleClient, _, _>::new(reader, writer);

    // Poll receive() and cancel it repeatedly on Pending; every partial chunk
    // must survive until the full message is decoded.
    let m1 = loop {
        let mut fut = Box::pin(transport.receive());
        match futures::poll!(&mut fut) {
            Poll::Ready(Some(msg)) => break msg,
            Poll::Pending => {
                drop(fut);
                tokio::task::yield_now().await;
            }
            Poll::Ready(None) => panic!("unexpected EOF before first message"),
        }
    };
    assert_eq!(serde_json::to_value(&m1).unwrap()["id"], 42);

    let m2 = transport.receive().await.expect("second message");
    assert_eq!(serde_json::to_value(&m2).unwrap()["id"], 43);
    assert!(transport.receive().await.is_none());
    Ok(())
}

#[test]
fn codec_decode_handles_alignment_crlf_bom_blank_lines_and_eof() {
    let mut codec = JsonRpcMessageCodec::<RxJsonRpcMessage<RoleServer>>::new();

    for pad_len in 0..=160usize {
        let mut payload = String::from(
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"t","arguments":{"v":""#,
        );
        payload.extend(std::iter::repeat_n('z', pad_len));
        payload.push_str(r#""}}}"#);

        for ending in ["\n", "\r\n"] {
            let mut buf = BytesMut::new();
            buf.extend_from_slice(b"\n\r\n");
            buf.extend_from_slice(payload.as_bytes());
            buf.extend_from_slice(ending.as_bytes());
            // Keep a sentinel tail byte sequence to verify `buf` stays aligned.
            buf.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"ping\"}");

            let m1 = codec.decode(&mut buf).unwrap().expect("first message");
            assert_eq!(serde_json::to_value(&m1).unwrap()["id"], 7);
            // Sentinel has no trailing newline yet -> Ok(None).
            assert!(codec.decode(&mut buf).unwrap().is_none());
            // decode_eof flushes the trailing message without a newline.
            let m2 = codec.decode_eof(&mut buf).unwrap().expect("eof message");
            assert_eq!(serde_json::to_value(&m2).unwrap()["id"], 8);
            assert!(buf.is_empty());
            assert!(codec.decode_eof(&mut buf).unwrap().is_none());
        }
    }
}

#[test]
fn codec_decode_handles_invalid_utf8_and_max_length_recovery() {
    // Raw invalid UTF-8 bytes return Serde error and consume the malformed frame.
    let mut codec = JsonRpcMessageCodec::<RxJsonRpcMessage<RoleServer>>::new();
    let mut buf = BytesMut::new();
    buf.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"ping\",\"extra\":\"");
    buf.extend_from_slice(&[0xFF, 0x80]);
    buf.extend_from_slice(b"\"}\n{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"ping\"}\n");
    assert!(matches!(
        codec.decode(&mut buf),
        Err(rmcp::transport::async_rw::JsonRpcMessageCodecError::Serde(
            _
        ))
    ));
    let msg = codec.decode(&mut buf).unwrap().expect("next line ok");
    assert_eq!(serde_json::to_value(&msg).unwrap()["id"], 6);
    assert!(buf.is_empty());

    // Exact max_length boundary: line of length == max_length (including `\n`) succeeds.
    let line = b"{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"ping\"}\n";
    let mut exact =
        JsonRpcMessageCodec::<RxJsonRpcMessage<RoleServer>>::new_with_max_length(line.len());
    let mut buf = BytesMut::from(&line[..]);
    let msg = exact.decode(&mut buf).unwrap().expect("exact limit ok");
    assert_eq!(serde_json::to_value(&msg).unwrap()["id"], 9);
    assert!(buf.is_empty());

    // Line exceeding max_length without newline within max_length + 1 bytes fails
    // and discards the remainder up to the next newline, then decodes the next line.
    let mut small =
        JsonRpcMessageCodec::<RxJsonRpcMessage<RoleServer>>::new_with_max_length(line.len() - 1);
    let mut buf = BytesMut::new();
    buf.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"ping\",\"pad\":\"long\"}\n");
    buf.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n");
    assert!(matches!(
        small.decode(&mut buf),
        Err(rmcp::transport::async_rw::JsonRpcMessageCodecError::MaxLineLengthExceeded)
    ));
    let recovered = small.decode(&mut buf).unwrap().expect("recovered line");
    assert_eq!(serde_json::to_value(&recovered).unwrap()["id"], 1);
    assert!(buf.is_empty());
}

#[test]
fn codec_decode_eof_strips_trailing_cr_and_handles_empty_cr() {
    let mut codec = JsonRpcMessageCodec::<RxJsonRpcMessage<RoleServer>>::new();
    let mut buf = BytesMut::from(&b"\r"[..]);
    assert!(codec.decode_eof(&mut buf).unwrap().is_none());

    let mut buf = BytesMut::from(&b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}\r"[..]);
    let msg = codec.decode_eof(&mut buf).unwrap().expect("decoded at eof");
    assert_eq!(serde_json::to_value(&msg).unwrap()["id"], 3);
    assert!(buf.is_empty());
}

#[test]
fn role_server_type_check() {
    let _ = RoleServer;
}

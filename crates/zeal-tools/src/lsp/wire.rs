//! LSP Content-Length JSON-RPC message framing.

use crate::lsp::LspError;
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_HEADER_BYTES: usize = 64 * 1024;

/// Reads a single JSON-RPC message framed with `Content-Length`.
///
/// Foreign lines before `Content-Length` are ignored, and a blank line terminates
/// the header only after `Content-Length` has been seen. Returns `Ok(None)` on clean
/// EOF before any header starts.
pub(crate) async fn read_message<R: AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<Value>, LspError> {
    let mut header_bytes = 0usize;
    let mut content_length: Option<usize> = None;

    loop {
        let Some(line) =
            read_bounded_line(reader, MAX_HEADER_BYTES.saturating_sub(header_bytes)).await?
        else {
            if content_length.is_some() {
                return Err(LspError::Protocol(
                    "unexpected EOF in LSP header".to_string(),
                ));
            }
            return Ok(None);
        };
        header_bytes += line.len();

        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if let Some(len) = content_length {
                let mut body = vec![0u8; len];
                reader.read_exact(&mut body).await?;
                let value = serde_json::from_slice(&body)
                    .map_err(|err| LspError::Protocol(format!("invalid JSON body: {err}")))?;
                return Ok(Some(value));
            }
            continue;
        }

        if let Some((name, val)) = trimmed.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            let len = val.trim().parse::<usize>().map_err(|err| {
                LspError::Protocol(format!("invalid Content-Length header: {err}"))
            })?;
            if len > MAX_MESSAGE_BYTES {
                return Err(LspError::Protocol(format!(
                    "LSP message length {len} exceeds maximum {MAX_MESSAGE_BYTES}"
                )));
            }
            content_length = Some(len);
        }
    }
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, LspError> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
        }

        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len() + take > max_bytes {
                return Err(LspError::Protocol(
                    "LSP header exceeded maximum size without Content-Length".to_string(),
                ));
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
        }

        let len = available.len();
        if buf.len() + len > max_bytes {
            return Err(LspError::Protocol(
                "LSP header exceeded maximum size without Content-Length".to_string(),
            ));
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }
}

/// Writes a single JSON-RPC message framed with `Content-Length`.
pub(crate) async fn write_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &Value,
) -> Result<(), LspError> {
    let body = serde_json::to_vec(message)
        .map_err(|err| LspError::Protocol(format!("failed to serialize LSP message: {err}")))?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    writer.write_all(header.as_bytes()).await?;
    writer.write_all(&body).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{read_message, write_message};
    use crate::lsp::LspError;
    use serde_json::json;
    use std::time::Duration;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn reads_messages_after_foreign_output() {
        let raw = b"\nrunning 1 test\n\r\nContent-Length: 2\r\n\r\n{}";
        let mut reader = BufReader::new(&raw[..]);

        let first = tokio::time::timeout(Duration::from_secs(2), read_message(&mut reader))
            .await
            .expect("timeout")
            .expect("valid message");
        assert_eq!(first, Some(json!({})));

        let second = tokio::time::timeout(Duration::from_secs(2), read_message(&mut reader))
            .await
            .expect("timeout")
            .expect("eof");
        assert_eq!(second, None);
    }

    #[tokio::test]
    async fn oversized_message_is_an_error() {
        let raw = format!("Content-Length: {}\r\n\r\n{{}}", 16 * 1024 * 1024 + 1);
        let mut reader = BufReader::new(raw.as_bytes());

        let err = tokio::time::timeout(Duration::from_secs(2), read_message(&mut reader))
            .await
            .expect("timeout")
            .expect_err("oversized body must fail");
        assert!(matches!(err, LspError::Protocol(_)), "got {err:?}");

        let garbage = vec![b'x'; 65 * 1024];
        let mut reader2 = BufReader::new(&garbage[..]);
        let err2 = tokio::time::timeout(Duration::from_secs(2), read_message(&mut reader2))
            .await
            .expect("timeout")
            .expect_err("excessive header garbage must fail");
        assert!(matches!(err2, LspError::Protocol(_)), "got {err2:?}");
    }

    #[tokio::test]
    async fn writes_and_reads_round_trip() {
        let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"});
        let mut buf = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), write_message(&mut buf, &msg))
            .await
            .expect("timeout")
            .expect("write");

        let mut reader = BufReader::new(&buf[..]);
        let decoded = tokio::time::timeout(Duration::from_secs(2), read_message(&mut reader))
            .await
            .expect("timeout")
            .expect("read");
        assert_eq!(decoded, Some(msg));
    }
}

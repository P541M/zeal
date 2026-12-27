//! In-memory fake CDP peer over `tokio::io::duplex` for tests.

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

/// Reads one NUL-delimited JSON message from `reader`.
#[allow(dead_code)]
pub async fn read_cdp_message(
    reader: &mut BufReader<tokio::io::ReadHalf<DuplexStream>>,
) -> Option<Value> {
    let mut buf = Vec::new();
    match reader.read_until(0, &mut buf).await {
        Ok(0) | Err(_) => None,
        Ok(_) => {
            if buf.last() == Some(&0) {
                buf.pop();
            }
            serde_json::from_slice(&buf).ok()
        }
    }
}

/// Writes one NUL-delimited JSON message to `writer`.
#[allow(dead_code)]
pub async fn write_cdp_message(
    writer: &mut tokio::io::WriteHalf<DuplexStream>,
    value: &Value,
) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(value)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    bytes.push(0);
    writer.write_all(&bytes).await?;
    writer.flush().await
}

use serde::de::DeserializeOwned;
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::FrameError;

/// Broker/bridge frames use a four-byte big-endian length and a JSON body.
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

pub fn encode_frame<T: Serialize>(value: &T) -> Result<Vec<u8>, FrameError> {
    let body = serde_json::to_vec(value)?;
    if body.is_empty() {
        return Err(FrameError::EmptyFrame);
    }
    if body.len() > MAX_FRAME_BYTES {
        return Err(FrameError::FrameTooLarge {
            length: body.len(),
            max: MAX_FRAME_BYTES,
        });
    }
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

pub fn decode_frame<T: DeserializeOwned>(body: &[u8]) -> Result<T, FrameError> {
    if body.is_empty() {
        return Err(FrameError::EmptyFrame);
    }
    if body.len() > MAX_FRAME_BYTES {
        return Err(FrameError::FrameTooLarge {
            length: body.len(),
            max: MAX_FRAME_BYTES,
        });
    }
    Ok(serde_json::from_slice(body)?)
}

/// Incremental UDS decoder. A partial body stays buffered until complete.
#[derive(Debug, Default)]
pub struct FrameDecoder {
    buffer: Vec<u8>,
}

impl FrameDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    pub fn push(&mut self, bytes: &[u8]) -> Result<(), FrameError> {
        self.buffer.extend_from_slice(bytes);
        if self.buffer.len() >= 4 {
            let length = u32::from_be_bytes(
                self.buffer[..4]
                    .try_into()
                    .expect("slice length was checked"),
            ) as usize;
            validate_length(length)?;
        }
        Ok(())
    }

    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>, FrameError> {
        if self.buffer.len() < 4 {
            return Ok(None);
        }
        let length = u32::from_be_bytes(
            self.buffer[..4]
                .try_into()
                .expect("slice length was checked"),
        ) as usize;
        validate_length(length)?;
        let frame_end = 4 + length;
        if self.buffer.len() < frame_end {
            return Ok(None);
        }
        let body = self.buffer[4..frame_end].to_vec();
        self.buffer.drain(..frame_end);
        Ok(Some(body))
    }

    pub fn next_json<T: DeserializeOwned>(&mut self) -> Result<Option<T>, FrameError> {
        self.next_frame()?
            .map(|body| decode_frame(&body))
            .transpose()
    }
}

fn validate_length(length: usize) -> Result<(), FrameError> {
    if length == 0 {
        return Err(FrameError::EmptyFrame);
    }
    if length > MAX_FRAME_BYTES {
        return Err(FrameError::FrameTooLarge {
            length,
            max: MAX_FRAME_BYTES,
        });
    }
    Ok(())
}

pub async fn read_frame<R>(reader: &mut R) -> Result<Vec<u8>, FrameError>
where
    R: AsyncRead + Unpin,
{
    let mut header = [0u8; 4];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(FrameError::Eof)
        }
        Err(error) => return Err(FrameError::Io(error)),
    }
    let length = u32::from_be_bytes(header) as usize;
    validate_length(length)?;
    let mut body = vec![0u8; length];
    reader
        .read_exact(&mut body)
        .await
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::UnexpectedEof => FrameError::IncompleteFrame {
                expected: length,
                actual: 0,
            },
            _ => FrameError::Io(error),
        })?;
    Ok(body)
}

pub async fn write_frame<W, T>(writer: &mut W, value: &T) -> Result<(), FrameError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let frame = encode_frame(value)?;
    writer.write_all(&frame).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use crate::error::FrameError;

    #[test]
    fn decoder_accepts_a_half_frame_then_the_rest() {
        let frame = encode_frame(&json!({ "requestId": "r1" })).unwrap();
        let mut decoder = FrameDecoder::new();

        decoder.push(&frame[..2]).unwrap();
        assert!(decoder.next_frame().unwrap().is_none());
        decoder.push(&frame[2..]).unwrap();

        let body = decoder.next_frame().unwrap().expect("complete frame");
        let value: Value = decode_frame(&body).unwrap();
        assert_eq!(value, json!({ "requestId": "r1" }));
        assert!(decoder.is_empty());
    }

    #[test]
    fn decoder_rejects_oversize_and_zero_length_before_body() {
        let mut oversized = FrameDecoder::new();
        let length = (MAX_FRAME_BYTES + 1) as u32;
        oversized.push(&length.to_be_bytes()).unwrap_err();

        let mut empty = FrameDecoder::new();
        let error = empty.push(&0u32.to_be_bytes()).unwrap_err();
        assert!(matches!(error, FrameError::EmptyFrame));
    }

    #[test]
    fn decoder_reports_bad_json() {
        let mut decoder = FrameDecoder::new();
        decoder.push(&3u32.to_be_bytes()).unwrap();
        decoder.push(b"no!").unwrap();
        let body = decoder.next_frame().unwrap().expect("body");
        let error = decode_frame::<Value>(&body).unwrap_err();
        assert!(matches!(error, FrameError::Json(_)));
    }

    #[test]
    fn encoder_rejects_bodies_over_the_limit() {
        let body = "x".repeat(MAX_FRAME_BYTES + 1);
        let error = encode_frame(&body).unwrap_err();
        assert!(matches!(error, FrameError::FrameTooLarge { .. }));
    }
}

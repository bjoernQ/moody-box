//! Minimal Gemini REST client for embedded targets.
//!
//! Sends a WAV recording as base64 inline data and asks the model to classify
//! the speaker's tone into one of four emotions. Uses [`embedded_tls`] over
//! Embassy's TCP client — no std, no OpenSSL.

use core::fmt::Write as _;
use core::net::SocketAddr;

use crate::app::Emotion;
use embedded_nal_async::TcpConnect;
use embedded_tls::Aes128GcmSha256;
use embedded_tls::{TlsConfig, TlsConnection, TlsContext};
use esp_println::println;

const API_KEY: &str = env!("GEMINI_API_KEY");
const GEMINI_HOST: &str = "generativelanguage.googleapis.com";

/// Errors from the Gemini HTTP/TLS exchange.
#[derive(Debug)]
pub enum Error {
    Other,
}

impl<E> From<E> for Error
where
    E: embedded_io_async::Error,
{
    fn from(_value: E) -> Self {
        Error::Other
    }
}

/// Uploads `data` (a WAV file) to Gemini and returns the raw HTTP response body.
pub async fn generate_content<S>(
    stack: &S,
    addr: SocketAddr,
    data: &[u8],
    result_buffer: &mut [u8],
) -> Result<usize, Error>
where
    S: TcpConnect,
{
    let socket = stack.connect(addr).await?;

    let mut read_record_buffer = [0; 16384];
    let mut write_record_buffer = [0; 16384];
    let config = TlsConfig::<Aes128GcmSha256>::new().with_server_name(GEMINI_HOST);
    let mut tls: TlsConnection<_, Aes128GcmSha256> =
        TlsConnection::new(socket, &mut read_record_buffer, &mut write_record_buffer);

    tls.open::<EspRng, embedded_tls::NoVerify>(TlsContext::new(&config, &mut EspRng))
        .await?;

    let mut counter = ByteCounter { count: 0 };
    write_request_body(data, &mut counter).await?;
    let content_length = counter.count;

    let mut header_buf = [0u8; 100];
    let header_len = {
        let mut ws = WriteStr {
            buffer: &mut header_buf,
            index: 0,
        };
        write!(ws, "Content-Length: {}\r\n", content_length).map_err(|_| Error::Other)?;
        ws.index
    };

    tls.write(b"POST /v1beta/models/gemini-3.1-flash-lite-preview:streamGenerateContent?key=")
        .await?;
    tls.write(API_KEY.as_bytes()).await?;
    tls.write(b" HTTP/1.0\r\n").await?;
    tls.write(b"Host: generativelanguage.googleapis.com\r\nContent-Type: application/json\r\n")
        .await?;
    tls.write(&header_buf[..header_len]).await?;
    tls.write(b"\r\n").await?;

    write_request_body(data, &mut tls).await?;
    tls.flush().await?;

    let mut result_buf_idx = 0;
    loop {
        let mut buf = [0u8; 1024];
        match tls.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                let n = usize::min(n, result_buffer.len() - result_buf_idx);
                result_buffer[result_buf_idx..result_buf_idx + n].copy_from_slice(&buf[..n]);
                result_buf_idx += n;
            }
            Err(e) => {
                println!("read error: {:?}", e);
                break;
            }
        }
    }

    Ok(result_buf_idx)
}

/// Parses a Gemini HTTP response body and extracts the detected emotion.
pub fn parse_emotion(response: &str) -> Option<Emotion> {
    if !response.lines().next()?.ends_with(" 200 OK") {
        return None;
    }

    let text: alloc::string::String = response
        .lines()
        .filter(|line| line.contains("\"text\":"))
        .map(|line| line.to_ascii_lowercase())
        .collect();

    let emotion = if text.contains("happy") {
        Emotion::Happy
    } else if text.contains("sad") {
        Emotion::Sad
    } else if text.contains("angry") {
        Emotion::Angry
    } else {
        Emotion::Neutral
    };

    Some(emotion)
}

struct WriteStr<'a> {
    buffer: &'a mut [u8],
    index: usize,
}

impl core::fmt::Write for WriteStr<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for b in s.as_bytes() {
            self.buffer[self.index] = *b;
            self.index += 1;
        }
        Ok(())
    }
}

struct ByteCounter {
    count: usize,
}

impl embedded_io_async::Write for ByteCounter {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        self.count += buf.len();
        Ok(buf.len())
    }

    async fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl embedded_io_async::ErrorType for ByteCounter {
    type Error = embedded_tls::TlsError;
}

async fn write_request_body(
    data: &[u8],
    out: &mut impl embedded_io_async::Write,
) -> Result<(), Error> {
    out.write(
        b"{
    \"contents\": [
      {
        \"role\": \"user\",
        \"parts\": [
          {
            \"inlineData\": {
              \"mimeType\": \"audio/wav\",
              \"data\": \"",
    )
    .await?;

    base64_encode(data, out).await?;

    out.write(
        b"\"
            }
          },
          {
            \"text\": \"You are a small robot and the attached voice recording is what your master says to you. Maybe it's an insult or something nice. But you can only respond with the emotions: happy, sad, neutral and angry. Please respond with the transcribed text by the user and your reaction to it.\"
          }
        ]
      }
    ],
    \"generationConfig\": {
      \"responseMimeType\": \"text/plain\"
    }
}",
    )
    .await?;
    Ok(())
}

async fn base64_encode(
    data: &[u8],
    writer: &mut impl embedded_io_async::Write,
) -> Result<(), Error> {
    const B64_ALPHABET: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut i = 0;
    let length = data.len();
    let mut yield_counter = 5_000;

    while i < length {
        // Yield occasionally so the I2S task keeps up with DMA.
        yield_counter -= 1;
        if yield_counter == 0 {
            yield_counter = 20_000;
            embassy_futures::yield_now().await;
        }

        let b1 = data[i];
        i += 1;
        writer
            .write(&[B64_ALPHABET[(b1 >> 2) as usize] as u8])
            .await?;

        let b2;
        if i < length {
            b2 = data[i];
            i += 1;
            writer
                .write(&[B64_ALPHABET[((b1 & 0x03) << 4 | (b2 >> 4)) as usize] as u8])
                .await?;
        } else {
            writer
                .write(&[B64_ALPHABET[((b1 & 0x03) << 4) as usize] as u8])
                .await?;
            writer.write(b"==").await?;
            break;
        }

        if i < length {
            let b3 = data[i];
            i += 1;
            writer
                .write(&[B64_ALPHABET[((b2 & 0x0F) << 2 | (b3 >> 6)) as usize] as u8])
                .await?;
            writer
                .write(&[B64_ALPHABET[(b3 & 0x3F) as usize] as u8])
                .await?;
        } else {
            writer
                .write(&[B64_ALPHABET[((b2 & 0x0F) << 2) as usize] as u8])
                .await?;
            writer.write(&[b'=']).await?;
            break;
        }
    }

    Ok(())
}

struct EspRng;

impl rand_core::RngCore for EspRng {
    fn next_u32(&mut self) -> u32 {
        esp_hal::rng::Rng::new().random()
    }

    fn next_u64(&mut self) -> u64 {
        ((esp_hal::rng::Rng::new().random() as u64) << 32)
            | esp_hal::rng::Rng::new().random() as u64
    }

    fn fill_bytes(&mut self, dst: &mut [u8]) {
        esp_hal::rng::Rng::new().fill_bytes(dst);
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        esp_hal::rng::Rng::new().fill_bytes(dest);
        Ok(())
    }
}

impl rand_core::CryptoRng for EspRng {}

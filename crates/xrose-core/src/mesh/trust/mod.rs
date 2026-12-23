//! Authenticated transport after the mesh command header. Pairing confirmation,
//! peer authorization and application deadlines belong to the caller.

use crate::{Error, Result};
use bytes::BufMut;
use serde::{Serialize, de::DeserializeOwned};
use snow::{Builder, TransportState};
use std::time::Duration;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const PAIR: &str = "Noise_XX_25519_ChaChaPoly_SHA256";
const CONNECT: &str = "Noise_XK_25519_ChaChaPoly_SHA256";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_MESSAGE: usize = 8 * 1024 * 1024;
// Each Noise record, including its tag, must fit in 65,535 bytes.
const CHUNK: usize = 32 * 1024;
const TAG: usize = 16;
const HEADER: usize = 4 + TAG;

pub(crate) fn generate_secret() -> Result<[u8; 32]> {
    let pair = Builder::new(PAIR.parse().map_err(handshake_error)?)
        .generate_keypair()
        .map_err(|_| Error::other("无法生成组网设备密钥，请重试"))?;
    pair.private
        .try_into()
        .map_err(|_| Error::other("组网设备密钥长度无效"))
}

fn handshake_error(_: snow::Error) -> Error {
    Error::other("设备身份核验失败，请核对配对状态和目标设备")
}

fn disconnected(_: std::io::Error) -> Error {
    Error::other("组网连接已中断，请确认对端在线后重试")
}

fn record_error(_: snow::Error) -> Error {
    Error::other("组网消息校验失败，请重新连接")
}

// Reject non-contributory X25519 inputs before accepting any identity. The
// disposable ring key exchange is solely an input check; Noise owns all keys.
fn check_key(key: &[u8]) -> Result<()> {
    tokio_rustls::rustls::crypto::ring::kx_group::X25519
        .start()
        .and_then(|kx| kx.complete(key))
        .map_err(|_| Error::other("组网设备公钥无效，请核对设备身份"))?;
    Ok(())
}

pub(crate) struct Channel<S = TcpStream> {
    // Take ownership for each operation. A failed or cancelled partial record
    // closes the stream instead of allowing a retry with mismatched nonces.
    stream: Option<S>,
    state: TransportState,
    peer: [u8; 32],
    verification: [u8; 16],
}

impl Channel {
    pub(crate) async fn handshake(
        stream: TcpStream,
        initiator: bool,
        secret: &[u8; 32],
        pinned_responder: Option<&[u8; 32]>,
        pairing: bool,
    ) -> Result<Self> {
        stream.set_nodelay(true).map_err(disconnected)?;
        timeout(
            HANDSHAKE_TIMEOUT,
            Self::open(stream, initiator, secret, pinned_responder, pairing),
        )
        .await
        .map_err(|_| Error::other("设备身份核验超时，请确认对端在线后重试"))?
    }

    /// Only while awaiting local approval: EOF, errors and unexpected data
    /// all invalidate the request. Peeking is safe to cancel in `select!`.
    pub(crate) async fn closed(&self) {
        if let Some(stream) = &self.stream {
            let _ = stream.peek(&mut [0; 1]).await;
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Channel<S> {
    async fn open(
        mut stream: S,
        initiator: bool,
        secret: &[u8; 32],
        pinned_responder: Option<&[u8; 32]>,
        pairing: bool,
    ) -> Result<Self> {
        if pinned_responder.is_some() != (initiator && !pairing) || *secret == [0; 32] {
            return Err(Error::other("设备密钥或配对状态无效，请核对目标设备"));
        }
        // XX and XK both have three flights. Only empty payloads are valid.
        let (pattern, prologue, lengths): (_, &[u8], [usize; 3]) = if pairing {
            (PAIR, b"xrose mesh trust v1 Pair", [32, 96, 64])
        } else {
            (CONNECT, b"xrose mesh trust v1 Connect", [48, 48, 64])
        };
        let mut builder = Builder::new(pattern.parse().map_err(handshake_error)?)
            .prologue(prologue)
            .map_err(handshake_error)?
            .local_private_key(secret)
            .map_err(handshake_error)?;
        if let Some(key) = pinned_responder {
            check_key(key)?;
            builder = builder.remote_public_key(key).map_err(handshake_error)?;
        }
        let mut handshake = if initiator {
            builder.build_initiator()
        } else {
            builder.build_responder()
        }
        .map_err(handshake_error)?;

        let mut frame = [0; 2 + 96];
        for (round, len) in lengths.into_iter().enumerate() {
            if handshake.is_my_turn() {
                let n = handshake
                    .write_message(&[], &mut frame[2..])
                    .map_err(handshake_error)?;
                frame[..2].copy_from_slice(&(n as u16).to_be_bytes());
                stream
                    .write_all(&frame[..2 + n])
                    .await
                    .map_err(disconnected)?;
            } else {
                if usize::from(stream.read_u16().await.map_err(disconnected)?) != len {
                    return Err(Error::other("设备握手格式无效，请确认双方版本兼容"));
                }
                let msg = &mut frame[..len];
                stream.read_exact(msg).await.map_err(disconnected)?;
                if round < 2 {
                    // Each side sends its ephemeral public key first.
                    check_key(&msg[..32])?;
                }
                handshake
                    .read_message(msg, &mut [])
                    .map_err(handshake_error)?;
                if pinned_responder.is_none()
                    && let Some(key) = handshake.get_remote_static()
                {
                    check_key(key)?;
                }
            }
        }
        let peer = handshake
            .get_remote_static()
            .and_then(|key| key.try_into().ok())
            .ok_or_else(|| Error::other("无法确认组网设备身份，请重新连接"))?;
        let mut verification = [0; 16];
        verification.copy_from_slice(&handshake.get_handshake_hash()[..16]);
        let mut state = handshake.into_transport_mode().map_err(handshake_error)?;
        // Confirm that the responder authenticated the final initiator flight.
        // This empty transport record does not confer application permission.
        let mut ack = [0; TAG];
        if initiator {
            stream.read_exact(&mut ack).await.map_err(disconnected)?;
            state.read_message(&ack, &mut []).map_err(handshake_error)?;
        } else {
            state
                .write_message(&[], &mut ack)
                .map_err(handshake_error)?;
            stream.write_all(&ack).await.map_err(disconnected)?;
        }
        Ok(Self {
            stream: Some(stream),
            state,
            peer,
            verification,
        })
    }

    pub(crate) fn peer_key(&self) -> [u8; 32] {
        self.peer
    }

    pub(crate) fn verification(&self) -> String {
        self.verification
            .chunks_exact(2)
            .map(hex::encode_upper)
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn take_stream(&mut self) -> Result<S> {
        self.stream
            .take()
            .ok_or_else(|| Error::other("组网连接已关闭，请重新连接"))
    }

    // Each message is an authenticated big-endian u32 length followed by
    // consecutive Noise records of CHUNK bytes (the last may be shorter).
    // Neither an unauthenticated length nor an end marker controls decoding.
    pub(crate) async fn send<T: Serialize>(&mut self, value: &T) -> Result<()> {
        let mut data = Vec::new();
        serde_json::to_writer((&mut data).limit(MAX_MESSAGE).writer(), value).map_err(|err| {
            if err.io_error_kind() == Some(std::io::ErrorKind::WriteZero) {
                Error::other("组网消息超过 8 MiB，请减少所选内容")
            } else {
                Error::other("组网消息编码失败，请检查所选内容")
            }
        })?;
        let mut stream = self.take_stream()?;
        let mut header = [0; HEADER];
        self.state
            .write_message(&(data.len() as u32).to_be_bytes(), &mut header)
            .map_err(record_error)?;
        stream.write_all(&header).await.map_err(disconnected)?;
        let mut frame = vec![0; data.len().min(CHUNK) + TAG];
        for chunk in data.chunks(CHUNK) {
            let n = self
                .state
                .write_message(chunk, &mut frame)
                .map_err(record_error)?;
            stream.write_all(&frame[..n]).await.map_err(disconnected)?;
        }
        self.stream = Some(stream);
        Ok(())
    }

    pub(crate) async fn recv<T: DeserializeOwned>(&mut self) -> Result<T> {
        let mut stream = self.take_stream()?;
        let mut header = [0; HEADER];
        stream.read_exact(&mut header).await.map_err(disconnected)?;
        let mut length = [0; 4];
        self.state
            .read_message(&header, &mut length)
            .map_err(record_error)?;
        let size = u32::from_be_bytes(length) as usize;
        if !(1..=MAX_MESSAGE).contains(&size) {
            return Err(Error::other("组网消息长度无效，单条消息不得超过 8 MiB"));
        }
        // Grow only as complete records arrive, not on a length claim alone.
        let mut data = Vec::new();
        let mut frame = vec![0; size.min(CHUNK) + TAG];
        while data.len() < size {
            let start = data.len();
            let n = (size - start).min(CHUNK);
            let record = &mut frame[..n + TAG];
            stream.read_exact(record).await.map_err(disconnected)?;
            data.resize(start + n, 0);
            self.state
                .read_message(record, &mut data[start..])
                .map_err(record_error)?;
        }
        let value = serde_json::from_slice(&data)
            .map_err(|_| Error::other("组网消息格式无效，请确认双方版本兼容"))?;
        self.stream = Some(stream);
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;
    use tokio::io::{DuplexStream, duplex};

    type Memory = Channel<DuplexStream>;

    fn device() -> ([u8; 32], [u8; 32]) {
        let pair = Builder::new(PAIR.parse().unwrap())
            .generate_keypair()
            .unwrap();
        (
            pair.private.try_into().unwrap(),
            pair.public.try_into().unwrap(),
        )
    }

    async fn exchange(
        a: &[u8; 32],
        b: &[u8; 32],
        pin: Option<&[u8; 32]>,
        pair_at_responder: bool,
    ) -> (Result<Memory>, Result<Memory>) {
        let (left, right) = duplex(4096);
        timeout(HANDSHAKE_TIMEOUT, async {
            tokio::join!(
                Memory::open(left, true, a, pin, pin.is_none()),
                Memory::open(right, false, b, None, pair_at_responder),
            )
        })
        .await
        .expect("handshake stalled")
    }

    async fn paired() -> (Memory, Memory) {
        let a = generate_secret().unwrap();
        let b = generate_secret().unwrap();
        let (left, right) = exchange(&a, &b, None, true).await;
        (left.unwrap(), right.unwrap())
    }

    #[tokio::test]
    async fn pair_then_connect_binds_both_devices_and_fresh_transcripts() {
        let (a, public_a) = device();
        let (b, public_b) = device();
        let (left, right) = exchange(&a, &b, None, true).await;
        let (mut left, mut right) = (left.unwrap(), right.unwrap());
        assert!(left.peer_key() == public_b && right.peer_key() == public_a);
        let code = left.verification();
        assert!(code == right.verification());
        assert_eq!(code.split(' ').count(), 8);
        assert!(
            code.split(' ')
                .all(|g| g.len() == 4 && g.bytes().all(|b| b.is_ascii_hexdigit()))
        );
        left.send(&true).await.unwrap();
        assert!(right.recv::<bool>().await.unwrap());
        right.send(&42u32).await.unwrap();
        assert_eq!(left.recv::<u32>().await.unwrap(), 42);

        let (fresh, _) = exchange(&a, &b, None, true).await;
        assert!(fresh.unwrap().verification() != code);
        let (client, server) = exchange(&a, &b, Some(&left.peer_key()), false).await;
        let (mut client, mut server) = (client.unwrap(), server.unwrap());
        assert!(client.peer_key() == public_b && server.peer_key() == public_a);
        assert!(client.verification() == server.verification());
        for n in 0..3u8 {
            client.send(&(n, "设备")).await.unwrap();
            assert_eq!(
                server.recv::<(u8, String)>().await.unwrap(),
                (n, "设备".to_owned())
            );
            server.send(&n).await.unwrap();
            assert_eq!(client.recv::<u8>().await.unwrap(), n);
        }
    }

    #[tokio::test]
    async fn wrong_pin_or_command_never_falls_back() {
        let (a, _) = device();
        let (b, pin) = device();
        let replacement = generate_secret().unwrap();
        for (key, expected, pairing) in [
            (&replacement, Some(&pin), false),
            (&b, Some(&pin), true),
            (&b, None, false),
        ] {
            let (left, right) = exchange(&a, key, expected, pairing).await;
            assert!(left.is_err() && right.is_err());
        }
    }

    #[tokio::test]
    async fn invalid_keys_and_roles_fail_before_writing() {
        let (secret, pin) = device();
        for (initiator, key, pairing) in [
            (true, None, false),
            (true, Some(&pin), true),
            (false, Some(&pin), false),
            (false, Some(&pin), true),
            (true, Some(&[0; 32]), false),
        ] {
            let (s, mut peer) = duplex(512);
            let result = Memory::open(s, initiator, &secret, key, pairing).now_or_never();
            assert!(matches!(result, Some(Err(_))));
            assert_eq!(peer.read(&mut [0; 1]).await.unwrap(), 0);
        }
    }

    #[tokio::test]
    async fn initiator_requires_authenticated_completion_after_third_flight() {
        let a = generate_secret().unwrap();
        let (b, pin) = device();
        let (client, mut peer) = duplex(512);
        let truncated = async move {
            let mut responder = Builder::new(CONNECT.parse().unwrap())
                .prologue(b"xrose mesh trust v1 Connect")
                .unwrap()
                .local_private_key(&b)
                .unwrap()
                .build_responder()
                .unwrap();
            let mut msg = [0; 96];
            assert_eq!(peer.read_u16().await.unwrap(), 48);
            peer.read_exact(&mut msg[..48]).await.unwrap();
            responder.read_message(&msg[..48], &mut []).unwrap();
            // XK sends only an ephemeral key and tag in the responder flight.
            assert_eq!(responder.write_message(&[], &mut msg).unwrap(), 48);
            peer.write_u16(48).await.unwrap();
            peer.write_all(&msg[..48]).await.unwrap();
            assert_eq!(peer.read_u16().await.unwrap(), 64);
            peer.read_exact(&mut msg[..64]).await.unwrap();
            responder.read_message(&msg[..64], &mut []).unwrap();
            assert!(responder.is_handshake_finished());
            drop(peer);
        };
        let (client, ()) =
            tokio::join!(Memory::open(client, true, &a, Some(&pin), false), truncated);
        assert!(client.is_err());
    }

    #[tokio::test]
    async fn record_and_message_limits_apply_to_encoded_bytes() {
        let (mut sender, mut receiver) = paired().await;
        for size in [CHUNK - 1, CHUNK, CHUNK + 1, MAX_MESSAGE] {
            // Account for the two JSON string delimiters.
            let value = "x".repeat(size - 2);
            let (sent, received) = tokio::join!(sender.send(&value), receiver.recv::<String>());
            sent.unwrap();
            assert!(received.unwrap() == value);
        }
        let oversized = "x".repeat(MAX_MESSAGE - 1);
        let err = sender.send(&oversized).now_or_never().unwrap().unwrap_err();
        assert!(err.to_string().contains("8 MiB"));
        // An encoding failure precedes all I/O and cannot consume a nonce.
        sender.send(&true).await.unwrap();
        assert!(receiver.recv::<bool>().await.unwrap());
    }

    #[tokio::test]
    async fn authenticated_invalid_sizes_fail_without_reading_a_body() {
        for size in [0u32, MAX_MESSAGE as u32 + 1, u32::MAX] {
            let (mut sender, mut receiver) = paired().await;
            let mut header = [0; HEADER];
            sender
                .state
                .write_message(&size.to_be_bytes(), &mut header)
                .unwrap();
            sender
                .stream
                .as_mut()
                .unwrap()
                .write_all(&header)
                .await
                .unwrap();
            let err = receiver
                .recv::<String>()
                .now_or_never()
                .unwrap()
                .unwrap_err();
            assert!(err.to_string().contains("8 MiB"));
            assert!(receiver.stream.is_none());
        }
    }

    #[tokio::test]
    async fn corrupted_header_or_body_replay_and_truncation_close_the_session() {
        let value = "fixture-message";
        for case in 0..4 {
            let (mut sender, mut receiver) = paired().await;
            sender.send(&value).await.unwrap();
            let mut wire = vec![0; HEADER + value.len() + 2 + TAG];
            receiver
                .stream
                .as_mut()
                .unwrap()
                .read_exact(&mut wire)
                .await
                .unwrap();
            assert!(!wire.windows(value.len()).any(|w| w == value.as_bytes()));
            let stream = sender.stream.as_mut().unwrap();
            match case {
                0 => wire[0] ^= 1,
                1 => wire[HEADER] ^= 1,
                2 => {
                    stream.write_all(&wire).await.unwrap();
                    assert_eq!(receiver.recv::<String>().await.unwrap(), value);
                }
                _ => {
                    wire.pop();
                }
            }
            stream.write_all(&wire).await.unwrap();
            drop(sender);
            assert!(receiver.recv::<String>().await.is_err());
            assert!(receiver.stream.is_none());
        }
    }

    #[tokio::test]
    async fn interrupted_io_is_terminal_and_decode_errors_are_redacted() {
        let (mut sender, mut receiver) = paired().await;
        sender.stream.as_mut().unwrap().write_u8(0).await.unwrap();
        assert!(receiver.recv::<u8>().now_or_never().is_none());
        assert!(receiver.send(&1).await.is_err());

        let (mut sender, _receiver) = paired().await;
        assert!(sender.send(&"x".repeat(CHUNK)).now_or_never().is_none());
        assert!(sender.stream.is_none());

        let (mut sender, mut receiver) = paired().await;
        let marker = "private-fixture";
        sender.send(&marker).await.unwrap();
        let err = receiver.recv::<u8>().await.unwrap_err();
        assert!(!err.to_string().contains(marker));
        assert!(receiver.stream.is_none());
    }
}

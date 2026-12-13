//! The Kubernetes channel protocol over WebSocket (`v5.channel.k8s.io` and older), as exec,
//! attach and port-forward speak it: every binary message starts with one byte naming the
//! stream it belongs to.
//!
//! The opening handshake goes through `Client::send` (so credentials, the 401 retry and
//! error statuses work as for every other request), then the connection is taken over with
//! `switchy_http::native::Response::upgrade`.

use switchy_http::{
    native::Transport,
    ws::{Role, WebSocket},
};

use crate::{Client, Error, client::Call};

/// The negotiated subprotocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChannelProtocol {
    /// `channel.k8s.io`: stdin, stdout, stderr; errors as plain text on channel 3.
    V1,
    /// `v4.channel.k8s.io`: errors as a `Status` on channel 3, resize on channel 4.
    V4,
    /// `v5.channel.k8s.io`: as v4, plus closing a stream (channel 255).
    V5,
}

impl ChannelProtocol {
    /// The subprotocol name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::V1 => "channel.k8s.io",
            Self::V4 => "v4.channel.k8s.io",
            Self::V5 => "v5.channel.k8s.io",
        }
    }

    /// The protocol for a subprotocol name.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim() {
            "channel.k8s.io" => Some(Self::V1),
            "v4.channel.k8s.io" => Some(Self::V4),
            "v5.channel.k8s.io" => Some(Self::V5),
            _ => None,
        }
    }
}

/// An open channel WebSocket.
pub(crate) type Socket = WebSocket<Transport>;

/// Largest frame and message accepted.
const MAX_FRAME: usize = 16 * 1024 * 1024;
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

impl Client {
    /// Open a WebSocket to `path` (with its query) offering `protocols` in preference order.
    pub(crate) async fn open_channel(
        &self,
        path: &str,
        protocols: &[ChannelProtocol],
    ) -> Result<(Socket, ChannelProtocol), Error> {
        let key = b9s_kube_models::base64::encode(switchy_http::ws::nonce());
        let offered = protocols
            .iter()
            .map(|p| p.name())
            .collect::<Vec<_>>()
            .join(", ");
        let headers = [
            ("Connection", "Upgrade"),
            ("Upgrade", "websocket"),
            ("Sec-WebSocket-Version", "13"),
            ("Sec-WebSocket-Key", key.as_str()),
            ("Sec-WebSocket-Protocol", offered.as_str()),
        ];
        let response = self
            .send(&Call {
                accept: "*/*",
                headers: &headers,
                timeout: Some(self.timeout()),
                upgrade: true,
                ..Call::get(path)
            })
            .await?;
        let failed = |message: String| Error::WebSocket {
            path: path.to_owned(),
            message,
        };
        if response.status() != 101 {
            return Err(failed(format!(
                "the server answered {} instead of upgrading",
                response.status()
            )));
        }
        let headers = response.headers();
        if !headers
            .get("upgrade")
            .is_some_and(|u| u.trim().eq_ignore_ascii_case("websocket"))
        {
            return Err(failed("missing `Upgrade: websocket`".to_owned()));
        }
        if headers.get("sec-websocket-accept").map(str::trim) != Some(accept_key(&key).as_str()) {
            return Err(failed("wrong Sec-WebSocket-Accept".to_owned()));
        }
        // A server that names no subprotocol speaks the original `channel.k8s.io`.
        let protocol = match headers.get("sec-websocket-protocol") {
            None => ChannelProtocol::V1,
            Some(name) => ChannelProtocol::from_name(name)
                .filter(|p| protocols.contains(p))
                .ok_or_else(|| failed(format!("the server chose unoffered protocol `{name}`")))?,
        };
        let (_, transport, buffered) = response.upgrade().map_err(|source| Error::Transport {
            path: path.to_owned(),
            source,
        })?;
        log::debug!("opened {path} ({})", protocol.name());
        let socket = WebSocket::new(
            transport,
            Role::Client,
            buffered,
            Some(protocol.name().to_owned()),
            MAX_FRAME,
            MAX_FRAME,
        );
        Ok((socket, protocol))
    }
}

/// A channel frame: the stream id, then the data.
pub(crate) fn frame(channel: u8, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 1);
    out.push(channel);
    out.extend_from_slice(data);
    out
}

/// `Sec-WebSocket-Accept` for a key (RFC 6455 section 4.2.2).
pub(crate) fn accept_key(key: &str) -> String {
    let mut input = key.as_bytes().to_vec();
    input.extend_from_slice(WS_GUID.as_bytes());
    b9s_kube_models::base64::encode(sha1(&input))
}

/// SHA-1 (FIPS 180-4), for the WebSocket handshake only.
#[allow(clippy::many_single_char_names)] // The standard's names.
fn sha1(message: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let mut data = message.to_vec();
    let bit_len = (message.len() as u64).wrapping_mul(8);
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());
    let (blocks, _) = data.as_chunks::<64>();
    for block in blocks {
        let mut w = [0u32; 80];
        let (words, _) = block.as_chunks::<4>();
        for (i, word) in words.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        for (state, value) in h.iter_mut().zip([a, b, c, d, e]) {
            *state = state.wrapping_add(value);
        }
    }
    let mut out = [0u8; 20];
    for (chunk, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(h) {
        chunk.copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_vectors() {
        let hex = |d: [u8; 20]| {
            d.iter().fold(String::new(), |mut out, b| {
                let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{b:02x}"));
                out
            })
        };
        assert_eq!(hex(sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(
            hex(sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex(sha1(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn rfc6455_accept_key() {
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn protocol_names() {
        for p in [
            ChannelProtocol::V1,
            ChannelProtocol::V4,
            ChannelProtocol::V5,
        ] {
            assert_eq!(ChannelProtocol::from_name(p.name()), Some(p));
        }
        assert_eq!(ChannelProtocol::from_name("base64.channel.k8s.io"), None);
        assert_eq!(frame(4, b"{}"), b"\x04{}");
    }
}

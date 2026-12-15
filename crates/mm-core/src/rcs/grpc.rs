//! Async HTTP/2 gRPC transport for Google's Tachygram backend (`instantmessaging-pa-*.googleapis.com:443`).
//!
//! Uses `h2` + `tokio-rustls` + `webpki-roots` directly (all already in Cargo.lock), supporting both
//! unary RPCs and the long-lived `Messaging/ReceiveMessages` server-streaming RPC.

use crate::rcs::{privacy, wire};
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use bytes::{BufMut, Bytes, BytesMut};
use http::{HeaderValue, Method, Request, Uri};
use rustls::pki_types::{ServerName, TrustAnchor};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

const BUGLE_API_KEY: &str = "AIzaSyCB5sc4sgRVObMraVTM-ymBkANcjiQXcV0";
const BUGLE_ORIGIN: &str = "android-app://com.google.android.apps.messaging";
const BUGLE_UA: &str = "Bugle/20230529_03_RC01 (ANDROID_CHANNEL)";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const UNARY_TIMEOUT: Duration = Duration::from_secs(25);

fn tls_connector() -> &'static TlsConnector {
    static CONNECTOR: std::sync::OnceLock<TlsConnector> = std::sync::OnceLock::new();
    CONNECTOR.get_or_init(|| {
        let mut roots = rustls::RootCertStore::empty();
        let anchors = webpki_roots::TLS_SERVER_ROOTS.iter().map(|ta| TrustAnchor {
            subject: ta.subject.into(),
            subject_public_key_info: ta.spki.into(),
            name_constraints: ta.name_constraints.map(|nc| nc.into()),
        });
        roots.extend(anchors);
        let mut cfg = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        cfg.alpn_protocols = vec![b"h2".to_vec()];
        TlsConnector::from(Arc::new(cfg))
    })
}

// Dropping a Tokio JoinHandle alone detaches its task. Tie the HTTP/2 driver to its
// request/stream so cancellation, timeouts and early errors all close the connection.
struct ConnectionDriver(tokio::task::JoinHandle<()>);

impl Drop for ConnectionDriver {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn connect_h2(
    host: &str,
    port: u16,
) -> Result<(
    h2::client::SendRequest<Bytes>,
    ConnectionDriver,
)> {
    let tcp = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port)))
        .await
        .with_context(|| format!("TCP connect timeout to {}:{}", host, port))?
        .with_context(|| format!("TCP connect failed to {}:{}", host, port))?;
    let _ = tcp.set_nodelay(true);

    let server_name = ServerName::try_from(host.to_string())
        .map_err(|_| anyhow!("invalid TLS server name '{}'", host))?;
    let tls = tokio::time::timeout(CONNECT_TIMEOUT, tls_connector().connect(server_name, tcp))
        .await
        .with_context(|| format!("TLS handshake timeout to {}", host))?
        .with_context(|| format!("TLS handshake failed to {}", host))?;

    let (send_req, conn) = h2::client::handshake(tls)
        .await
        .context("HTTP/2 handshake failed")?;
    let driver = ConnectionDriver(tokio::spawn(async move {
        let _ = conn.await;
    }));
    let ready = send_req.ready().await.context("HTTP/2 client not ready")?;
    Ok((ready, driver))
}

fn build_grpc_request(host: &str, path: &str) -> Result<Request<()>> {
    let url = format!("https://{}{}", host, path);
    if !privacy::is_google_https_url(&url) {
        bail!("refusing to send Google RCS gRPC credentials to non-Google host '{}'", host);
    }
    let uri: Uri = url
        .parse()
        .with_context(|| format!("invalid gRPC URI https://{}{}", host, path))?;
    let req = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header("content-type", HeaderValue::from_static("application/grpc"))
        .header("te", HeaderValue::from_static("trailers"))
        .header("user-agent", HeaderValue::from_static(BUGLE_UA))
        .header("x-goog-api-key", HeaderValue::from_static(BUGLE_API_KEY))
        .header("sec-x-google-grpc", HeaderValue::from_static("1"))
        .header("origin", HeaderValue::from_static(BUGLE_ORIGIN))
        .body(())?;
    Ok(req)
}

fn frame_grpc(payload: &[u8]) -> Bytes {
    let mut b = BytesMut::with_capacity(5 + payload.len());
    b.put_u8(0); // uncompressed
    b.put_u32(payload.len() as u32);
    b.put_slice(payload);
    b.freeze()
}

// Media uses Copper HTTP transfer, not gRPC frames. Allow headroom for a batch of
// pending messages while bounding memory used by a malformed response.
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
const FRAME_HEADER_BYTES: usize = 5;

fn next_frame_len(buf: &[u8]) -> Result<Option<usize>> {
    if buf.len() < FRAME_HEADER_BYTES {
        return Ok(None);
    }
    if buf[0] != 0 {
        bail!("unsupported gRPC frame compression flag {}", buf[0]);
    }
    let len = u32::from_be_bytes(buf[1..5].try_into().unwrap()) as usize;
    if len > MAX_FRAME_BYTES {
        bail!("gRPC frame exceeds {} bytes", MAX_FRAME_BYTES);
    }
    Ok(Some(len))
}

fn decode_unary_frame(raw: &[u8]) -> Result<Vec<u8>> {
    let len = next_frame_len(raw)?.context("missing or truncated unary gRPC header")?;
    if raw.len() != FRAME_HEADER_BYTES + len {
        bail!("unary gRPC response does not contain exactly one complete frame");
    }
    Ok(raw[FRAME_HEADER_BYTES..].to_vec())
}

/// Sends a single unary gRPC request and returns the raw response protobuf bytes.
pub async fn grpc_unary(host: &str, port: u16, path: &str, payload: &[u8]) -> Result<Vec<u8>> {
    tokio::time::timeout(UNARY_TIMEOUT, grpc_unary_inner(host, port, path, payload))
        .await
        .with_context(|| format!("gRPC unary timeout on {}", path))?
}

async fn grpc_unary_inner(host: &str, port: u16, path: &str, payload: &[u8]) -> Result<Vec<u8>> {
    let req = build_grpc_request(host, path)?;
    let (mut client, _driver) = connect_h2(host, port).await?;
    let (resp_fut, mut send_stream) = client
        .send_request(req, false)
        .context("failed to send gRPC request headers")?;
    send_stream
        .send_data(frame_grpc(payload), true)
        .context("failed to send gRPC request body")?;

    let resp = resp_fut.await.context("failed waiting for gRPC response headers")?;
    let http_status = resp.status();
    let hdr_grpc_status = resp
        .headers()
        .get("grpc-status")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let hdr_grpc_msg = resp
        .headers()
        .get("grpc-message")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let hdr_grpc_details = resp
        .headers()
        .get("grpc-status-details-bin")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let mut body_stream = resp.into_body();
    let mut raw = BytesMut::new();
    while let Some(chunk) = body_stream.data().await {
        let chunk = chunk.context("error reading gRPC response data")?;
        let _ = body_stream.flow_control().release_capacity(chunk.len());
        if chunk.len() > (MAX_FRAME_BYTES + FRAME_HEADER_BYTES).saturating_sub(raw.len()) {
            bail!("gRPC {} response exceeds frame limit", path);
        }
        raw.extend_from_slice(&chunk);
    }

    let trailers = body_stream.trailers().await.ok().flatten();
    let grpc_status = trailers
        .as_ref()
        .and_then(|t| t.get("grpc-status"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .or(hdr_grpc_status)
        .unwrap_or_default();
    let grpc_msg = trailers
        .as_ref()
        .and_then(|t| t.get("grpc-message"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .or(hdr_grpc_msg)
        .unwrap_or_default();
    let grpc_details = trailers
        .as_ref()
        .and_then(|t| t.get("grpc-status-details-bin"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .or(hdr_grpc_details);

    if !http_status.is_success() {
        bail!("gRPC {} HTTP {}", path, http_status);
    }
    if !grpc_status.is_empty() && grpc_status != "0" {
        if let Some(te) = grpc_details.as_deref().and_then(decode_tachyon_error) {
            bail!(
                "gRPC {} failed: status={} tachyon_error={} message={:?}",
                path,
                grpc_status,
                te,
                grpc_msg
            );
        }
        bail!("gRPC {} failed: status={} message={:?}", path, grpc_status, grpc_msg);
    }
    if grpc_status.is_empty() {
        bail!("gRPC {} response is missing grpc-status", path);
    }
    decode_unary_frame(&raw).with_context(|| format!("invalid gRPC {} response", path))
}

/// Active server-streaming gRPC handle (used for `Messaging/ReceiveMessages`).
pub struct GrpcStream {
    body: h2::RecvStream,
    buf: BytesMut,
    _driver: ConnectionDriver,
}

impl GrpcStream {
    pub async fn open(host: &str, port: u16, path: &str, payload: &[u8]) -> Result<Self> {
        let req = build_grpc_request(host, path)?;
        let (mut client, driver) = connect_h2(host, port).await?;
        let (resp_fut, mut send_stream) = client
            .send_request(req, false)
            .context("failed to send streaming gRPC headers")?;
        send_stream
            .send_data(frame_grpc(payload), true)
            .context("failed to send streaming gRPC request")?;

        // Google's ReceiveMessages sends ResponseHeaders alongside the first frame (~10s PONG
        // if idle), so give header wait a 25s timeout.
        let resp = tokio::time::timeout(Duration::from_secs(25), resp_fut)
            .await
            .context("timeout waiting for ReceiveMessages headers")?
            .context("ReceiveMessages response error")?;
        if !resp.status().is_success() {
            bail!("ReceiveMessages HTTP {}", resp.status());
        }
        if let Some(st) = resp.headers().get("grpc-status").and_then(|v| v.to_str().ok()) {
            if st != "0" {
                let msg = resp
                    .headers()
                    .get("grpc-message")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                bail!("ReceiveMessages rejected: grpc-status={} msg={:?}", st, msg);
            }
        }
        Ok(Self {
            body: resp.into_body(),
            buf: BytesMut::new(),
            _driver: driver,
        })
    }

    /// Reads the next protobuf message frame from the stream, or `Ok(None)` on clean EOF.
    pub async fn next_message(&mut self, idle_timeout: Duration) -> Result<Option<Vec<u8>>> {
        loop {
            if let Some(len) = next_frame_len(&self.buf)? {
                if self.buf.len() >= FRAME_HEADER_BYTES + len {
                    let _ = self.buf.split_to(FRAME_HEADER_BYTES);
                    let msg = self.buf.split_to(len).to_vec();
                    return Ok(Some(msg));
                }
            }
            let chunk = tokio::time::timeout(idle_timeout, self.body.data())
                .await
                .context("ReceiveMessages stream idle timeout (missed PONG)")?;
            match chunk {
                Some(Ok(data)) => {
                    let _ = self.body.flow_control().release_capacity(data.len());
                    self.buf.extend_from_slice(&data);
                }
                Some(Err(e)) => bail!("ReceiveMessages stream error: {}", e),
                None => {
                    if let Ok(Some(tr)) = self.body.trailers().await {
                        if let Some(st) = tr.get("grpc-status").and_then(|v| v.to_str().ok()) {
                            if st != "0" {
                                let msg = tr
                                    .get("grpc-message")
                                    .and_then(|v| v.to_str().ok())
                                    .unwrap_or("");
                                bail!("ReceiveMessages closed with grpc-status={} msg={:?}", st, msg);
                            }
                        }
                    }
                    if !self.buf.is_empty() {
                        bail!("ReceiveMessages closed with an incomplete frame");
                    }
                    return Ok(None);
                }
            }
        }
    }
}

/// Decodes a `TachyonError` enum code from a base64 `grpc-status-details-bin` header.
fn decode_tachyon_error(b64: &str) -> Option<String> {
    let raw = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(b64.trim().trim_end_matches('='))
        .ok()?;
    let mut r = wire::ProtoReader::new(&raw);
    while let Ok(Some((fnum, val))) = r.next_field() {
        if let (3, wire::WireVal::Bytes(any_bytes)) = (fnum, val) {
            let mut ar = wire::ProtoReader::new(any_bytes);
            let mut is_tachyon = false;
            let mut inner: Option<&[u8]> = None;
            while let Ok(Some((af, aval))) = ar.next_field() {
                match (af, aval) {
                    (1, wire::WireVal::Bytes(b)) => {
                        if std::str::from_utf8(b)
                            .map(|s| s.ends_with("TachyonError"))
                            .unwrap_or(false)
                        {
                            is_tachyon = true;
                        }
                    }
                    (2, wire::WireVal::Bytes(b)) => inner = Some(b),
                    _ => {}
                }
            }
            if is_tachyon {
                if let Some(payload) = inner {
                    let mut er = wire::ProtoReader::new(payload);
                    while let Ok(Some((ef, eval))) = er.next_field() {
                        if let (1, wire::WireVal::Varint(code)) = (ef, eval) {
                            let name = match code {
                                1 => "UNSPECIFIED",
                                2 => "PREKEY_EXHAUSTED",
                                3 => "INVALID_PHONE_NUMBER",
                                4 => "REGISTRATION_NOT_FOUND",
                                5 => "REGISTRATION_UNAUTHENTICATED",
                                12 => "DESTINATION_NOT_FOUND",
                                29 => "DESTINATION_REGISTRATION_NOT_FOUND",
                                34 => "NEEDS_RCS_REPROVISION",
                                35 => "GROUP_NOT_FOUND",
                                39 => "NEEDS_TACHYGRAM_REGISTER",
                                40 => "DESTINATION_NON_RCS",
                                _ => "OTHER",
                            };
                            return Some(format!("{}({})", name, code));
                        }
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unary_frames_are_complete_and_unambiguous() {
        assert!(next_frame_len(&[0, 0]).unwrap().is_none());
        assert_eq!(decode_unary_frame(&frame_grpc(b"ok")).unwrap(), b"ok");
        assert!(decode_unary_frame(&frame_grpc(b"")).unwrap().is_empty());
        assert!(decode_unary_frame(&[]).is_err());
        assert!(decode_unary_frame(&[0, 0, 0, 0, 1]).is_err());
        assert!(decode_unary_frame(&[0, 0, 0, 0, 0, 0]).is_err());
        assert!(next_frame_len(&[1, 0, 0, 0, 0]).is_err());
        let mut header = [0; FRAME_HEADER_BYTES];
        header[1..].copy_from_slice(&((MAX_FRAME_BYTES + 1) as u32).to_be_bytes());
        assert!(next_frame_len(&header).is_err());
    }

    #[tokio::test]
    async fn dropping_driver_cancels_connection_task() {
        let (stopped_tx, stopped_rx) = tokio::sync::oneshot::channel::<()>();
        let driver = ConnectionDriver(tokio::spawn(async move {
            let _stop_on_drop = stopped_tx;
            std::future::pending::<()>().await;
        }));
        drop(driver);
        let dropped = tokio::time::timeout(Duration::from_secs(1), stopped_rx).await;
        assert!(matches!(dropped, Ok(Err(_))));
    }

    #[test]
    fn decodes_tachyon_error_from_status_details() {
        // Real google.rpc.Status containing TachyonError(39 = NEEDS_TACHYGRAM_REGISTER)
        let status_bytes = b"\x08\x03\x12%Request contains an invalid argument.\x1aY\nStype.googleapis.com/google.internal.communications.instantmessaging.v1.TachyonError\x12\x02\x08'";
        let b64 = base64::engine::general_purpose::STANDARD_NO_PAD.encode(status_bytes);
        assert_eq!(
            decode_tachyon_error(&b64).as_deref(),
            Some("NEEDS_TACHYGRAM_REGISTER(39)")
        );
    }
}

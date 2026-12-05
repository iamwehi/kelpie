//! Posts encrypted messages to push services (RFC 8030 §5) over HTTPS (rustls, system roots).

use std::{error::Error as _, io, sync::Arc, time::Duration};

use bytes::Bytes;
use http::{Request, StatusCode, Uri, header};
use http_body_util::{BodyExt, Full, Limited};
use hyper_rustls::HttpsConnector;
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};

/// How long one delivery attempt may take.
const TIMEOUT: Duration = Duration::from_secs(15);
/// How much of a refusal's body is kept for the log.
const MAX_DETAIL: usize = 512;

/// RFC 8030 §5.3: how soon the device should get the message (battery versus latency).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Urgency {
    Normal,
    High,
}

impl Urgency {
    fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::High => "high",
        }
    }
}

/// The outcome of one attempt.
#[derive(Debug)]
pub(crate) enum Delivery {
    Delivered,
    /// 404 or 410: the subscription no longer exists.
    Gone,
    /// Any other error status.
    Refused {
        status: StatusCode,
        detail: String,
    },
    /// No answer (network, TLS, timeout).
    Failed(String),
}

pub(crate) struct Sender {
    client: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
}

impl std::fmt::Debug for Sender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sender").finish_non_exhaustive()
    }
}

impl Sender {
    pub(crate) fn new() -> io::Result<Self> {
        // rustls deprecates ring for lacking post-quantum key exchange; its alternative,
        // aws-lc-rs, is not under an OSI license we allow. The messages themselves are encrypted
        // end to end with Web Push's (classical, P-256) keys, which TLS cannot make any stronger,
        // so TLS here only hides metadata from the network (docs/VERIFY.md §5).
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = match hyper_rustls::HttpsConnectorBuilder::new()
            .with_provider_and_native_roots(provider.clone())
        {
            Ok(builder) => builder,
            Err(error) => {
                // Still serve http:// endpoints; https ones fail with a certificate error.
                tracing::warn!(%error, "no system root certificates; https push endpoints will fail");
                let config = rustls::ClientConfig::builder_with_provider(provider)
                    .with_safe_default_protocol_versions()
                    .map_err(io::Error::other)?
                    .with_root_certificates(rustls::RootCertStore::empty())
                    .with_no_client_auth();
                hyper_rustls::HttpsConnectorBuilder::new().with_tls_config(config)
            }
        };
        let https = builder.https_or_http().enable_http1().build();
        Ok(Self {
            client: Client::builder(TokioExecutor::new()).build(https),
        })
    }

    /// Posts an `aes128gcm` body to `endpoint`.
    pub(crate) async fn post(
        &self,
        endpoint: &Uri,
        body: Vec<u8>,
        authorization: &str,
        urgency: Urgency,
        topic: Option<&str>,
        ttl: Duration,
    ) -> Delivery {
        let mut request = Request::post(endpoint.clone())
            .header(header::CONTENT_ENCODING, "aes128gcm")
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::AUTHORIZATION, authorization)
            .header("TTL", ttl.as_secs())
            .header("Urgency", urgency.as_str());
        if let Some(topic) = topic {
            request = request.header("Topic", topic);
        }
        let request = match request.body(Full::new(Bytes::from(body))) {
            Ok(request) => request,
            Err(e) => return Delivery::Failed(e.to_string()),
        };
        let response = match tokio::time::timeout(TIMEOUT, self.client.request(request)).await {
            Err(_) => return Delivery::Failed("the push service did not answer in time".into()),
            Ok(Err(e)) => return Delivery::Failed(chain(&e)),
            Ok(Ok(response)) => response,
        };
        let status = response.status();
        if status.is_success() {
            return Delivery::Delivered;
        }
        if matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE) {
            return Delivery::Gone;
        }
        let detail = match Limited::new(response.into_body(), 64 * 1024)
            .collect()
            .await
        {
            Ok(body) => {
                let bytes = body.to_bytes();
                let text = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_DETAIL)]);
                text.split_whitespace().collect::<Vec<_>>().join(" ")
            }
            Err(_) => String::new(),
        };
        Delivery::Refused { status, detail }
    }
}

/// An error with its causes, which hyper keeps out of its own message.
fn chain(error: &hyper_util::client::legacy::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text += &format!(": {cause}");
        source = cause.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urgency_names_follow_rfc_8030() {
        assert_eq!(Urgency::High.as_str(), "high");
        assert_eq!(Urgency::Normal.as_str(), "normal");
    }
}

//! Notifications through UnifiedPush (Web Push, RFC 8030).
//!
//! Each device registers where its notifications go (`PUT /v1/push`): an endpoint URL that its
//! push distributor (ntfy, NextPush, …) handed out, plus the keys to encrypt for it. A bridge
//! keeps one subscription per device, so several phones (or topics) are notified side by side.
//! Messages are JSON [`PushNotice`]s, encrypted end to end (RFC 8291) and signed with the
//! bridge's VAPID key (RFC 8292), which the app passes to `UnifiedPush.register`.

mod notify;
mod send;
pub(crate) mod webpush;

use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use http::Uri;
use kelpie_proto::{AgentStatus, MAX_PUSH_ENDPOINT, PushNotice, PushSubscription};
use serde::{Deserialize, Serialize};

pub(crate) use notify::run as watch;

use crate::config::{PUSH_STATUSES, PushConfig};
use send::{Delivery, Sender, Urgency};
use webpush::{DeviceKeys, Vapid, WebPushError};

/// Most devices one bridge sends notifications to.
pub const MAX_DEVICES: usize = 32;
/// Longest device id accepted (`X-Kelpie-Device`).
const MAX_DEVICE_ID: usize = 128;
/// How long a push service keeps an undelivered notification.
const TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a VAPID token is valid (RFC 8292 allows up to 24 hours).
const VAPID_LIFETIME: Duration = Duration::from_secs(12 * 60 * 60);
/// Waits before retrying a notification the push service did not take.
const RETRIES: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(10)];

/// Whether and how the bridge sends notifications.
#[derive(Debug, Clone)]
pub struct PushPolicy {
    /// Where the VAPID key and subscriptions are kept; `None`: push is off.
    state_file: Option<PathBuf>,
    notify: Vec<AgentStatus>,
    debounce: Duration,
    excerpt: bool,
    allow_http: bool,
    contact: Option<String>,
    retries: Vec<Duration>,
}

impl Default for PushPolicy {
    /// Off: tests and embedders opt in with [`PushPolicy::in_file`].
    fn default() -> Self {
        Self::disabled()
    }
}

impl PushPolicy {
    /// As configured, keeping state in `state_file` (see [`crate::config::Config::push_state_path`]).
    pub fn from_config(config: &PushConfig, state_file: PathBuf) -> Self {
        Self {
            state_file: config.enabled.then_some(state_file),
            notify: config.notify.clone(),
            debounce: Duration::from_secs(config.debounce_secs),
            excerpt: config.excerpt,
            allow_http: config.allow_http,
            contact: config.contact.clone(),
            retries: RETRIES.to_vec(),
        }
    }

    pub fn disabled() -> Self {
        Self {
            state_file: None,
            notify: PUSH_STATUSES.to_vec(),
            debounce: Duration::from_secs(5),
            excerpt: true,
            allow_http: false,
            contact: None,
            retries: RETRIES.to_vec(),
        }
    }

    /// Push on with default settings, keeping state in `state_file`.
    pub fn in_file(state_file: impl Into<PathBuf>) -> Self {
        Self {
            state_file: Some(state_file.into()),
            ..Self::disabled()
        }
    }

    /// How long a status must last before it is notified.
    pub fn with_debounce(self, debounce: Duration) -> Self {
        Self { debounce, ..self }
    }

    /// Whether `http://` endpoints are accepted.
    pub fn with_http(self, allow_http: bool) -> Self {
        Self { allow_http, ..self }
    }

    /// Waits between delivery attempts (none: a single attempt).
    pub fn with_retries(self, retries: Vec<Duration>) -> Self {
        Self { retries, ..self }
    }

    pub fn enabled(&self) -> bool {
        self.state_file.is_some()
    }

    fn notifies(&self, status: AgentStatus) -> bool {
        self.notify.contains(&status)
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PushError {
    #[error("push notifications are turned off on this host")]
    Disabled,
    #[error("the request does not say which device it is from (X-Kelpie-Device)")]
    NoDevice,
    #[error("this device has not registered for notifications")]
    NotRegistered,
    #[error("{0}")]
    BadEndpoint(String),
    #[error(transparent)]
    Keys(#[from] WebPushError),
    #[error("already sending notifications to {MAX_DEVICES} devices")]
    TooMany,
    #[error("the push service did not take the notification: {0}")]
    Delivery(String),
    #[error("{path}: {message}")]
    State { path: PathBuf, message: String },
    #[error("cannot save push subscriptions: {0}")]
    Io(#[from] io::Error),
}

/// The devices registered for notifications in the push state file `path`, with when each last
/// registered (Unix ms); none when there is no file. For `kelpie-bridge devices list`.
pub fn registered_devices(path: &Path) -> io::Result<BTreeMap<String, u64>> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str::<Saved>(&text)
            .map(|saved| {
                saved
                    .devices
                    .into_iter()
                    .map(|(id, d)| (id, d.updated_ms))
                    .collect()
            })
            .map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: {e}", path.display()),
                )
            }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e),
    }
}

/// What `push.json` holds.
#[derive(Debug, Serialize, Deserialize)]
struct Saved {
    /// VAPID private key, base64url.
    vapid_key: String,
    /// Subscriptions by device id.
    #[serde(default)]
    devices: BTreeMap<String, SavedDevice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SavedDevice {
    endpoint: String,
    p256dh: String,
    auth: String,
    /// When the device last registered (Unix ms).
    updated_ms: u64,
}

/// A device's subscription, parsed.
#[derive(Debug, Clone)]
struct Target {
    device: String,
    endpoint: Uri,
    keys: DeviceKeys,
}

/// The bridge's push state: its VAPID key and every device's subscription.
#[derive(Debug)]
pub(crate) struct Push {
    policy: PushPolicy,
    file: PathBuf,
    vapid: Vapid,
    host_id: String,
    host_label: String,
    devices: tokio::sync::Mutex<BTreeMap<String, SavedDevice>>,
    sender: Sender,
}

impl Push {
    /// Loads (or creates) the push state; `None` when push is off.
    pub(crate) fn open(
        policy: PushPolicy,
        host_id: &str,
        host_label: &str,
    ) -> Result<Option<Arc<Self>>, PushError> {
        let Some(file) = policy.state_file.clone() else {
            return Ok(None);
        };
        let state_error = |message: String| PushError::State {
            path: file.clone(),
            message,
        };
        let saved = match std::fs::read_to_string(&file) {
            Ok(text) => {
                serde_json::from_str::<Saved>(&text).map_err(|e| state_error(e.to_string()))?
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let saved = Saved {
                    vapid_key: Vapid::generate().to_text().to_string(),
                    devices: BTreeMap::new(),
                };
                crate::files::write_private(
                    &file,
                    &serde_json::to_vec_pretty(&saved).expect("serializes"),
                )?;
                saved
            }
            Err(e) => return Err(e.into()),
        };
        let vapid = Vapid::from_text(&saved.vapid_key)
            .ok_or_else(|| state_error("vapid_key is not a P-256 private key".into()))?;
        let sender = Sender::new().map_err(|e| state_error(format!("TLS setup failed: {e}")))?;
        Ok(Some(Arc::new(Self {
            policy,
            file,
            vapid,
            host_id: host_id.to_owned(),
            host_label: host_label.to_owned(),
            devices: tokio::sync::Mutex::new(saved.devices),
            sender,
        })))
    }

    pub(crate) fn policy(&self) -> &PushPolicy {
        &self.policy
    }

    /// The VAPID public key devices register with.
    pub(crate) fn public_key(&self) -> &str {
        self.vapid.public_key()
    }

    async fn save(&self, devices: &BTreeMap<String, SavedDevice>) -> Result<(), PushError> {
        let saved = Saved {
            vapid_key: self.vapid.to_text().to_string(),
            devices: devices.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&saved).expect("serializes");
        let file = self.file.clone();
        tokio::task::spawn_blocking(move || crate::files::write_private(&file, &bytes))
            .await
            .map_err(io::Error::other)??;
        Ok(())
    }

    /// Sends `device`'s notifications to `subscription` from now on (replacing an earlier one).
    pub(crate) async fn subscribe(
        &self,
        device: Option<&str>,
        subscription: PushSubscription,
    ) -> Result<(), PushError> {
        let device = device_id(device)?;
        self.endpoint(&subscription.endpoint)?;
        DeviceKeys::parse(&subscription.p256dh, &subscription.auth)?;
        let mut devices = self.devices.lock().await;
        if !devices.contains_key(device) && devices.len() >= MAX_DEVICES {
            return Err(PushError::TooMany);
        }
        let entry = SavedDevice {
            endpoint: subscription.endpoint,
            p256dh: subscription.p256dh,
            auth: subscription.auth,
            updated_ms: now_ms(),
        };
        let changed = devices.get(device).is_none_or(|old| {
            (&old.endpoint, &old.p256dh, &old.auth) != (&entry.endpoint, &entry.p256dh, &entry.auth)
        });
        devices.insert(device.to_owned(), entry);
        if changed {
            tracing::info!(device, "push subscription registered");
        }
        self.save(&devices).await
    }

    /// Stops notifying `device`.
    pub(crate) async fn unsubscribe(&self, device: Option<&str>) -> Result<(), PushError> {
        let device = device_id(device)?;
        let mut devices = self.devices.lock().await;
        if devices.remove(device).is_none() {
            return Err(PushError::NotRegistered);
        }
        tracing::info!(device, "push subscription removed");
        self.save(&devices).await
    }

    /// Stops notifying `device` (revoked); returns whether it was registered.
    pub(crate) async fn remove_revoked(&self, device: &str) -> Result<bool, PushError> {
        let mut devices = self.devices.lock().await;
        if devices.remove(device).is_none() {
            return Ok(false);
        }
        self.save(&devices).await?;
        Ok(true)
    }

    /// Sends a test notice to `device` (one attempt), reporting the push service's refusal.
    pub(crate) async fn test(&self, device: Option<&str>) -> Result<(), PushError> {
        let device = device_id(device)?;
        let target = {
            let devices = self.devices.lock().await;
            let saved = devices.get(device).ok_or(PushError::NotRegistered)?;
            self.target(device, saved)?
        };
        let notice = PushNotice::Test {
            host_id: self.host_id.clone(),
            host_label: self.host_label.clone(),
        };
        let message = serde_json::to_vec(&notice).expect("serializes");
        let delivery = self
            .deliver(
                &target,
                &message,
                Urgency::High,
                None,
                Duration::from_secs(300),
            )
            .await;
        match delivery {
            Delivery::Delivered => Ok(()),
            Delivery::Gone => {
                self.forget(&target).await;
                Err(PushError::Delivery(
                    "the endpoint no longer exists; register again".into(),
                ))
            }
            Delivery::Refused { status, detail } => Err(PushError::Delivery(
                format!("{status} {detail}").trim().to_owned(),
            )),
            Delivery::Failed(e) => Err(PushError::Delivery(e)),
        }
    }

    /// Sends `notice` to every device, retrying per the policy; drops subscriptions the push
    /// service says are gone.
    pub(crate) async fn broadcast(
        &self,
        notice: &PushNotice,
        urgency: Urgency,
        topic: Option<&str>,
    ) {
        let message = serde_json::to_vec(notice).expect("serializes");
        let targets: Vec<Target> = {
            let devices = self.devices.lock().await;
            devices
                .iter()
                .filter_map(|(device, saved)| match self.target(device, saved) {
                    Ok(t) => Some(t),
                    Err(error) => {
                        tracing::warn!(device, %error, "unusable push subscription");
                        None
                    }
                })
                .collect()
        };
        let sends = targets
            .iter()
            .map(|target| self.deliver_retrying(target, &message, urgency, topic));
        futures_util::future::join_all(sends).await;
    }

    async fn deliver_retrying(
        &self,
        target: &Target,
        message: &[u8],
        urgency: Urgency,
        topic: Option<&str>,
    ) {
        let mut waits = self.policy.retries.iter();
        loop {
            match self.deliver(target, message, urgency, topic, TTL).await {
                Delivery::Delivered => return,
                Delivery::Gone => {
                    tracing::info!(device = %target.device, "push endpoint is gone; removing it");
                    self.forget(target).await;
                    return;
                }
                Delivery::Refused { status, detail } if !retryable(status) => {
                    tracing::warn!(device = %target.device, %status, detail, "push service refused a notification");
                    return;
                }
                failure => {
                    let Some(wait) = waits.next() else {
                        tracing::warn!(device = %target.device, ?failure, "giving up on a notification");
                        return;
                    };
                    tracing::debug!(device = %target.device, ?failure, "retrying a notification");
                    tokio::time::sleep(*wait).await;
                }
            }
        }
    }

    async fn deliver(
        &self,
        target: &Target,
        message: &[u8],
        urgency: Urgency,
        topic: Option<&str>,
        ttl: Duration,
    ) -> Delivery {
        let body = match webpush::encrypt(message, &target.keys) {
            Ok(body) => body,
            Err(e) => return Delivery::Failed(e.to_string()),
        };
        let audience = format!(
            "{}://{}",
            target.endpoint.scheme_str().unwrap_or("https"),
            target.endpoint.authority().map_or("", |a| a.as_str())
        );
        let expires = (SystemTime::now() + VAPID_LIFETIME)
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let authorization =
            self.vapid
                .authorization(&audience, expires, self.policy.contact.as_deref());
        self.sender
            .post(&target.endpoint, body, &authorization, urgency, topic, ttl)
            .await
    }

    /// Removes a subscription, unless the device registered another one meanwhile.
    async fn forget(&self, target: &Target) {
        let mut devices = self.devices.lock().await;
        if devices
            .get(&target.device)
            .is_some_and(|d| d.endpoint == target.endpoint.to_string())
        {
            devices.remove(&target.device);
            if let Err(error) = self.save(&devices).await {
                tracing::warn!(%error, "cannot save push subscriptions");
            }
        }
    }

    fn target(&self, device: &str, saved: &SavedDevice) -> Result<Target, PushError> {
        Ok(Target {
            device: device.to_owned(),
            endpoint: self.endpoint(&saved.endpoint)?,
            keys: DeviceKeys::parse(&saved.p256dh, &saved.auth)?,
        })
    }

    /// Checks an endpoint URL: absolute, `https` (or `http` when allowed), not too long.
    fn endpoint(&self, text: &str) -> Result<Uri, PushError> {
        let bad = |why: &str| PushError::BadEndpoint(format!("endpoint {why}"));
        if text.len() > MAX_PUSH_ENDPOINT {
            return Err(bad(&format!("is longer than {MAX_PUSH_ENDPOINT} bytes")));
        }
        let uri: Uri = text.parse().map_err(|_| bad("is not a URL"))?;
        if uri.host().is_none_or(str::is_empty) {
            return Err(bad("has no host"));
        }
        match uri.scheme_str() {
            Some("https") => Ok(uri),
            Some("http") if self.policy.allow_http => Ok(uri),
            Some("http") => Err(bad(
                "uses http://; set allow_http = true under [push] in the bridge's config.toml to allow it",
            )),
            _ => Err(bad("must be an https:// URL")),
        }
    }

    pub(crate) fn host_id(&self) -> &str {
        &self.host_id
    }

    pub(crate) fn host_label(&self) -> &str {
        &self.host_label
    }
}

/// Server errors and rate limits may pass; anything else will not.
fn retryable(status: http::StatusCode) -> bool {
    status.is_server_error() || status == http::StatusCode::TOO_MANY_REQUESTS
}

fn device_id(device: Option<&str>) -> Result<&str, PushError> {
    device
        .filter(|d| {
            !d.is_empty() && d.len() <= MAX_DEVICE_ID && d.bytes().all(|b| b.is_ascii_graphic())
        })
        .ok_or(PushError::NoDevice)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn subscription(endpoint: &str) -> PushSubscription {
        let (_, p256dh, auth) = webpush::tests::device();
        PushSubscription {
            endpoint: endpoint.into(),
            p256dh,
            auth: webpush::encode(&auth),
        }
    }

    fn open(dir: &Path, policy: impl FnOnce(PushPolicy) -> PushPolicy) -> Arc<Push> {
        Push::open(
            policy(PushPolicy::in_file(dir.join("push.json"))),
            "h1",
            "box",
        )
        .unwrap()
        .unwrap()
    }

    #[test]
    fn disabled_policy_opens_nothing() {
        assert!(
            Push::open(PushPolicy::disabled(), "h", "l")
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn subscriptions_persist_privately_with_a_stable_key() {
        let dir = tempfile::tempdir().unwrap();
        let push = open(dir.path(), |p| p);
        let key = push.public_key().to_owned();
        push.subscribe(Some("phone"), subscription("https://ntfy.example/upA"))
            .await
            .unwrap();
        push.subscribe(Some("tablet"), subscription("https://ntfy.example/upB"))
            .await
            .unwrap();
        // The same device again replaces its subscription.
        push.subscribe(Some("phone"), subscription("https://ntfy.example/upC"))
            .await
            .unwrap();
        let file = dir.path().join("push.json");
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        drop(push);

        let push = open(dir.path(), |p| p);
        assert_eq!(push.public_key(), key);
        let devices = push.devices.lock().await.clone();
        let endpoints: Vec<_> = devices
            .iter()
            .map(|(d, s)| (d.as_str(), s.endpoint.as_str()))
            .collect();
        assert_eq!(
            endpoints,
            [
                ("phone", "https://ntfy.example/upC"),
                ("tablet", "https://ntfy.example/upB")
            ]
        );
        push.unsubscribe(Some("phone")).await.unwrap();
        assert!(matches!(
            push.unsubscribe(Some("phone")).await,
            Err(PushError::NotRegistered)
        ));
        assert!(matches!(
            push.test(Some("phone")).await,
            Err(PushError::NotRegistered)
        ));
    }

    #[tokio::test]
    async fn rejects_bad_requests() {
        let dir = tempfile::tempdir().unwrap();
        let push = open(dir.path(), |p| p);
        let ok = subscription("https://push.example/x");
        assert!(matches!(
            push.subscribe(None, ok.clone()).await,
            Err(PushError::NoDevice)
        ));
        assert!(matches!(
            push.subscribe(Some("a b"), ok.clone()).await,
            Err(PushError::NoDevice)
        ));
        for endpoint in [
            "http://push.example/x".to_owned(),
            "ftp://push.example/x".to_owned(),
            "/relative".to_owned(),
            "not a url".to_owned(),
            format!("https://push.example/{}", "x".repeat(MAX_PUSH_ENDPOINT)),
        ] {
            let result = push.subscribe(Some("d"), subscription(&endpoint)).await;
            assert!(
                matches!(result, Err(PushError::BadEndpoint(_))),
                "{endpoint}: {result:?}"
            );
        }
        let mut bad_key = ok.clone();
        bad_key.p256dh = "AAAA".into();
        assert!(matches!(
            push.subscribe(Some("d"), bad_key).await,
            Err(PushError::Keys(WebPushError::PublicKey))
        ));

        let http = open(dir.path(), |p| p.with_http(true));
        http.subscribe(Some("d"), subscription("http://192.168.1.2:8080/up"))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn device_count_is_limited() {
        let dir = tempfile::tempdir().unwrap();
        let push = open(dir.path(), |p| p);
        for i in 0..MAX_DEVICES {
            push.subscribe(Some(&format!("d{i}")), subscription("https://p.example/x"))
                .await
                .unwrap();
        }
        assert!(matches!(
            push.subscribe(Some("one-more"), subscription("https://p.example/x"))
                .await,
            Err(PushError::TooMany)
        ));
        // Re-registering an existing device still works.
        push.subscribe(Some("d0"), subscription("https://p.example/y"))
            .await
            .unwrap();
    }

    #[test]
    fn a_corrupt_state_file_is_reported_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("push.json");
        std::fs::write(&file, "{ nope").unwrap();
        let err = Push::open(PushPolicy::in_file(&file), "h", "l").unwrap_err();
        assert!(err.to_string().contains("push.json"), "{err}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ nope");
    }
}

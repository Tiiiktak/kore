//! Real HTTP notification dispatcher supporting `webhook`, `feishu`, `dingtalk`,
//! `infoflow`, `bark`, and `ntfy` with per-(session, event) cooldown and history ring.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tracing::warn;
use uuid::Uuid;

use crate::share_store::unix_now;
use crate::state_store::{NotifyHistoryEntry, WorkbenchStore};

#[derive(Clone)]
pub struct NotifyDispatcher {
    http_external: reqwest::Client,
    http_local: reqwest::Client,
    store: WorkbenchStore,
    cooldowns: Arc<Mutex<HashMap<String, Instant>>>,
}

#[derive(Debug, Clone)]
struct ChannelSpec {
    id: String,
    kind: String,
    url: String,
    enabled: bool,
    token: String,
    to_id: String,
}

impl ChannelSpec {
    fn from_value(v: &Value, idx: usize) -> Option<Self> {
        let url = v["url"]
            .as_str()
            .or_else(|| v["webhook"].as_str())
            .or_else(|| v["webhook_url"].as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if url.is_empty() {
            return None;
        }
        let id = v["id"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| format!("ch_{idx}"));
        let kind = v["type"]
            .as_str()
            .or_else(|| v["kind"].as_str())
            .unwrap_or("webhook")
            .trim()
            .to_ascii_lowercase();
        let enabled = v["enabled"].as_bool().unwrap_or(true);
        let token = v["token"]
            .as_str()
            .or_else(|| v["secret"].as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let to_id = v["toid"]
            .as_str()
            .or_else(|| v["to_id"].as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        Some(Self {
            id,
            kind,
            url,
            enabled,
            token,
            to_id,
        })
    }
}

fn is_local_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
        .unwrap_or(&lower);
    let host_port = rest.split('/').next().unwrap_or("");
    let host = if let Some(b) = host_port.strip_prefix('[') {
        b.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    if host == "localhost"
        || host == "::1"
        || host.starts_with("127.")
        || host.starts_with("10.")
        || host.starts_with("192.168.")
        || host.ends_with(".baidu-int.com")
    {
        return true;
    }
    if let Some(after_172) = host.strip_prefix("172.") {
        if let Some(octet) = after_172.split('.').next().and_then(|s| s.parse::<u8>().ok()) {
            if (16..=31).contains(&octet) {
                return true;
            }
        }
    }
    false
}

impl NotifyDispatcher {
    pub fn new(store: WorkbenchStore) -> Self {
        let http_external = reqwest::Client::builder()
            .timeout(Duration::from_secs(6))
            .build()
            .expect("build external notify reqwest client");
        let http_local = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(6))
            .build()
            .expect("build local notify reqwest client");
        Self {
            http_external,
            http_local,
            store,
            cooldowns: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn client_for(&self, url: &str) -> &reqwest::Client {
        if is_local_url(url) {
            &self.http_local
        } else {
            &self.http_external
        }
    }

    fn channels_from_config(&self) -> (bool, u64, Value, Vec<ChannelSpec>) {
        let cfg = self.store.get_config();
        let notif = cfg.get("notifications").cloned().unwrap_or_else(|| json!({}));
        let enabled = notif["enabled"].as_bool().unwrap_or(false);
        let cooldown_s = notif["cooldown_s"].as_u64().unwrap_or(60);
        let events = notif.get("events").cloned().unwrap_or_else(|| json!({}));
        let channels = notif["channels"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .enumerate()
                    .filter_map(|(i, v)| ChannelSpec::from_value(v, i))
                    .collect()
            })
            .unwrap_or_default();
        (enabled, cooldown_s, events, channels)
    }

    async fn dispatch_one(
        &self,
        ch: &ChannelSpec,
        event: &str,
        session_key: &str,
        title: &str,
        body: &str,
    ) -> NotifyHistoryEntry {
        let client = self.client_for(&ch.url);
        let text_line = if title.is_empty() {
            body.to_string()
        } else if body.is_empty() {
            title.to_string()
        } else {
            format!("[{title}] {body}")
        };

        let mut req = match ch.kind.as_str() {
            "feishu" => client.post(&ch.url).json(&json!({
                "msg_type": "text",
                "content": { "text": text_line },
            })),
            "dingtalk" => client.post(&ch.url).json(&json!({
                "msgtype": "text",
                "text": { "content": text_line },
            })),
            "infoflow" => {
                if ch.to_id.is_empty() {
                    client.post(&ch.url).json(&json!({
                        "msgtype": "text",
                        "text": { "content": text_line },
                    }))
                } else {
                    let toid_val: Value = ch
                        .to_id
                        .parse::<i64>()
                        .map(|n| json!([n]))
                        .unwrap_or_else(|_| json!([ch.to_id]));
                    client.post(&ch.url).json(&json!({
                        "message": {
                            "header": { "toid": toid_val },
                            "body": [{ "type": "TEXT", "content": text_line }],
                        }
                    }))
                }
            }
            "bark" => client.post(&ch.url).json(&json!({
                "title": if title.is_empty() { "Kore" } else { title },
                "body": body,
                "group": "kore",
            })),
            "ntfy" => client
                .post(&ch.url)
                .header("Title", if title.is_empty() { "Kore" } else { title })
                .body(body.to_string()),
            _ => client.post(&ch.url).json(&json!({
                "event": event,
                "session_key": session_key,
                "title": title,
                "body": body,
                "ts": unix_now(),
            })),
        };

        if !ch.token.is_empty() && matches!(ch.kind.as_str(), "webhook" | "ntfy") {
            req = req.bearer_auth(&ch.token);
        }

        let (ok, status_code, error) = match req.send().await {
            Ok(resp) => {
                let code = resp.status().as_u16();
                if resp.status().is_success() {
                    (true, code, String::new())
                } else {
                    let msg = resp.text().await.unwrap_or_default();
                    let short = msg.chars().take(240).collect::<String>();
                    (false, code, format!("HTTP {code}: {short}"))
                }
            }
            Err(e) => {
                warn!(channel = %ch.id, kind = %ch.kind, error = %e, "notification dispatch failed");
                (false, 0, e.to_string())
            }
        };

        let entry = NotifyHistoryEntry {
            id: format!("ntf_{}", &Uuid::new_v4().simple().to_string()[..10]),
            channel_id: ch.id.clone(),
            channel_type: ch.kind.clone(),
            event: event.to_string(),
            title: title.to_string(),
            body: body.to_string(),
            ok,
            status_code,
            error,
            ts: unix_now(),
        };
        self.store.push_notify_history(entry.clone());
        entry
    }

    pub async fn send_test(
        &self,
        channel_id: Option<&str>,
        title: Option<&str>,
        body: Option<&str>,
    ) -> Value {
        let (_, _, _, channels) = self.channels_from_config();
        let targets: Vec<ChannelSpec> = match channel_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(cid) => channels.into_iter().filter(|c| c.id == cid).collect(),
            None => channels.into_iter().filter(|c| c.enabled).collect(),
        };
        if targets.is_empty() {
            return json!({
                "ok": false,
                "error": "no matching enabled notification channels configured",
                "results": [],
                "history": self.store.list_notify_history(),
            });
        }

        let ttl = title.filter(|s| !s.trim().is_empty()).unwrap_or("Kore v2 Test Notification");
        let msg = body
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("Notification delivery verified from kore-daemon v2.");

        let mut results = Vec::with_capacity(targets.len());
        for ch in &targets {
            results.push(self.dispatch_one(ch, "test", "", ttl, msg).await);
        }
        let all_ok = results.iter().all(|r| r.ok);
        json!({
            "ok": all_ok,
            "results": results,
            "history": self.store.list_notify_history(),
        })
    }

    pub async fn on_activity_event(
        &self,
        event: &str,
        session_key: &str,
        title: &str,
        body: &str,
    ) -> Vec<NotifyHistoryEntry> {
        let (enabled, cooldown_s, events, channels) = self.channels_from_config();
        if !enabled {
            return Vec::new();
        }
        if events.get(event).and_then(|v| v.as_bool()) == Some(false) {
            return Vec::new();
        }

        let cd_key = format!("{session_key}:{event}");
        {
            let mut cd = self.cooldowns.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            if let Some(&last) = cd.get(&cd_key) {
                if now.duration_since(last) < Duration::from_secs(cooldown_s) {
                    return Vec::new();
                }
            }
            cd.insert(cd_key, now);
            if cd.len() > 1024 {
                cd.retain(|_, ts| now.duration_since(*ts) < Duration::from_secs(cooldown_s.max(60)));
            }
        }

        let mut out = Vec::new();
        for ch in channels.into_iter().filter(|c| c.enabled) {
            out.push(self.dispatch_one(&ch, event, session_key, title, body).await);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn webhook_test_dispatch_and_cooldown_work() {
        let dir = std::env::temp_dir().join(format!("kore-notify-test-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = WorkbenchStore::open(&dir);

        // Local mock webhook server counting hits
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let h = Arc::clone(&hits_srv);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = s.read(&mut buf).await;
                    h.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 2\r\n\r\nok").await;
                });
            }
        });

        store.patch_config(json!({
            "notifications": {
                "enabled": true,
                "cooldown_s": 60,
                "events": { "done": true, "error": true },
                "channels": [{
                    "id": "wh1",
                    "type": "webhook",
                    "url": format!("http://127.0.0.1:{port}/hook"),
                    "enabled": true
                }]
            }
        }));

        let dispatcher = NotifyDispatcher::new(store.clone());
        let res = dispatcher.send_test(Some("wh1"), Some("Hello"), Some("Body")).await;
        assert_eq!(res["ok"], true);
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);

        // First activity event dispatches; immediate repeat is suppressed by cooldown
        let r1 = dispatcher.on_activity_event("done", "127.0.0.1/kore-a", "Done", "Finished").await;
        assert_eq!(r1.len(), 1);
        assert!(r1[0].ok);
        let r2 = dispatcher.on_activity_event("done", "127.0.0.1/kore-a", "Done", "Again").await;
        assert!(r2.is_empty());
        assert_eq!(store.list_notify_history().len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

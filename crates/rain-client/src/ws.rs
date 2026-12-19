//! Auto-reconnecting WebSocket subscription for `/v1/events`.

use std::time::Duration;

use futures_util::StreamExt as _;
use rain_core::VaultEvent;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use url::Url;

use crate::error::ClientError;

const INITIAL_BACKOFF: Duration = Duration::from_millis(100);
const MAX_BACKOFF: Duration = Duration::from_secs(2);

/// Handle to a background auto-reconnecting `/v1/events` WebSocket stream.
///
/// Dropping this handle cancels the reconnect loop cleanly.
pub struct EventSubscription {
    rx: mpsc::UnboundedReceiver<VaultEvent>,
    connected_rx: watch::Receiver<bool>,
    cancel_tx: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl EventSubscription {
    pub(crate) fn spawn(base_url: &str, token: &str) -> Result<Self, ClientError> {
        let ws_url = http_to_ws_events_url(base_url)?;
        let bearer = token.to_owned();
        let (tx, rx) = mpsc::unbounded_channel();
        let (connected_tx, connected_rx) = watch::channel(false);
        let (cancel_tx, mut cancel_rx) = oneshot::channel();

        let task = tokio::spawn(async move {
            let mut backoff = INITIAL_BACKOFF;
            let mut ever_connected = false;

            loop {
                let mut req = match ws_url.clone().into_client_request() {
                    Ok(r) => r,
                    Err(_) => break,
                };
                if let Ok(val) = format!("Bearer {bearer}").parse() {
                    req.headers_mut().insert("Authorization", val);
                }

                let connect_fut = connect_async(req);
                let result = tokio::select! {
                    res = connect_fut => res,
                    _ = &mut cancel_rx => break,
                };

                match result {
                    Ok((mut ws, _)) => {
                        let _ = connected_tx.send(true);
                        if ever_connected {
                            let _ = tx.send(VaultEvent::VaultRescanned);
                        }
                        ever_connected = true;
                        backoff = INITIAL_BACKOFF;

                        loop {
                            let next = tokio::select! {
                                msg = ws.next() => msg,
                                _ = &mut cancel_rx => return,
                            };
                            match next {
                                Some(Ok(Message::Text(text))) => {
                                    if let Ok(ev) = serde_json::from_str::<VaultEvent>(&text)
                                        && tx.send(ev).is_err()
                                    {
                                        return;
                                    }
                                }
                                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                                Some(Ok(_)) => {}
                            }
                        }
                        let _ = connected_tx.send(false);
                    }
                    Err(_) => {
                        let _ = connected_tx.send(false);
                    }
                }

                tokio::select! {
                    _ = tokio::time::sleep(backoff) => {}
                    _ = &mut cancel_rx => break,
                }
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        });

        Ok(Self {
            rx,
            connected_rx,
            cancel_tx: Some(cancel_tx),
            task: Some(task),
        })
    }

    /// Receives the next [`VaultEvent`], returning `None` if the background task stopped.
    pub async fn recv(&mut self) -> Option<VaultEvent> {
        self.rx.recv().await
    }

    /// Non-blocking poll for the next [`VaultEvent`].
    pub fn try_recv(&mut self) -> Option<VaultEvent> {
        self.rx.try_recv().ok()
    }

    /// Returns `true` if the WebSocket is currently connected.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        *self.connected_rx.borrow()
    }

    /// Waits up to `timeout` until the WebSocket reaches the connected state.
    pub async fn wait_connected(&mut self, timeout: Duration) -> bool {
        if *self.connected_rx.borrow() {
            return true;
        }
        let mut rx = self.connected_rx.clone();
        tokio::time::timeout(timeout, async move {
            while rx.changed().await.is_ok() {
                if *rx.borrow() {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false)
    }

    /// Cancels the subscription and waits for the background task to stop.
    pub async fn close(mut self) {
        if let Some(tx) = self.cancel_tx.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for EventSubscription {
    fn drop(&mut self) {
        if let Some(tx) = self.cancel_tx.take() {
            let _ = tx.send(());
        }
    }
}

fn http_to_ws_events_url(base_url: &str) -> Result<String, ClientError> {
    let mut url =
        Url::parse(base_url.trim()).map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
    match url.scheme() {
        "http" => {
            url.set_scheme("ws")
                .map_err(|()| ClientError::InvalidUrl("failed to set ws scheme".to_owned()))?;
        }
        "https" => {
            url.set_scheme("wss")
                .map_err(|()| ClientError::InvalidUrl("failed to set wss scheme".to_owned()))?;
        }
        "ws" | "wss" => {}
        other => {
            return Err(ClientError::InvalidUrl(format!(
                "unsupported scheme: {other}"
            )));
        }
    }
    {
        let mut segs = url
            .path_segments_mut()
            .map_err(|()| ClientError::InvalidUrl("base URL cannot be a base".to_owned()))?;
        segs.pop_if_empty();
        segs.push("v1");
        segs.push("events");
    }
    Ok(url.into())
}

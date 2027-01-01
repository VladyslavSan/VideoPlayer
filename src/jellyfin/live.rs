//! Changes pushed by the server. Jellyfin tells connected clients over a
//! WebSocket when items are added, changed or removed (a new season
//! arriving) and when the user's watched state changes elsewhere. The
//! connection runs on its own thread and reconnects by itself.
//!
//! The token goes in the Authorization header, as for every other request,
//! never in the address.

use std::io::ErrorKind;
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde::Deserialize;
use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use super::{Client, ItemUserData};

/// The server drops a client it hasn't heard from in 60 seconds.
const KEEP_ALIVE: Duration = Duration::from_secs(30);
/// If nothing at all arrives from the server for this long (not even a Pong),
/// assume a half-open connection and reconnect.
const LIVENESS_TIMEOUT: Duration = Duration::from_secs(90);
/// How long a read waits, so a stop request is noticed soon.
const READ_POLL: Duration = Duration::from_secs(1);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const RETRY_FIRST: Duration = Duration::from_secs(2);
/// Kept short, so a server that's back is noticed soon.
const RETRY_MAX: Duration = Duration::from_secs(15);
/// Stop retrying live updates only after this many consecutive 401/403
/// responses so a single transient auth error does not kill updates.
const AUTH_FAILURES_BEFORE_STOP: u32 = 3;

#[derive(Debug)]
struct AuthRejected(u16);

impl std::fmt::Display for AuthRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "server rejected authentication (HTTP {})", self.0)
    }
}

impl std::error::Error for AuthRejected {}

fn is_auth_error(error: &anyhow::Error) -> bool {
    error.downcast_ref::<AuthRejected>().is_some()
}

fn should_stop_on_auth(consecutive_auth_failures: u32) -> bool {
    consecutive_auth_failures >= AUTH_FAILURES_BEFORE_STOP
}

fn is_liveness_expired(last_received: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last_received) >= LIVENESS_TIMEOUT
}

#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// Items were added, changed or removed.
    Library,
    /// Watched state or resume points changed (here, on the TV, on the
    /// web): the new state of each item comes with it.
    UserData(Vec<ItemUserData>),
    /// Connected again after losing the connection; anything may have
    /// changed in between.
    Reconnected,
}

/// Listens while it's alive; dropping it closes the connection.
pub struct Watcher {
    stop: Arc<AtomicBool>,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Starts listening to `client`'s server. The receiver ends when the
/// watcher is dropped.
pub fn watch(client: &Client) -> Result<(Watcher, UnboundedReceiver<Change>)> {
    let url = socket_url(client.base())?;
    let auth = client.authorization();
    let stop = Arc::new(AtomicBool::new(false));
    let (sender, receiver) = unbounded();
    let running = stop.clone();
    thread::Builder::new()
        .name("jellyfin-live".into())
        .spawn(move || run(&url, &auth, &running, &sender))?;
    Ok((Watcher { stop }, receiver))
}

fn socket_url(base: &str) -> Result<String> {
    let base = base.trim_end_matches('/');
    if let Some(rest) = base.strip_prefix("https://") {
        Ok(format!("wss://{rest}/socket"))
    } else if let Some(rest) = base.strip_prefix("http://") {
        Ok(format!("ws://{rest}/socket"))
    } else {
        bail!("unexpected server address {base}")
    }
}

fn run(url: &str, auth: &str, stop: &AtomicBool, sender: &UnboundedSender<Change>) {
    let stopped = || stop.load(Ordering::Relaxed) || sender.is_closed();
    let mut retry = RETRY_FIRST;
    // Connecting after any failed attempt means changes may have been
    // missed (the app may even have started while the server was away).
    let mut missed = false;
    let mut last_error = String::new();
    let mut auth_failures = 0u32;
    while !stopped() {
        let mut connected = false;
        let result = listen(url, auth, &stopped, missed, |change| {
            connected = true;
            sender.unbounded_send(change).is_ok()
        });
        match result {
            Ok(()) => return,
            Err(e) => {
                let message = format!("{e:#}");
                if message != last_error {
                    eprintln!("[jellyfin] live updates: {message}");
                    last_error = message;
                }
                if is_auth_error(&e) {
                    if connected {
                        auth_failures = 0;
                    }
                    auth_failures = auth_failures.saturating_add(1);
                    if should_stop_on_auth(auth_failures) {
                        eprintln!(
                            "[jellyfin] live updates: stopping after {auth_failures} consecutive auth rejections"
                        );
                        return;
                    }
                } else {
                    auth_failures = 0;
                }
            }
        }
        missed = true;
        if connected {
            retry = RETRY_FIRST;
        }
        let until = Instant::now() + retry;
        while Instant::now() < until && !stopped() {
            thread::sleep(Duration::from_millis(250));
        }
        retry = (retry * 2).min(RETRY_MAX);
    }
}

/// One connection, until it fails (an error) or nobody listens anymore.
/// `notify` gets the changes and says whether to go on. Connections after
/// the first start with `Reconnected`.
fn listen(
    url: &str,
    auth: &str,
    stopped: &dyn Fn() -> bool,
    reconnect: bool,
    mut notify: impl FnMut(Change) -> bool,
) -> Result<()> {
    let mut socket = connect(url, auth)?;
    if reconnect && !notify(Change::Reconnected) {
        return Ok(());
    }
    keep_alive(&mut socket)?;
    let mut last_sent = Instant::now();
    let mut last_received = Instant::now();
    loop {
        if stopped() {
            let _ = socket.close(None);
            return Ok(());
        }
        if last_sent.elapsed() >= KEEP_ALIVE {
            keep_alive(&mut socket)?;
            let _ = socket.send(Message::Ping(Vec::new().into()));
            last_sent = Instant::now();
        }
        match socket.read() {
            Ok(Message::Text(text)) => {
                last_received = Instant::now();
                match parse(text.as_str()) {
                    Some(Pushed::Change(change)) => {
                        if !notify(change) {
                            return Ok(());
                        }
                    }
                    Some(Pushed::KeepAlive) => {
                        keep_alive(&mut socket)?;
                        last_sent = Instant::now();
                    }
                    _ => {}
                }
            }
            Ok(Message::Close(_)) => bail!("the server closed the connection"),
            Ok(Message::Ping(_) | Message::Pong(_) | Message::Binary(_)) => {
                last_received = Instant::now();
            }
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                if is_liveness_expired(last_received, Instant::now()) {
                    bail!("live updates timed out (no response from server)");
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
}

fn connect(url: &str, auth: &str) -> Result<WebSocket<MaybeTlsStream<TcpStream>>> {
    let mut request = url.into_client_request()?;
    request
        .headers_mut()
        .insert("Authorization", HeaderValue::from_str(auth)?);
    let uri = request.uri();
    let host = uri
        .host()
        .context("no host in the server address")?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let secure = uri.scheme_str() == Some("wss");
    let port = uri.port_u16().unwrap_or(if secure { 443 } else { 80 });
    let mut stream = None;
    let mut last_error = None;
    for address in crate::net::resolve(&host, port)? {
        match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last_error = Some(e),
        }
    }
    let stream = match (stream, last_error) {
        (Some(stream), _) => stream,
        (None, Some(e)) => return Err(e).context(format!("connecting to {host}")),
        (None, None) => bail!("{host} has no address"),
    };
    stream.set_read_timeout(Some(CONNECT_TIMEOUT))?;
    stream.set_write_timeout(Some(CONNECT_TIMEOUT))?;
    // The same socket: shortens reads once the handshake is done.
    let socket = stream.try_clone()?;
    let (websocket, _) =
        tungstenite::client_tls_with_config(request, stream, None, None).map_err(|e| match e {
            tungstenite::HandshakeError::Failure(tungstenite::Error::Http(resp))
                if matches!(resp.status().as_u16(), 401 | 403) =>
            {
                anyhow!(AuthRejected(resp.status().as_u16()))
            }
            other => anyhow!("{other}"),
        })?;
    socket.set_read_timeout(Some(READ_POLL))?;
    Ok(websocket)
}

fn keep_alive(socket: &mut WebSocket<MaybeTlsStream<TcpStream>>) -> Result<()> {
    socket.send(Message::text(r#"{"MessageType":"KeepAlive"}"#))?;
    Ok(())
}

enum Pushed {
    Change(Change),
    KeepAlive,
}

fn parse(text: &str) -> Option<Pushed> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Envelope {
        message_type: String,
        #[serde(default)]
        data: serde_json::Value,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct UserDataChanged {
        #[serde(default)]
        user_data_list: Vec<ItemUserData>,
    }
    let envelope: Envelope = serde_json::from_str(text).ok()?;
    match envelope.message_type.as_str() {
        "LibraryChanged" => Some(Pushed::Change(Change::Library)),
        "UserDataChanged" => {
            let changed: UserDataChanged = serde_json::from_value(envelope.data).ok()?;
            let items = changed
                .user_data_list
                .into_iter()
                .map(ItemUserData::normalized)
                .collect();
            Some(Pushed::Change(Change::UserData(items)))
        }
        "ForceKeepAlive" => Some(Pushed::KeepAlive),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_url_follows_the_server_address() {
        assert_eq!(
            socket_url("http://moto-moto-srv.local:8096").unwrap(),
            "ws://moto-moto-srv.local:8096/socket"
        );
        assert_eq!(
            socket_url("https://example.com/jellyfin/").unwrap(),
            "wss://example.com/jellyfin/socket"
        );
        assert!(socket_url("ftp://x").is_err());
    }

    fn change(text: &str) -> Option<Change> {
        match parse(text)? {
            Pushed::Change(change) => Some(change),
            Pushed::KeepAlive => None,
        }
    }

    #[test]
    fn reads_library_changes() {
        let text =
            r#"{"MessageType":"LibraryChanged","Data":{"ItemsAdded":["a"]},"MessageId":"x"}"#;
        assert_eq!(change(text), Some(Change::Library));
        assert!(parse("not json").is_none());
        assert!(parse(r#"{"MessageType":"Sessions","Data":[]}"#).is_none());
    }

    #[test]
    fn reads_the_play_states_pushed() {
        // As Jellyfin sends it when an episode is finished on another device.
        let text = r#"{"MessageType":"UserDataChanged","Data":{"UserId":"d29f2020b4894243ab6e08a0e469ccc7",
            "UserDataList":[{"PlayedPercentage":0,"PlaybackPositionTicks":0,"PlayCount":2,"IsFavorite":false,
            "LastPlayedDate":"2026-11-18T18:09:57.9751521Z","Played":true,"Key":"401","ItemId":"E836DACE-F2E5-5373-FDA9-3250DC1C5AAF"},
            {"UnplayedItemCount":3,"PlaybackPositionTicks":0,"PlayCount":0,"IsFavorite":false,"Played":false,"Key":"x",
            "ItemId":"ac3e3624aaaaaaaaaaaaaaaaaaaaaaaa"}]},"MessageId":"m"}"#;
        let Some(Change::UserData(items)) = change(text) else {
            panic!("not read");
        };
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].item_id, "e836dacef2e55373fda93250dc1c5aaf");
        assert!(items[0].data.played);
        assert_eq!(
            items[0].data.last_played_date.as_deref(),
            Some("2026-11-18T18:09:57.9751521Z")
        );
        assert_eq!(items[1].data.last_played_date, None);
    }

    #[test]
    fn recognizes_auth_rejection_and_liveness_timeout() {
        assert!(is_auth_error(&anyhow!(AuthRejected(401))));
        assert!(is_auth_error(&anyhow!(AuthRejected(403))));
        assert!(!is_auth_error(&anyhow!("connection reset")));
        assert!(!should_stop_on_auth(1));
        assert!(!should_stop_on_auth(2));
        assert!(should_stop_on_auth(3));

        let start = Instant::now();
        assert!(!is_liveness_expired(start, start + Duration::from_secs(89)));
        assert!(is_liveness_expired(start, start + Duration::from_secs(90)));
    }
}

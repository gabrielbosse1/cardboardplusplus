//! Protocol v2 settings client (TCP 42075): the bridge's window into the
//! driver-owned settings store. One JSON document per frame, framed as
//! `[u32 LE length][utf-8 JSON]` with length outside [2, 1 MiB] ending the
//! connection. Handshake is mandatory: `hello` first, and a TCP connect
//! alone never implies a compatible driver. Every request carries a `req`
//! correlation number; replies are matched on it, and broadcasts (`changed`,
//! `restart_required`, `state`) that arrive while a request is in flight are
//! buffered so no driver event is lost. The client is synchronous and
//! engine-free; the supervisor thread in settings_service wraps it.

use serde_json::{json, Value as Json};
use std::fmt;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

/// Control channel the driver listens on (PROTOCOL.md v2 plane). UDP 42070
/// legacy heartbeats are untouched by this module.
pub const CONTROL_PORT: u16 = 42075;
/// The only protocol version this client speaks. A driver answering with a
/// different version is incompatible, regardless of how well TCP connected.
pub const PROTOCOL_VERSION: u32 = 2;
/// Frame contract mirrors the driver: shorter than 2 bytes cannot be JSON,
/// longer than 1 MiB is abuse.
pub const MIN_FRAME_BYTES: usize = 2;
pub const MAX_FRAME_BYTES: usize = 1_048_576;
/// Default budget for one request/reply round trip.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// Default budget for the handshake. The driver answers immediately when it
/// is up, so anything past this is treated as a failed handshake.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);

/// Every way a client operation can fail, phrased so the UI can show it
/// without translation. `Offline`/`ConnectionLost` mean retry later;
/// `Incompatible` means do not retry until the driver or bridge is updated;
/// `DriverRejected` is the driver refusing one request (setting stays
/// unchanged, connection stays healthy).
#[derive(Debug, Clone, PartialEq)]
pub enum ClientError {
    /// TCP connect failed (driver not running, port closed, unreachable).
    Offline(String),
    /// The driver did not answer within the operation's budget.
    Timeout,
    /// An established connection dropped mid-operation.
    ConnectionLost(String),
    /// A frame violated the protocol (bad length, invalid UTF-8, bad JSON).
    Malformed(String),
    /// Handshake refused: the driver speaks a different protocol version.
    Incompatible { driver_protocol: Option<u32>, hint: String },
    /// The driver answered a request with an error reply.
    DriverRejected { code: String, message: String },
    /// A capabilities/state document could not be trusted (missing or
    /// mistyped required fields).
    InvalidSchema(String),
    /// Operation attempted before the handshake completed.
    NotConnected,
}
impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::Offline(detail) => write!(f, "driver offline: {detail}"),
            ClientError::Timeout => write!(f, "driver did not answer in time"),
            ClientError::ConnectionLost(detail) => write!(f, "connection lost: {detail}"),
            ClientError::Malformed(detail) => write!(f, "malformed driver message: {detail}"),
            ClientError::Incompatible { driver_protocol, hint } => write!(
                f,
                "protocol incompatible (driver speaks {}, this bridge speaks {PROTOCOL_VERSION}): {hint}",
                driver_protocol.map(|p| p.to_string()).unwrap_or_else(|| "unknown version".into())
            ),
            ClientError::DriverRejected { code, message } => write!(f, "driver rejected the change ({code}): {message}"),
            ClientError::InvalidSchema(detail) => write!(f, "driver sent an invalid settings schema: {detail}"),
            ClientError::NotConnected => write!(f, "not connected to the driver"),
        }
    }
}
impl ClientError {
    /// True when retrying the same operation later can succeed (the failure
    /// was transport-side). Driver rejections and schema errors are verdicts,
    /// not transport states.
    pub fn is_transport(&self) -> bool {
        matches!(
            self,
            ClientError::Offline(_) | ClientError::Timeout | ClientError::ConnectionLost(_)
        )
    }
}

/// hello_reply payload: driver identity plus the schema version the driver's
/// settings store implements (used to tag exported profiles).
#[derive(Debug, Clone, PartialEq)]
pub struct HelloInfo {
    pub driver_version: String,
    pub schema_version: u32,
    /// The driver recovered its persisted settings from a corrupt file; the
    /// UI should surface that once.
    pub recovered_from_corrupt_settings: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingKind {
    Bool,
    Int,
    Float,
    Enum,
}
impl SettingKind {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "bool" => Some(SettingKind::Bool),
            "int" => Some(SettingKind::Int),
            "float" => Some(SettingKind::Float),
            "enum" => Some(SettingKind::Enum),
            _ => None,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            SettingKind::Bool => "bool",
            SettingKind::Int => "int",
            SettingKind::Float => "float",
            SettingKind::Enum => "enum",
        }
    }
}

/// When a change becomes effective. Drives the UI badge; the driver owns the
/// truth, unknown strings from the wire are schema errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyMode {
    Hot,
    StreamRestart,
    SteamVRRestart,
}
impl ApplyMode {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "hot" => Some(ApplyMode::Hot),
            "stream_restart" => Some(ApplyMode::StreamRestart),
            "steamvr_restart" => Some(ApplyMode::SteamVRRestart),
            _ => None,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            ApplyMode::Hot => "hot",
            ApplyMode::StreamRestart => "stream_restart",
            ApplyMode::SteamVRRestart => "steamvr_restart",
        }
    }
}

/// One enum option as the driver described it. `supported=false` options are
/// disabled in the UI with `reason` shown verbatim; the client never sends
/// unsupported values.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingOption {
    pub value: String,
    pub supported: bool,
    pub reason: String,
}

/// One settings-schema entry (capabilities). Presentation-only fields (labels
/// and descriptions in both locales) ride along verbatim; the driver remains
/// the only authority for what exists and what it means.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingCap {
    pub id: String,
    pub label: String,
    pub label_pt_br: String,
    pub description: String,
    pub description_pt_br: String,
    pub kind: SettingKind,
    pub apply_mode: ApplyMode,
    pub read_only: bool,
    /// int settings: inclusive bounds and grid; float settings: same as f64.
    pub min: f64,
    pub max: f64,
    pub step: f64,
    /// Driver-recommended value (its default) in wire form.
    pub recommended: Json,
    pub options: Vec<SettingOption>,
    /// Some(setting_id, required_value) when this setting is gated on another.
    pub depends_on: Option<(String, Json)>,
}

/// Per-setting truth from get_state. `requested` is what a client asked for,
/// `effective` is what the driver actually applied, `pending` means the
/// requested value exists but is not effective yet.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingState {
    pub id: String,
    pub requested: Json,
    pub effective: Json,
    pub pending: bool,
}

/// Direct reply to a `set` (and preset/reset): authoritative values plus the
/// restart requirement. An apply failure is NOT an error reply — it is an ack
/// with `pending=true`, `effective` left at the old value.
#[derive(Debug, Clone, PartialEq)]
pub struct SetOutcome {
    pub id: String,
    pub requested: Json,
    pub effective: Json,
    pub pending: bool,
    /// "stream" or "steamvr" when the change needs that restart; "" when hot.
    pub restart: String,
    /// Driver's reason when an apply failed (acked with pending=true).
    pub detail: String,
    /// Correlation id of the request, used to discard stale events later.
    pub req: u64,
}

/// Unsolicited driver message. `Changed` fires after every committed change
/// (from any client, including this bridge's own `set`). `req` is present when
/// the driver attributes the change to a specific request, which lets the
/// supervisor discard stale events that arrive after a newer ack.
#[derive(Debug, Clone, PartialEq)]
pub enum Broadcast {
    Changed { id: String, requested: Json, effective: Json, pending: bool, req: Option<u64> },
    RestartRequired { level: String, id: String },
    State(Vec<SettingState>),
}

/// What kind of document a frame carries.
enum DocKind {
    HelloReply,
    Capabilities,
    State,
    Ack,
    Error,
    Profile,
    Changed,
    RestartRequired,
    Other,
}
fn classify(doc: &Json) -> DocKind {
    match doc.get("type").and_then(|v| v.as_str()) {
        Some("hello_reply") => DocKind::HelloReply,
        Some("capabilities") => DocKind::Capabilities,
        Some("state") => DocKind::State,
        Some("ack") => DocKind::Ack,
        Some("error") => DocKind::Error,
        Some("profile") => DocKind::Profile,
        Some("changed") => DocKind::Changed,
        Some("restart_required") => DocKind::RestartRequired,
        _ => DocKind::Other,
    }
}

// ---------- frame IO ----------

/// Builds one wire frame: u32 LE length header + payload.
pub fn encode_frame(payload: &str) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 4);
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(payload.as_bytes());
    frame
}

fn map_io_err(kind: ErrorKind, detail: String) -> ClientError {
    match kind {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => ClientError::Timeout,
        _ => ClientError::ConnectionLost(detail),
    }
}

// ---------- client ----------

/// A live, handshaken connection to the driver's control server. Not `Clone`:
/// one socket, owned by whoever drives it (the service thread in production,
/// tests directly).
#[derive(Debug)]
pub struct SettingsClient {
    stream: TcpStream,
    next_req: u64,
    hello: Option<HelloInfo>,
    /// Broadcasts captured while waiting on request replies; drained by the
    /// supervisor so events interleaved with requests are never lost.
    backlog: Vec<Broadcast>,
}
impl SettingsClient {
    /// Connects with an explicit timeout. TCP success alone is NOT a usable
    /// session — `hello` must still succeed.
    pub fn connect(addr: SocketAddr, timeout: Duration) -> Result<Self, ClientError> {
        let stream = TcpStream::connect_timeout(&addr, timeout)
            .map_err(|e| ClientError::Offline(format!("{addr}: {e}")))?;
        stream
            .set_nodelay(true)
            .map_err(|e| ClientError::Offline(format!("nodelay: {e}")))?;
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        Ok(Self { stream, next_req: 1, hello: None, backlog: Vec::new() })
    }

    /// Sends `hello` and validates the reply. Errors on a non-hello_reply
    /// answer, an `ok:false`/`unsupported_version` refusal, or a wrong
    /// protocol number — a connected-but-incompatible driver never passes.
    pub fn hello(&mut self, client_name: &str, client_version: &str, timeout: Duration) -> Result<HelloInfo, ClientError> {
        let doc = json!({
            "type": "hello",
            "protocol": PROTOCOL_VERSION,
            "client": client_name,
            "version": client_version,
        });
        self.send_doc(&doc)?;
        let deadline = Instant::now() + timeout;
        loop {
            let reply = self.read_doc_until(deadline)?;
            match classify(&reply) {
                DocKind::HelloReply => {
                    let info = self.finish_hello(reply)?;
                    self.mark_handshaken(info.clone());
                    return Ok(info);
                }
                DocKind::Error => return Err(error_from_reply(&reply)),
                // A well-behaved driver never sends anything before hello_reply;
                // tolerate junk instead of hanging.
                _ => continue,
            }
        }
    }

    fn finish_hello(&self, reply: Json) -> Result<HelloInfo, ClientError> {
        let ok = reply.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
        let wire_protocol = reply.get("protocol").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        if !ok || wire_protocol != PROTOCOL_VERSION {
            let hint = reply
                .get("detail")
                .and_then(|d| d.get("hint"))
                .and_then(|h| h.as_str())
                .unwrap_or("driver refused the handshake")
                .to_string();
            return Err(ClientError::Incompatible { driver_protocol: Some(wire_protocol), hint });
        }
        let info = HelloInfo {
            driver_version: reply
                .get("driver_version")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string(),
            schema_version: reply.get("schema_version").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
            recovered_from_corrupt_settings: reply
                .get("recovered_from_corrupt_settings")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        };
        Ok(info)
    }

    fn require_handshaken(&self) -> Result<(), ClientError> {
        if self.hello.is_some() {
            Ok(())
        } else {
            Err(ClientError::NotConnected)
        }
    }

    fn alloc_req(&mut self) -> u64 {
        let req = self.next_req;
        self.next_req += 1;
        req
    }

    fn send_doc(&mut self, doc: &Json) -> Result<(), ClientError> {
        let payload = doc.to_string();
        self.stream
            .write_all(&encode_frame(&payload))
            .map_err(|e| map_io_err(e.kind(), format!("send: {e}")))?;
        self.stream
            .flush()
            .map_err(|e| map_io_err(e.kind(), format!("flush: {e}")))?;
        Ok(())
    }

    /// Reads one frame honoring an absolute deadline; leftover time becomes
    /// the socket timeout so long wait chains never exceed the budget.
    fn read_doc_until(&mut self, deadline: Instant) -> Result<Json, ClientError> {
        let now = Instant::now();
        if now >= deadline {
            return Err(ClientError::Timeout);
        }
        let remaining = deadline - now;
        self.stream
            .set_read_timeout(Some(remaining))
            .map_err(|e| ClientError::ConnectionLost(format!("timeout config: {e}")))?;
        let mut header = [0u8; 4];
        self.stream
            .read_exact(&mut header)
            .map_err(|e| map_io_err(e.kind(), format!("read header: {e}")))?;
        let len = u32::from_le_bytes(header) as usize;
        if !(MIN_FRAME_BYTES..=MAX_FRAME_BYTES).contains(&len) {
            return Err(ClientError::Malformed(format!("frame length {len} outside [{MIN_FRAME_BYTES}, {MAX_FRAME_BYTES}]")));
        }
        let mut body = vec![0u8; len];
        self.stream
            .read_exact(&mut body)
            .map_err(|e| map_io_err(e.kind(), format!("read body: {e}")))?;
        let text = String::from_utf8(body).map_err(|e| ClientError::Malformed(format!("invalid utf-8: {e}")))?;
        serde_json::from_str(&text).map_err(|e| ClientError::Malformed(format!("invalid json: {e}")))
    }

    /// Waits for the direct reply matching `req`, buffering every
    /// non-matching document (broadcasts, late replies) into the backlog.
    /// Error replies for `req` become `DriverRejected`; errors without a
    /// matching req are treated as broadcast junk and skipped.
    fn wait_reply(&mut self, req: u64, accept: DocKind, deadline: Instant) -> Result<Json, ClientError> {
        loop {
            let doc = self.read_doc_until(deadline)?;
            let doc_req = doc.get("req").and_then(|v| v.as_u64()).unwrap_or(u64::MAX);
            if doc_req == req {
                let kind = classify(&doc);
                if matches!(kind, DocKind::Error) {
                    return Err(error_from_reply(&doc));
                }
                if std::mem::discriminant(&kind) == std::mem::discriminant(&accept) {
                    return Ok(doc);
                }
                // Right req, wrong shape: the driver misbehaved; do not
                // pretend it answered.
                return Err(ClientError::Malformed(format!(
                    "reply for req {req} was {:?} instead of the expected kind",
                    kind_marker(kind)
                )));
            }
            // Someone else's reply or a broadcast: buffer what the
            // supervisor can use, skip the rest.
            if let Some(b) = broadcast_from_doc(&doc) {
                self.backlog.push(b);
            }
        }
    }

    // ---------- request/reply API ----------

    /// Requests the settings schema. Unknown fields are ignored; a document
    /// missing required fields (or carrying unknown enum values) is a hard
    /// schema error — the bridge never guesses what a broken entry meant.
    pub fn capabilities(&mut self, timeout: Duration) -> Result<Vec<SettingCap>, ClientError> {
        self.require_handshaken()?;
        let doc = json!({"type": "get_capabilities", "req": self.alloc_req()});
        let req = doc.get("req").and_then(|v| v.as_u64()).unwrap_or(0);
        self.send_doc(&doc)?;
        let reply = self.wait_reply(req, DocKind::Capabilities, Instant::now() + timeout)?;
        let arr = reply
            .get("settings")
            .and_then(|v| v.as_array())
            .ok_or_else(|| ClientError::InvalidSchema("capabilities.settings missing or not an array".into()))?;
        let mut caps = Vec::with_capacity(arr.len());
        for (i, entry) in arr.iter().enumerate() {
            let cap = parse_cap(entry).map_err(|e| ClientError::InvalidSchema(format!("settings[{i}]: {e}")))?;
            caps.push(cap);
        }
        Ok(caps)
    }

    /// Requests the authoritative requested/effective/pending triple for
    /// every setting.
    pub fn state(&mut self, timeout: Duration) -> Result<Vec<SettingState>, ClientError> {
        self.require_handshaken()?;
        let doc = json!({"type": "get_state", "req": self.alloc_req()});
        let req = doc.get("req").and_then(|v| v.as_u64()).unwrap_or(0);
        self.send_doc(&doc)?;
        let reply = self.wait_reply(req, DocKind::State, Instant::now() + timeout)?;
        let arr = reply
            .get("settings")
            .and_then(|v| v.as_array())
            .ok_or_else(|| ClientError::InvalidSchema("state.settings missing or not an array".into()))?;
        let mut states = Vec::with_capacity(arr.len());
        for (i, entry) in arr.iter().enumerate() {
            let id = entry
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| ClientError::InvalidSchema(format!("state[{i}] has no string id")))?
                .to_string();
            let requested = entry.get("requested").cloned().unwrap_or(Json::Null);
            let effective = entry.get("effective").cloned().unwrap_or(Json::Null);
            let pending = entry.get("pending").and_then(|v| v.as_bool()).unwrap_or(false);
            states.push(SettingState { id, requested, effective, pending });
        }
        Ok(states)
    }

    /// Sends `set` and waits for the authoritative ack. Never applies an
    /// optimistic local update: whatever the ack says is the truth, and a
    /// rejection leaves the caller free to refresh state.
    pub fn set(&mut self, id: &str, value: &Json, timeout: Duration) -> Result<SetOutcome, ClientError> {
        self.require_handshaken()?;
        let req = self.alloc_req();
        let doc = json!({"type": "set", "req": req, "id": id, "value": value});
        self.send_doc(&doc)?;
        let reply = self.wait_reply(req, DocKind::Ack, Instant::now() + timeout)?;
        Ok(SetOutcome {
            id: reply.get("id").and_then(|v| v.as_str()).unwrap_or(id).to_string(),
            requested: reply.get("requested").cloned().unwrap_or_else(|| value.clone()),
            effective: reply.get("effective").cloned().unwrap_or(Json::Null),
            pending: reply.get("pending").and_then(|v| v.as_bool()).unwrap_or(false),
            restart: reply.get("restart").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            detail: reply.get("detail").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            req: reply.get("req").and_then(|v| v.as_u64()).unwrap_or(0),
        })
    }

    /// reset_defaults: driver reloads every default, applies what it can,
    /// and broadcasts the full state.
    pub fn reset_defaults(&mut self, timeout: Duration) -> Result<SetOutcome, ClientError> {
        self.require_handshaken()?;
        let req = self.alloc_req();
        let doc = json!({"type": "reset_defaults", "req": req});
        self.send_doc(&doc)?;
        let reply = self.wait_reply(req, DocKind::Ack, Instant::now() + timeout)?;
        Ok(SetOutcome {
            id: reply.get("id").and_then(|v| v.as_str()).unwrap_or("*reset").to_string(),
            requested: reply.get("requested").cloned().unwrap_or(Json::Null),
            effective: reply.get("effective").cloned().unwrap_or(Json::Null),
            pending: reply.get("pending").and_then(|v| v.as_bool()).unwrap_or(false),
            restart: reply.get("restart").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            detail: reply.get("detail").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            req: reply.get("req").and_then(|v| v.as_u64()).unwrap_or(0),
        })
    }

    /// Applies a driver-owned preset by name ("potato"/"balanced"/"quality").
    /// Unknown names come back as DriverRejected(out_of_range).
    pub fn set_preset(&mut self, name: &str, timeout: Duration) -> Result<SetOutcome, ClientError> {
        self.require_handshaken()?;
        let req = self.alloc_req();
        let doc = json!({"type": "set_preset", "req": req, "name": name});
        self.send_doc(&doc)?;
        let reply = self.wait_reply(req, DocKind::Ack, Instant::now() + timeout)?;
        Ok(SetOutcome {
            id: reply.get("id").and_then(|v| v.as_str()).unwrap_or("*preset").to_string(),
            requested: reply.get("requested").cloned().unwrap_or(Json::Null),
            effective: reply.get("effective").cloned().unwrap_or(Json::Null),
            pending: reply.get("pending").and_then(|v| v.as_bool()).unwrap_or(false),
            restart: reply.get("restart").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            detail: reply.get("detail").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            req: reply.get("req").and_then(|v| v.as_u64()).unwrap_or(0),
        })
    }

    /// Exports the driver's current portable profile document.
    pub fn export_profile(&mut self, timeout: Duration) -> Result<Json, ClientError> {
        self.require_handshaken()?;
        let req = self.alloc_req();
        let doc = json!({"type": "export_profile", "req": req});
        self.send_doc(&doc)?;
        let reply = self.wait_reply(req, DocKind::Profile, Instant::now() + timeout)?;
        Ok(reply.get("profile").cloned().unwrap_or(Json::Null))
    }

    /// Imports a profile document (as produced by `export_profile`). The
    /// driver validates versions and values; rejections surface as
    /// DriverRejected with the driver's own reason.
    pub fn import_profile(&mut self, profile: &Json, timeout: Duration) -> Result<SetOutcome, ClientError> {
        self.require_handshaken()?;
        let req = self.alloc_req();
        let doc = json!({"type": "import_profile", "req": req, "profile": profile});
        self.send_doc(&doc)?;
        let reply = self.wait_reply(req, DocKind::Ack, Instant::now() + timeout)?;
        Ok(SetOutcome {
            id: reply.get("id").and_then(|v| v.as_str()).unwrap_or("*import").to_string(),
            requested: reply.get("requested").cloned().unwrap_or(Json::Null),
            effective: reply.get("effective").cloned().unwrap_or(Json::Null),
            pending: reply.get("pending").and_then(|v| v.as_bool()).unwrap_or(false),
            restart: reply.get("restart").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            detail: reply.get("detail").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            req: reply.get("req").and_then(|v| v.as_u64()).unwrap_or(0),
        })
    }

    // ---------- broadcast API ----------

    /// Drains broadcasts captured while requests were in flight, then reads
    /// new frames for up to `wait` looking for more. Used by the supervisor
    /// between commands; malformed frames surface as Err so the supervisor
    /// drops the connection.
    pub fn poll_broadcasts(&mut self, wait: Duration) -> Result<Vec<Broadcast>, ClientError> {
        let deadline = Instant::now() + wait;
        let mut out = std::mem::take(&mut self.backlog);
        // A zero wait drains only the backlog (the socket stays untouched).
        if wait.is_zero() {
            return Ok(out);
        }
        loop {
            match self.read_doc_until(deadline) {
                Ok(doc) => {
                    if let Some(b) = broadcast_from_doc(&doc) {
                        out.push(b);
                    }
                }
                Err(ClientError::Timeout) => break,
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    /// Identity captured at handshake time; None before `hello` succeeds.
    pub fn hello_info(&self) -> Option<&HelloInfo> {
        self.hello.as_ref()
    }

    /// Sets the handshake marker after a successful `hello`.
    pub(crate) fn mark_handshaken(&mut self, info: HelloInfo) {
        self.hello = Some(info);
    }
}

fn kind_marker(kind: DocKind) -> &'static str {
    match kind {
        DocKind::HelloReply => "hello_reply",
        DocKind::Capabilities => "capabilities",
        DocKind::State => "state",
        DocKind::Ack => "ack",
        DocKind::Error => "error",
        DocKind::Profile => "profile",
        DocKind::Changed => "changed",
        DocKind::RestartRequired => "restart_required",
        DocKind::Other => "other",
    }
}

/// Converts an error reply document into ClientError::DriverRejected, with a
/// special case for the version-mismatch code so the UI can offer an update
/// hint instead of a generic failure.
fn error_from_reply(doc: &Json) -> ClientError {
    let code = doc.get("code").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
    let message = doc.get("message").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if code == "unsupported_version" {
        let detail = doc.get("detail");
        let hint = detail
            .and_then(|d| d.get("hint"))
            .and_then(|h| h.as_str())
            .unwrap_or(&message)
            .to_string();
        let driver_protocol = detail
            .and_then(|d| d.get("driver_protocol"))
            .and_then(|v| v.as_u64())
            .map(|v| v as u32);
        return ClientError::Incompatible { driver_protocol, hint };
    }
    ClientError::DriverRejected { code, message }
}

fn req_of(doc: &Json) -> Option<u64> {
    doc.get("req").and_then(|v| v.as_u64())
}

/// Converts an unsolicited document into a Broadcast when it is one. An ack
/// that arrives after its request timed out is folded as a late change rather
/// than dropped, so a driver-applied value still reaches the UI.
fn broadcast_from_doc(doc: &Json) -> Option<Broadcast> {
    let req = req_of(doc);
    match classify(doc) {
        DocKind::Changed | DocKind::Ack => Some(Broadcast::Changed {
            id: doc.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            requested: doc.get("requested").cloned().unwrap_or(Json::Null),
            effective: doc.get("effective").cloned().unwrap_or(Json::Null),
            pending: doc.get("pending").and_then(|v| v.as_bool()).unwrap_or(false),
            req,
        }),
        DocKind::RestartRequired => Some(Broadcast::RestartRequired {
            level: doc.get("level").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            id: doc.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        }),
        DocKind::State => {
            let arr = doc.get("settings")?.as_array()?;
            let mut states = Vec::with_capacity(arr.len());
            for entry in arr {
                let id = entry.get("id")?.as_str()?.to_string();
                states.push(SettingState {
                    id,
                    requested: entry.get("requested").cloned().unwrap_or(Json::Null),
                    effective: entry.get("effective").cloned().unwrap_or(Json::Null),
                    pending: entry.get("pending").and_then(|v| v.as_bool()).unwrap_or(false),
                });
            }
            Some(Broadcast::State(states))
        }
        _ => None,
    }
}

// ---------- schema parsing ----------

fn get_str(doc: &Json, key: &str) -> Option<String> {
    doc.get(key).and_then(|v| v.as_str()).map(|s| s.to_string())
}
fn get_bool_or(doc: &Json, key: &str, default: bool) -> bool {
    doc.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}
fn get_f64(doc: &Json, key: &str) -> Option<f64> {
    doc.get(key).and_then(|v| v.as_f64())
}

/// Parses one capabilities entry. Strict on required fields and enum values,
/// blind to unknown fields — that combination is what makes forward
/// compatibility safe (new metadata from newer drivers is ignored, not
/// misinterpreted).
fn parse_cap(entry: &Json) -> Result<SettingCap, String> {
    if !entry.is_object() {
        return Err("entry is not an object".into());
    }
    let id = get_str(entry, "id").ok_or("missing string id")?;
    let kind_str = get_str(entry, "type").ok_or("missing string type")?;
    let kind = SettingKind::parse(&kind_str).ok_or_else(|| format!("unknown setting type '{kind_str}'"))?;
    let apply_str = get_str(entry, "apply_mode").unwrap_or_else(|| "hot".into());
    let apply_mode = ApplyMode::parse(&apply_str).ok_or_else(|| format!("unknown apply_mode '{apply_str}'"))?;

    let mut min = 0.0;
    let mut max = 0.0;
    let mut step = 0.0;
    let mut recommended = Json::Null;
    let mut options = Vec::new();
    match kind {
        SettingKind::Int => {
            min = get_f64(entry, "min").ok_or("int setting missing min")?;
            max = get_f64(entry, "max").ok_or("int setting missing max")?;
            step = get_f64(entry, "step").ok_or("int setting missing step")?;
            recommended = entry
                .get("recommended")
                .and_then(|v| v.as_i64())
                .map(|v| json!(v))
                .ok_or("int setting missing integer recommended")?;
        }
        SettingKind::Float => {
            min = get_f64(entry, "min").ok_or("float setting missing min")?;
            max = get_f64(entry, "max").ok_or("float setting missing max")?;
            step = get_f64(entry, "step").ok_or("float setting missing step")?;
            recommended = entry
                .get("recommended")
                .and_then(|v| v.as_f64())
                .map(|v| json!(v))
                .ok_or("float setting missing numeric recommended")?;
        }
        SettingKind::Bool => {
            recommended = entry
                .get("recommended")
                .and_then(|v| v.as_bool())
                .map(|v| json!(v))
                .ok_or("bool setting missing bool recommended")?;
        }
        SettingKind::Enum => {
            recommended = get_str(entry, "recommended").map(|v| json!(v)).ok_or("enum setting missing string recommended")?;
            let opts = entry
                .get("options")
                .and_then(|v| v.as_array())
                .ok_or("enum setting missing options array")?;
            for opt in opts {
                let value = get_str(opt, "value").ok_or("option without string value")?;
                let supported = get_bool_or(opt, "supported", true);
                let reason = get_str(opt, "reason").unwrap_or_default();
                options.push(SettingOption { value, supported, reason });
            }
        }
    }

    let depends_on = match entry.get("depends_on") {
        Some(dep) => {
            let dep_id = get_str(dep, "id").ok_or("depends_on without string id")?;
            let equals = dep.get("equals").cloned().ok_or("depends_on without equals")?;
            Some((dep_id, equals))
        }
        None => None,
    };

    Ok(SettingCap {
        id,
        label: get_str(entry, "label").unwrap_or_default(),
        label_pt_br: get_str(entry, "label_pt_br").unwrap_or_default(),
        description: get_str(entry, "description").unwrap_or_default(),
        description_pt_br: get_str(entry, "description_pt_br").unwrap_or_default(),
        kind,
        apply_mode,
        read_only: get_bool_or(entry, "read_only", false),
        min,
        max,
        step,
        recommended,
        options,
        depends_on,
    })
}

// ---------- tests ----------
//
// The suite spins up real TCP listeners that speak (or deliberately break)
// the wire contract, then drives the actual SettingsClient over loopback —
// no serialization double, no stubs. Handlers are stateful where a scenario
// needs it (e.g. remembering the last req to echo).

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    // Generous enough that a loaded Windows CI runner still schedules the
    // fake-driver threads well inside the window. The one-shot-writer tests
    // below do not rely on this at all: they wait for the server's write
    // signal before starting any timed call.
    const SHORT: Duration = Duration::from_secs(2);

    fn loopback(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    /// A one-client scripted driver: reads frames until the client goes
    /// away, records every payload, and answers each with whatever the
    /// handler pushes into `replies`.
    struct FakeDriver {
        addr: SocketAddr,
        inbox: Arc<Mutex<Vec<String>>>,
    }
    impl FakeDriver {
        fn new<F>(handler: F) -> Self
        where
            F: FnMut(&Json, &mut Vec<String>) + Send + 'static,
        {
            let listener = TcpListener::bind("127.0.0.1:0").expect("test listener binds");
            let addr = listener.local_addr().unwrap();
            let inbox = Arc::new(Mutex::new(Vec::new()));
            let inbox_thread = inbox.clone();
            std::thread::spawn(move || {
                let Ok((stream, _)) = listener.accept() else { return };
                serve_one(stream, inbox_thread, handler);
            });
            Self { addr, inbox }
        }
        fn received(&self) -> Vec<String> {
            self.inbox.lock().unwrap().clone()
        }
    }

    fn serve_one<F: FnMut(&Json, &mut Vec<String>)>(stream: TcpStream, inbox: Arc<Mutex<Vec<String>>>, mut handler: F) {
        let mut reader = match stream.try_clone() {
            Ok(r) => r,
            Err(_) => return,
        };
        let mut writer = stream;
        let _ = writer.set_write_timeout(Some(Duration::from_secs(2)));
        loop {
            let mut header = [0u8; 4];
            if reader.read_exact(&mut header).is_err() {
                return;
            }
            let len = u32::from_le_bytes(header) as usize;
            if len < MIN_FRAME_BYTES || len > MAX_FRAME_BYTES {
                return;
            }
            let mut body = vec![0u8; len];
            if reader.read_exact(&mut body).is_err() {
                return;
            }
            let text = String::from_utf8_lossy(&body).to_string();
            inbox.lock().unwrap().push(text.clone());
            let doc: Json = serde_json::from_str(&text).unwrap_or(Json::Null);
            let mut replies = Vec::new();
            handler(&doc, &mut replies);
            for reply in replies {
                if writer.write_all(&encode_frame(&reply)).is_err() {
                    return;
                }
            }
        }
    }

    /// Standard driver script: valid hello_reply, then capabilities/state/ack
    /// answers with plausible payloads.
    fn hello_reply(req_protocol_mismatch: bool) -> String {
        if req_protocol_mismatch {
            json!({
                "type": "error",
                "code": "unsupported_version",
                "message": "driver speaks protocol 9",
                "detail": {"driver_protocol": 9, "client_protocol": PROTOCOL_VERSION, "hint": "update the bridge"},
            })
            .to_string()
        } else {
            json!({
                "type": "hello_reply",
                "protocol": PROTOCOL_VERSION,
                "ok": true,
                "driver_version": "4242",
                "schema_version": 1,
                "recovered_from_corrupt_settings": true,
            })
            .to_string()
        }
    }

    fn ok_hello_driver() -> FakeDriver {
        FakeDriver::new(move |_doc, replies| {
            if replies.is_empty() {
                replies.push(hello_reply(false));
            }
        })
    }

    fn connect_and_hello(driver: &FakeDriver) -> SettingsClient {
        let mut client = SettingsClient::connect(driver.addr, SHORT).expect("connect succeeds");
        client.hello("test", "0", SHORT).expect("hello succeeds");
        client
    }

    fn sample_setting_json(id: &str) -> Json {
        json!({
            "id": id,
            "label": "Stream width",
            "label_pt_br": "Largura do stream",
            "description": "Horizontal pixels",
            "description_pt_br": "Pixels horizontais",
            "type": "int",
            "apply_mode": "stream_restart",
            "read_only": false,
            "min": 320,
            "max": 4096,
            "step": 16,
            "recommended": 1920,
        })
    }

    fn with_capabilities_reply(reply: Json) -> impl FnMut(&Json, &mut Vec<String>) {
        let mut sent_caps = false;
        move |doc, replies| {
            match doc.get("type").and_then(|v| v.as_str()) {
                Some("hello") => replies.push(hello_reply(false)),
                Some("get_capabilities") if !sent_caps => {
                    sent_caps = true;
                    // Echo the request id: replies must correlate with `req`
                    // or the client's wait loop never matches them.
                    let req = doc.get("req").and_then(|v| v.as_u64()).unwrap_or(0);
                    let mut doc2 = reply.clone();
                    if let Some(obj) = doc2.as_object_mut() {
                        obj.insert("req".into(), json!(req));
                    }
                    replies.push(doc2.to_string());
                }
                _ => {}
            }
        }
    }

    // ----- handshake -----

    #[test]
    fn handshake_success_returns_driver_identity_and_corruption_flag() {
        let driver = ok_hello_driver();
        let mut client = SettingsClient::connect(driver.addr, SHORT).expect("connect");
        let info = client.hello("bridge", "v", SHORT).expect("hello");
        assert_eq!(info.driver_version, "4242");
        assert_eq!(info.schema_version, 1);
        assert!(info.recovered_from_corrupt_settings);
        assert!(client.hello_info().is_some());
        let sent = driver.received();
        assert_eq!(sent.len(), 1, "exactly one hello frame on the wire");
        let hello: Json = serde_json::from_str(&sent[0]).unwrap();
        assert_eq!(hello.get("protocol").and_then(|v| v.as_u64()), Some(PROTOCOL_VERSION as u64));
        assert_eq!(hello.get("client").and_then(|v| v.as_str()), Some("bridge"));
    }

    #[test]
    fn version_mismatch_from_the_driver_is_reported_as_incompatible_with_hint() {
        let driver = FakeDriver::new(|_doc, replies| replies.push(hello_reply(true)));
        let mut client = SettingsClient::connect(driver.addr, SHORT).expect("connect");
        let err = client.hello("bridge", "v", SHORT).expect_err("mismatch must fail");
        match err {
            ClientError::Incompatible { driver_protocol, hint } => {
                assert_eq!(driver_protocol, Some(9));
                assert!(hint.contains("update the bridge"), "hint: {hint}");
            }
            other => panic!("expected Incompatible, got {other:?}"),
        }
    }

    #[test]
    fn ok_false_hello_reply_is_incompatible() {
        let driver = FakeDriver::new(|_doc, replies| {
            replies.push(json!({"type": "hello_reply", "protocol": 2, "ok": false}).to_string());
        });
        let mut client = SettingsClient::connect(driver.addr, SHORT).expect("connect");
        let err = client.hello("bridge", "v", SHORT).expect_err("ok:false must fail");
        assert!(matches!(err, ClientError::Incompatible { .. }), "got {err:?}");
    }

    #[test]
    fn wrong_protocol_number_in_hello_reply_is_incompatible() {
        // A driver that claims ok but speaks another version is not usable.
        let driver = FakeDriver::new(|_doc, replies| {
            replies.push(json!({"type": "hello_reply", "protocol": 1, "ok": true, "driver_version": "1"}).to_string());
        });
        let mut client = SettingsClient::connect(driver.addr, SHORT).expect("connect");
        let err = client.hello("bridge", "v", SHORT).expect_err("protocol 1 must fail");
        assert!(matches!(err, ClientError::Incompatible { driver_protocol: Some(1), .. }));
    }

    #[test]
    fn silent_driver_times_out_the_handshake() {
        // Accepts and then says nothing: the handshake must give up, not hang.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                std::thread::sleep(Duration::from_secs(5));
                drop(stream);
            }
        });
        let mut client = SettingsClient::connect(addr, SHORT).expect("tcp connect works");
        let err = client.hello("bridge", "v", Duration::from_millis(400)).expect_err("must time out");
        assert_eq!(err, ClientError::Timeout);
    }

    #[test]
    fn connect_to_a_closed_port_is_offline() {
        // Bind then drop: the port is closed again, so connect is refused.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let err = SettingsClient::connect(addr, SHORT).expect_err("must report offline");
        assert!(matches!(err, ClientError::Offline(_)), "got {err:?}");
    }

    #[test]
    fn malformed_handshake_reply_is_malformed_not_a_crash() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                let mut writer = stream;
                let _ = writer.write_all(&encode_frame("this is not json"));
                let _ = tx.send(());
                // Keep the socket open and drain the client's requests. On
                // Windows, closing with unread inbound data sends RST and
                // DISCARDS the queued reply bytes, which the client would
                // see as ConnectionLost instead of the malformed frame.
                let mut sink = [0u8; 4096];
                loop {
                    match writer.read(&mut sink) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
            }
        });
        let mut client = SettingsClient::connect(addr, SHORT).expect("connect");
        // The frame must already sit in the client's receive buffer before
        // hello starts its clock: a slow runner could otherwise starve the
        // writer thread past the deadline and turn Malformed into Timeout.
        rx.recv_timeout(Duration::from_secs(10)).expect("server wrote the frame");
        let err = client.hello("bridge", "v", SHORT).expect_err("must be malformed");
        assert!(matches!(err, ClientError::Malformed(_)), "got {err:?}");
    }

    #[test]
    fn oversize_length_prefix_from_the_driver_is_malformed_without_allocating() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                let mut writer = stream;
                // Header claims 64 MiB; a buggy client would try to allocate it.
                let mut frame = (64u32 * 1024 * 1024).to_le_bytes().to_vec();
                frame.extend_from_slice(b"x");
                let _ = writer.write_all(&frame);
                let _ = tx.send(());
                // Same RST hazard as above: stay open and drain.
                let mut sink = [0u8; 4096];
                loop {
                    match writer.read(&mut sink) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
            }
        });
        let mut client = SettingsClient::connect(addr, SHORT).expect("connect");
        rx.recv_timeout(Duration::from_secs(10)).expect("server wrote the oversize frame");
        let err = client.hello("bridge", "v", SHORT).expect_err("must be malformed");
        assert!(matches!(err, ClientError::Malformed(ref d) if d.contains("outside")), "got {err:?}");
    }

    #[test]
    fn driver_closing_mid_handshake_is_connection_lost() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                drop(stream); // close immediately
                let _ = tx.send(());
            }
        });
        let mut client = SettingsClient::connect(addr, SHORT).expect("connect");
        rx.recv_timeout(Duration::from_secs(10)).expect("server closed the connection");
        let err = client.hello("bridge", "v", SHORT).expect_err("must lose connection");
        assert!(matches!(err, ClientError::ConnectionLost(_)), "got {err:?}");
    }

    // ----- capabilities -----

    #[test]
    fn capabilities_parse_every_metadata_field_the_driver_sends() {
        let reply = json!({
            "type": "capabilities",
            "schema_version": 1,
            "settings": [
                {
                    "id": "stream.width",
                    "label": "Width", "label_pt_br": "Largura",
                    "description": "d", "description_pt_br": "d",
                    "type": "int", "apply_mode": "stream_restart",
                    "min": 320, "max": 4096, "step": 16, "recommended": 1920,
                },
                {
                    "id": "encoder.name",
                    "label": "Encoder", "label_pt_br": "Codificador",
                    "description": "", "description_pt_br": "",
                    "type": "enum", "apply_mode": "hot", "recommended": "auto",
                    "options": [
                        {"value": "auto", "supported": true},
                        {"value": "h264_nvenc", "supported": false, "reason": "no NVIDIA driver"},
                        {"value": "libx264", "supported": true, "reason": ""},
                    ],
                },
                {
                    "id": "stream.adaptive_bitrate",
                    "label": "Adaptive", "label_pt_br": "Adaptativo",
                    "description": "", "description_pt_br": "",
                    "type": "bool", "apply_mode": "hot", "recommended": true,
                    "depends_on": {"id": "stream.enabled", "equals": true},
                },
                {
                    "id": "decoder.cap_width",
                    "label": "Cap W", "label_pt_br": "Limite L",
                    "description": "", "description_pt_br": "",
                    "type": "float", "apply_mode": "hot",
                    "min": 0.0, "max": 8192.0, "step": 1.0, "recommended": 1920.0,
                    "read_only": true,
                },
            ],
        });
        let driver = FakeDriver::new(with_capabilities_reply(reply));
        let mut client = SettingsClient::connect(driver.addr, SHORT).expect("connect");
        client.hello("t", "v", SHORT).expect("hello");
        let caps = client.capabilities(SHORT).expect("capabilities parse");
        assert_eq!(caps.len(), 4);

        let width = &caps[0];
        assert_eq!(width.id, "stream.width");
        assert_eq!(width.kind, SettingKind::Int);
        assert_eq!(width.apply_mode, ApplyMode::StreamRestart);
        assert!((width.min - 320.0).abs() < 1e-9);
        assert!((width.max - 4096.0).abs() < 1e-9);
        assert!((width.step - 16.0).abs() < 1e-9);
        assert_eq!(width.recommended, json!(1920));

        let encoder = &caps[1];
        assert_eq!(encoder.kind, SettingKind::Enum);
        assert_eq!(encoder.options.len(), 3);
        assert!(encoder.options[0].supported);
        assert!(!encoder.options[1].supported);
        assert_eq!(encoder.options[1].reason, "no NVIDIA driver");
        assert_eq!(encoder.recommended, json!("auto"));

        let adaptive = &caps[2];
        assert_eq!(adaptive.kind, SettingKind::Bool);
        assert_eq!(adaptive.depends_on, Some(("stream.enabled".into(), json!(true))));

        let cap_w = &caps[3];
        assert_eq!(cap_w.kind, SettingKind::Float);
        assert!(cap_w.read_only);
        assert_eq!(cap_w.recommended, json!(1920.0));
    }

    #[test]
    fn capabilities_ignore_unknown_fields_but_reject_missing_required_ones() {
        let reply = json!({
            "type": "capabilities",
            "settings": [
                { "id": "future.thing", "type": "bool", "recommended": false,
                  "future_field": {"nested": [1, 2, 3]}, "another": null },
                { "type": "bool", "recommended": false },
                { "id": "no.type", "recommended": false },
                { "id": "bad.type", "type": "quantum", "recommended": false },
                { "id": "bad.apply", "type": "bool", "recommended": true, "apply_mode": "teleport" },
            ],
        });
        let driver = FakeDriver::new(with_capabilities_reply(reply));
        let mut client = SettingsClient::connect(driver.addr, SHORT).expect("connect");
        client.hello("t", "v", SHORT).expect("hello");
        let err = client.capabilities(SHORT).expect_err("mixed validity must fail");
        match err {
            ClientError::InvalidSchema(detail) => {
                assert!(detail.contains("settings[1]"), "detail: {detail}");
            }
            other => panic!("expected InvalidSchema, got {other:?}"),
        }
    }

    #[test]
    fn pt_br_labels_survive_the_round_trip() {
        let reply = json!({
            "type": "capabilities",
            "settings": [sample_setting_json("stream.width")],
        });
        let driver = FakeDriver::new(with_capabilities_reply(reply));
        let mut client = SettingsClient::connect(driver.addr, SHORT).expect("connect");
        client.hello("t", "v", SHORT).expect("hello");
        let caps = client.capabilities(SHORT).expect("capabilities");
        assert_eq!(caps[0].label, "Stream width");
        assert_eq!(caps[0].label_pt_br, "Largura do stream");
        assert_eq!(caps[0].description_pt_br, "Pixels horizontais");
    }

    // ----- state -----

    #[test]
    fn state_parses_requested_effective_and_pending() {
        let driver = FakeDriver::new(|doc, replies| match doc.get("type").and_then(|v| v.as_str()) {
            Some("hello") => replies.push(hello_reply(false)),
            Some("get_state") => {
                // Echo the request id: replies correlate via `req`.
                let req = doc.get("req").and_then(|v| v.as_u64()).unwrap_or(0);
                let mut st = json!({
                    "type": "state",
                    "settings": [
                        {"id": "stream.width", "requested": 2560, "effective": 2560, "pending": false},
                        {"id": "render.width_per_eye", "requested": 1280, "effective": 960, "pending": true},
                    ],
                });
                st["req"] = json!(req);
                replies.push(st.to_string());
            }
            _ => {}
        });
        let mut client = connect_and_hello(&driver);
        let states = client.state(SHORT).expect("state");
        assert_eq!(states.len(), 2);
        assert_eq!(states[0].id, "stream.width");
        assert_eq!(states[0].requested, json!(2560));
        assert_eq!(states[0].effective, json!(2560));
        assert!(!states[0].pending);
        assert_eq!(states[1].id, "render.width_per_eye");
        assert_eq!(states[1].effective, json!(960));
        assert!(states[1].pending, "restart-pending setting reports pending");
    }

    // ----- set / correlation / acks -----

    fn ack_script() -> impl FnMut(&Json, &mut Vec<String>) {
        let mut last_req: u64 = 0;
        move |doc, replies| match doc.get("type").and_then(|v| v.as_str()) {
            Some("hello") => replies.push(hello_reply(false)),
            Some("set") => {
                last_req = doc.get("req").and_then(|v| v.as_u64()).unwrap_or(0);
                replies.push(
                    json!({
                        "type": "ack",
                        "req": last_req,
                        "id": doc.get("id"),
                        "requested": doc.get("value"),
                        "effective": doc.get("value"),
                        "pending": false,
                        "restart": "stream",
                    })
                    .to_string(),
                );
            }
            _ => {}
        }
    }

    #[test]
    fn set_gets_an_ack_that_echoes_the_correlation_and_authoritative_values() {
        let driver = FakeDriver::new(ack_script());
        let mut client = connect_and_hello(&driver);
        let out = client.set("stream.width", &json!(2560), SHORT).expect("set acks");
        assert_eq!(out.id, "stream.width");
        assert_eq!(out.requested, json!(2560));
        assert_eq!(out.effective, json!(2560));
        assert!(!out.pending);
        assert_eq!(out.restart, "stream");
        // Wire check: the request carried id+value and a req number.
        let sent: Json = serde_json::from_str(&driver.received()[1]).unwrap();
        assert_eq!(sent.get("id").and_then(|v| v.as_str()), Some("stream.width"));
        assert_eq!(sent.get("value").and_then(|v| v.as_u64()), Some(2560));
        assert!(sent.get("req").and_then(|v| v.as_u64()).is_some());
    }

    #[test]
    fn req_numbers_advance_so_two_requests_never_collide() {
        let driver = FakeDriver::new(ack_script());
        let mut client = connect_and_hello(&driver);
        client.set("stream.width", &json!(1), SHORT).expect("first set");
        client.set("stream.width", &json!(2), SHORT).expect("second set");
        let first: Json = serde_json::from_str(&driver.received()[1]).unwrap();
        let second: Json = serde_json::from_str(&driver.received()[2]).unwrap();
        let r1 = first.get("req").and_then(|v| v.as_u64()).unwrap();
        let r2 = second.get("req").and_then(|v| v.as_u64()).unwrap();
        assert_ne!(r1, r2, "correlation numbers must differ per request");
    }

    #[test]
    fn broadcasts_interleaved_before_the_ack_do_not_block_or_confuse_set() {
        // The driver emits another client's changed broadcast first, then our
        // ack: set must skip the broadcast, still match its own ack, and keep
        // the broadcast in the backlog for the supervisor.
        let driver = FakeDriver::new(|doc, replies| match doc.get("type").and_then(|v| v.as_str()) {
            Some("hello") => replies.push(hello_reply(false)),
            Some("set") => {
                let req = doc.get("req").and_then(|v| v.as_u64()).unwrap_or(0);
                replies.push(
                    json!({"type": "changed", "id": "stream.fps", "requested": 90, "effective": 90, "pending": false})
                        .to_string(),
                );
                replies.push(
                    json!({
                        "type": "ack", "req": req, "id": "stream.width",
                        "requested": 2560, "effective": 2560, "pending": false, "restart": "",
                    })
                    .to_string(),
                );
            }
            _ => {}
        });
        let mut client = connect_and_hello(&driver);
        let out = client.set("stream.width", &json!(2560), SHORT).expect("set acks after broadcast");
        assert_eq!(out.effective, json!(2560));
        let backlog = client.take_backlog_for_test();
        assert_eq!(backlog.len(), 1, "the interleaved broadcast is preserved");
        assert_eq!(
            backlog[0],
            Broadcast::Changed { id: "stream.fps".into(), requested: json!(90), effective: json!(90), pending: false, req: None }
        );
    }

    #[test]
    fn rejected_set_surfaces_the_driver_error_code() {
        let driver = FakeDriver::new(|doc, replies| match doc.get("type").and_then(|v| v.as_str()) {
            Some("hello") => replies.push(hello_reply(false)),
            Some("set") => {
                let req = doc.get("req").and_then(|v| v.as_u64()).unwrap_or(0);
                replies.push(
                    json!({"type": "error", "req": req, "code": "out_of_range", "message": "value out of range 320..4096"})
                        .to_string(),
                );
            }
            _ => {}
        });
        let mut client = connect_and_hello(&driver);
        let err = client.set("stream.width", &json!(100), SHORT).expect_err("must be rejected");
        match err {
            ClientError::DriverRejected { code, message } => {
                assert_eq!(code, "out_of_range");
                assert!(message.contains("320"));
            }
            other => panic!("expected DriverRejected, got {other:?}"),
        }
    }

    #[test]
    fn failed_apply_is_an_ack_with_pending_and_the_old_effective_value() {
        let driver = FakeDriver::new(|doc, replies| match doc.get("type").and_then(|v| v.as_str()) {
            Some("hello") => replies.push(hello_reply(false)),
            Some("set") => {
                let req = doc.get("req").and_then(|v| v.as_u64()).unwrap_or(0);
                replies.push(
                    json!({
                        "type": "ack", "req": req, "id": "stream.width",
                        "requested": 1280, "effective": 2560, "pending": true, "restart": "stream",
                    })
                    .to_string(),
                );
            }
            _ => {}
        });
        let mut client = connect_and_hello(&driver);
        let out = client.set("stream.width", &json!(1280), SHORT).expect("failed apply still acks");
        assert!(out.pending, "unapplied change must be marked pending");
        assert_eq!(out.effective, json!(2560), "effective stays at the old value");
        assert_ne!(out.effective, out.requested);
        assert_eq!(out.restart, "stream");
    }

    #[test]
    fn silent_driver_makes_set_time_out_without_locking_the_caller() {
        let driver = FakeDriver::new(|doc, replies| {
            if doc.get("type").and_then(|v| v.as_str()) == Some("hello") {
                replies.push(hello_reply(false));
            }
            // sets are deliberately never answered
        });
        let mut client = connect_and_hello(&driver);
        let err = client.set("stream.width", &json!(1), Duration::from_millis(300)).expect_err("must time out");
        assert_eq!(err, ClientError::Timeout);
    }

    #[test]
    fn driver_dropping_mid_request_reports_connection_lost() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else { return };
            let mut reader = match stream.try_clone() {
                Ok(r) => r,
                Err(_) => return,
            };
            let mut writer = stream;
            // Answer hello, read the next frame (the set), then vanish.
            let mut header = [0u8; 4];
            if reader.read_exact(&mut header).is_err() {
                return;
            }
            let len = u32::from_le_bytes(header) as usize;
            let mut body = vec![0u8; len];
            if reader.read_exact(&mut body).is_err() {
                return;
            }
            let _ = writer.write_all(&encode_frame(&hello_reply(false)));
            let _ = reader.read_exact(&mut header);
            drop(writer);
            drop(reader);
        });
        let mut client = SettingsClient::connect(addr, SHORT).expect("connect");
        client.hello("t", "v", SHORT).expect("hello");
        let err = client.set("stream.width", &json!(2560), SHORT).expect_err("must lose connection");
        assert!(matches!(err, ClientError::ConnectionLost(_)), "got {err:?}");
    }

    // ----- presets / profiles / reset -----

    #[test]
    fn preset_ack_and_unknown_preset_rejection() {
        let driver = FakeDriver::new(|doc, replies| match doc.get("type").and_then(|v| v.as_str()) {
            Some("hello") => replies.push(hello_reply(false)),
            Some("set_preset") => {
                let req = doc.get("req").and_then(|v| v.as_u64()).unwrap_or(0);
                let name = doc.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if name == "potato" {
                    replies.push(json!({"type": "ack", "req": req, "id": "*preset:potato", "pending": false, "restart": ""}).to_string());
                } else {
                    replies.push(json!({"type": "error", "req": req, "code": "out_of_range", "message": "unknown preset"}).to_string());
                }
            }
            _ => {}
        });
        let mut client = connect_and_hello(&driver);
        let out = client.set_preset("potato", SHORT).expect("potato applies");
        assert_eq!(out.id, "*preset:potato");
        let err = client.set_preset("nope", SHORT).expect_err("unknown preset must reject");
        assert!(matches!(err, ClientError::DriverRejected { ref code, .. } if code == "out_of_range"));
    }

    #[test]
    fn reset_defaults_acks_with_restart_information() {
        let driver = FakeDriver::new(|doc, replies| match doc.get("type").and_then(|v| v.as_str()) {
            Some("hello") => replies.push(hello_reply(false)),
            Some("reset_defaults") => {
                let req = doc.get("req").and_then(|v| v.as_u64()).unwrap_or(0);
                replies.push(json!({"type": "ack", "req": req, "id": "*reset", "pending": true, "restart": "steamvr"}).to_string());
            }
            _ => {}
        });
        let mut client = connect_and_hello(&driver);
        let out = client.reset_defaults(SHORT).expect("reset acks");
        assert_eq!(out.id, "*reset");
        assert!(out.pending);
        assert_eq!(out.restart, "steamvr");
    }

    #[test]
    fn profile_export_hands_back_the_document_and_import_round_trips() {
        let profile = json!({"schema_version": 1, "settings": {"stream.width": 1920}});
        let profile_for_assert = profile.clone();
        let driver = FakeDriver::new(move |doc, replies| match doc.get("type").and_then(|v| v.as_str()) {
            Some("hello") => replies.push(hello_reply(false)),
            Some("export_profile") => {
                let req = doc.get("req").and_then(|v| v.as_u64()).unwrap_or(0);
                replies.push(json!({"type": "profile", "req": req, "profile": profile}).to_string());
            }
            Some("import_profile") => {
                let req = doc.get("req").and_then(|v| v.as_u64()).unwrap_or(0);
                let ok = doc.get("profile").and_then(|p| p.get("schema_version")).and_then(|v| v.as_u64()) == Some(1);
                if ok {
                    replies.push(json!({"type": "ack", "req": req, "id": "*import", "pending": false, "restart": ""}).to_string());
                } else {
                    replies.push(json!({"type": "error", "req": req, "code": "unsupported_value", "message": "profile schema too new"}).to_string());
                }
            }
            _ => {}
        });
        let mut client = connect_and_hello(&driver);
        let exported = client.export_profile(SHORT).expect("export");
        assert_eq!(exported, profile_for_assert);
        client.import_profile(&exported, SHORT).expect("import accepts its own export");
        let newer = json!({"schema_version": 42});
        let err = client.import_profile(&newer, SHORT).expect_err("newer schema must reject");
        assert!(matches!(err, ClientError::DriverRejected { ref code, .. } if code == "unsupported_value"));
    }

    // ----- broadcasts -----

    #[test]
    fn poll_broadcasts_collects_changed_restart_required_and_full_state() {
        let driver = FakeDriver::new(|_doc, replies| {
            if replies.is_empty() {
                replies.push(hello_reply(false));
                replies.push(json!({"type": "changed", "id": "stream.enabled", "requested": false, "effective": false, "pending": false}).to_string());
                replies.push(json!({"type": "restart_required", "level": "steamvr", "id": "render.width_per_eye"}).to_string());
                replies.push(json!({"type": "state", "settings": [{"id": "stream.enabled", "requested": false, "effective": false, "pending": false}]}).to_string());
            }
        });
        let mut client = connect_and_hello(&driver);
        let events = client.poll_broadcasts(SHORT).expect("poll works");
        assert!(events.len() >= 3, "got {events:?}");
        assert!(events.iter().any(|b| matches!(b, Broadcast::Changed { ref id, .. } if id == "stream.enabled")));
        assert!(events.iter().any(|b| matches!(b, Broadcast::RestartRequired { ref level, ref id } if level == "steamvr" && id == "render.width_per_eye")));
        assert!(events.iter().any(|b| matches!(b, Broadcast::State(_))));
    }

    #[test]
    fn late_ack_is_kept_as_a_change_and_carries_its_request_id() {
        // A reply that arrives after its request timed out must still reach
        // the supervisor: it is the driver's authoritative applied value.
        let driver = FakeDriver::new(|doc, replies| {
            match doc.get("type").and_then(|v| v.as_str()) {
                Some("hello") => replies.push(hello_reply(false)),
                Some("set") => replies.push(
                    json!({"type": "ack", "req": 999, "id": "stream.width",
                           "requested": 2560, "effective": 2560, "pending": false, "restart": ""})
                        .to_string(),
                ),
                _ => {}
            }
        });
        let mut client = connect_and_hello(&driver);
        assert!(client.set("stream.width", &json!(2560), SHORT).is_err(), "mismatched req cannot answer the set");
        let events = client.poll_broadcasts(Duration::ZERO).expect("drain buffered frames");
        assert!(
            events.iter().any(|b| matches!(b, Broadcast::Changed { id, pending, req: Some(999), .. }
                                            if id == "stream.width" && !*pending)),
            "late ack was dropped: {events:?}"
        );
    }

    #[test]
    fn unknown_and_malformed_frames_are_reported_not_swallowed() {
        // Unknown types are ignored inside poll (forward compatibility), but
        // a frame that violates the wire contract is a hard error the
        // supervisor must treat as a lost connection.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else { return };
            let mut reader = stream.try_clone().unwrap();
            let mut writer = stream;
            // valid hello_reply
            let _ = writer.write_all(&encode_frame(&hello_reply(false)));
            // unknown message type in a valid frame
            let _ = writer.write_all(&encode_frame("{\"type\":\"future_thing\"}"));
            // then a broken frame: invalid JSON
            let _ = writer.write_all(&encode_frame("{not json"));
            let _ = tx.send(());
            // Same RST hazard: drain the client's requests until it hangs up.
            let mut sink = [0u8; 4096];
            loop {
                match reader.read(&mut sink) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        });
        let mut client = SettingsClient::connect(addr, SHORT).expect("connect");
        rx.recv_timeout(Duration::from_secs(10)).expect("server wrote the frames");
        client.hello("t", "v", SHORT).expect("hello");
        let err = client.poll_broadcasts(SHORT).expect_err("broken frame must surface");
        assert!(matches!(err, ClientError::Malformed(_)), "got {err:?}");
    }

    // ----- plumbing -----

    #[test]
    fn encode_frame_matches_the_driver_framing() {
        let frame = encode_frame("{}");
        assert_eq!(&frame[..4], &2u32.to_le_bytes());
        assert_eq!(&frame[4..], b"{}");
    }

    #[test]
    fn transport_errors_report_as_transport_so_callers_can_retry() {
        assert!(ClientError::Offline("x".into()).is_transport());
        assert!(ClientError::Timeout.is_transport());
        assert!(ClientError::ConnectionLost("x".into()).is_transport());
        assert!(!ClientError::DriverRejected { code: "read_only".into(), message: "".into() }.is_transport());
        assert!(!ClientError::InvalidSchema("x".into()).is_transport());
        assert!(!ClientError::NotConnected.is_transport());
    }

    #[test]
    fn client_error_messages_are_user_facing() {
        let e = ClientError::Incompatible { driver_protocol: Some(9), hint: "update".into() };
        let text = format!("{e}");
        assert!(text.contains('9') && text.contains('2'), "{text}");
        let e = ClientError::DriverRejected { code: "dependency_violation".into(), message: "needs stream.enabled".into() };
        assert!(format!("{e}").contains("dependency_violation"));
    }

    impl SettingsClient {
        /// Test accessor: drains the broadcast backlog (same storage the
        /// production supervisor drains through poll_broadcasts).
        fn take_backlog_for_test(&mut self) -> Vec<Broadcast> {
            std::mem::take(&mut self.backlog)
        }
    }
}

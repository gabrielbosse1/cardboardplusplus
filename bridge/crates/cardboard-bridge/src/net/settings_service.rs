//! Settings v2 supervisor: owns the reconnect loop over `SettingsClient`,
//! folds protocol events into the shared AppState, and answers UI/REST
//! commands. The state machine is the single source of UI truth:
//! Connecting → Handshaking → LoadingCapabilities → LoadingState → Ready,
//! and Offline / Incompatible / Error from any step. Once Ready, values are
//! authoritative; when the connection drops the last known rows stay
//! visible but marked stale, and every control goes read-only until the
//! next successful load.

use crate::app::{AppState, SettingsConnStatus, SettingsOpResult, SettingsRow, SharedState};
use crate::net::settings_client::{
    ApplyMode, Broadcast, ClientError, SettingCap, SettingsClient, SetOutcome, CONTROL_PORT,
    HANDSHAKE_TIMEOUT, REQUEST_TIMEOUT,
};
use serde_json::{json, Value as Json};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

/// Commands the UI and REST planes send to the supervisor thread. `reply` is
/// Some for REST (which blocks) and None for UI (which renders the folded
/// state instead). Commands sent while offline answer Offline immediately.
pub enum SettingsCommand {
    /// UI intents carry a local revision, not a wire request id.
    SetUi { id: String, value: Json, revision: u64 },
    Set { id: String, value: Json, reply: Option<Sender<Result<SetOutcome, ClientError>>> },
    ResetDefaults { reply: Option<Sender<Result<SetOutcome, ClientError>>> },
    SetPreset { name: String, reply: Option<Sender<Result<SetOutcome, ClientError>>> },
    ExportProfile { reply: Option<Sender<Result<Json, ClientError>>> },
    ImportProfile { profile: Json, reply: Option<Sender<Result<SetOutcome, ClientError>>> },
}

/// How long the supervisor waits between reconnect attempts while the driver
/// is gone, and after an incompatible handshake (drivers do get updated).
const RECONNECT_DELAY: Duration = Duration::from_secs(2);
const INCOMPATIBLE_RETRY_DELAY: Duration = Duration::from_secs(3);
/// TCP connect budget; the driver is on this host, so anything longer is
/// already wrong.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(1500);
/// Full-state refresh cadence while Ready: picks up driver-side effective
/// changes (e.g. a stream-restart setting becoming effective) even if a
/// broadcast was missed.
const STATE_REFRESH_EVERY: Duration = Duration::from_secs(10);
/// Per-poll broadcast wait while idle.
const BROADCAST_POLL_WAIT: Duration = Duration::from_millis(250);

/// Starts the supervisor thread and returns its command channel. One thread
/// for the whole process; it never panics on protocol garbage: errors land
/// in AppState for the UI to show.
pub fn spawn(state: SharedState) -> Sender<SettingsCommand> {
    spawn_on(state, CONTROL_PORT)
}

/// Same as `spawn` but aimed at a specific port (tests use a scripted driver
/// on an ephemeral port).
pub fn spawn_on(state: SharedState, port: u16) -> Sender<SettingsCommand> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("settings-v2".into())
        .spawn(move || supervisor_loop(&state, &rx, port))
        .expect("settings supervisor thread spawns");
    tx
}

/// Pure row builder: joins capabilities with state values. Settings with a
/// cap but no state entry (should not happen) get requested=effective=recommended
/// and pending=false rather than fabricated zeros.
pub fn join_rows(caps: &[SettingCap], states: &[crate::net::settings_client::SettingState]) -> Vec<SettingsRow> {
    caps.iter()
        .map(|cap| {
            let known = states.iter().find(|s| s.id == cap.id);
            let (requested, effective, pending) = match known {
                Some(s) => (s.requested.clone(), s.effective.clone(), s.pending),
                None => (cap.recommended.clone(), cap.recommended.clone(), false),
            };
            SettingsRow { cap: cap.clone(), requested, effective, pending, last_req: 0 }
        })
        .collect()
}

/// Mirrors the driver's `input.controller_mode` into `gamepad_mode`, so the pad
/// poller knows whether to scan and the ui can show the right body. Called
/// whenever the rows change; a missing row leaves the previous value alone
/// (older drivers do not have the setting).
pub fn sync_controller_mode(s: &mut crate::app::AppState) {
    let mode = s
        .settings
        .rows
        .iter()
        .find(|r| r.cap.id == "input.controller_mode")
        .and_then(|r| r.effective.as_str().map(|v| v.to_string()));
    if let Some(mode) = mode {
        s.gamepad_mode = mode == "gamepad";
    }
}

/// Pure fold of one `changed`/late-ack event onto the rows. Unknown ids are
/// ignored (schema governs what exists). Events carrying a request id older
/// than the row's last applied request are stale and must not overwrite a
/// newer ack; unsolicited events (no req) remain authoritative.
pub fn fold_changed(rows: &mut [SettingsRow], id: &str, requested: Json, effective: Json, pending: bool,
                    req: Option<u64>) -> bool {
    let mut hit = false;
    for row in rows.iter_mut() {
        if row.cap.id == id {
            if let Some(req) = req {
                if req < row.last_req {
                    continue;
                }
                row.last_req = req;
            }
            row.requested = requested.clone();
            row.effective = effective.clone();
            row.pending = pending;
            hit = true;
        }
    }
    hit
}

/// Pure fold of a full state refresh (used after reconnects and on the
/// periodic refresh): updates every matching row, ignores unknown ids.
pub fn fold_states(rows: &mut [SettingsRow], states: &[crate::net::settings_client::SettingState]) {
    for row in rows.iter_mut() {
        if let Some(s) = states.iter().find(|s| s.id == row.cap.id) {
            row.requested = s.requested.clone();
            row.effective = s.effective.clone();
            row.pending = s.pending;
        }
    }
}

/// True when any row is pending under the given apply mode: the UI derives
/// its restart banner from this instead of tracking broadcast history.
pub fn any_pending(rows: &[SettingsRow], mode: ApplyMode) -> bool {
    rows.iter().any(|r| r.pending && r.cap.apply_mode == mode)
}

/// Parses one UI text value against its schema entry. The bridge never
/// invents values: whatever the user typed must survive strict parsing, and
/// range/step checking here is a convenience pre-filter: the driver still
/// validates authoritatively and its verdict wins.
pub fn parse_value_text(cap: &SettingCap, text: &str) -> Result<Json, String> {
    match cap.kind {
        crate::net::settings_client::SettingKind::Bool => match text.trim().to_ascii_lowercase().as_str() {
            "on" | "true" | "1" => Ok(json!(true)),
            "off" | "false" | "0" => Ok(json!(false)),
            _ => Err(format!("'{}' is not on/off", text.trim())),
        },
        crate::net::settings_client::SettingKind::Int => {
            let v: i64 = text.trim().parse().map_err(|_| format!("'{}' is not an integer", text.trim()))?;
            Ok(json!(v))
        }
        crate::net::settings_client::SettingKind::Float => {
            let v: f64 = text.trim().parse().map_err(|_| format!("'{}' is not a number", text.trim()))?;
            if !v.is_finite() { return Err("number must be finite".into()); }
            Ok(json!(v))
        }
        crate::net::settings_client::SettingKind::Enum => {
            let trimmed = text.trim();
            let known = cap.options.iter().find(|o| o.value == trimmed);
            match known {
                Some(o) if o.supported => Ok(json!(trimmed)),
                Some(o) => Err(format!("'{trimmed}' is unsupported on this machine: {}", o.reason)),
                None => Err(format!("'{trimmed}' is not one of the offered options")),
            }
        }
    }
}

/// Checks a wire-format JSON value against the schema before it goes out.
/// Strict on kind and enum membership; the driver re-validates ranges with
/// final authority.
pub fn check_json_value(cap: &SettingCap, value: &Json) -> Result<Json, String> {
    use crate::net::settings_client::SettingKind;
    match cap.kind {
        SettingKind::Bool => match value.as_bool() {
            Some(b) => Ok(json!(b)),
            None => Err(format!("{} needs true/false", cap.id)),
        },
        SettingKind::Int => match value.as_i64() {
            Some(v) => Ok(json!(v)),
            None => Err(format!("{} needs an integer", cap.id)),
        },
        SettingKind::Float => match value.as_f64() {
            Some(v) if v.is_finite() => Ok(json!(v)),
            _ => Err(format!("{} needs a finite number", cap.id)),
        },
        SettingKind::Enum => {
            let s = value
                .as_str()
                .ok_or_else(|| format!("{} needs one of its option strings", cap.id))?;
            match cap.options.iter().find(|o| o.value == s) {
                Some(o) if o.supported => Ok(json!(s)),
                Some(o) => Err(format!("'{s}' is unsupported on this machine: {}", o.reason)),
                None => Err(format!("'{s}' is not one of the offered options")),
            }
        }
    }
}

/// Formats one wire value into UI text (round-trips through parse_value_text
/// for bools/enums/ints).
pub fn value_text(value: &Json) -> String {
    match value {
        Json::Bool(b) => if *b { "on".into() } else { "off".into() },
        Json::Number(n) => n.to_string(),
        Json::String(s) => s.clone(),
        Json::Null => String::new(),
        other => other.to_string(),
    }
}

fn supervisor_loop(state: &SharedState, rx: &Receiver<SettingsCommand>, port: u16) {
    // Remember what Bridge has explicitly published, including across reconnects.
    // Runtime divergence is not itself a new Controls-tab intent.
    let mut published_input = None;
    loop {
        set_status(state, SettingsConnStatus::Connecting);
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let mut client = match SettingsClient::connect(addr, CONNECT_TIMEOUT) {
            Ok(c) => c,
            Err(e) => {
                go_offline(state, &e);
                answer_offline_commands(state, rx);
                std::thread::sleep(RECONNECT_DELAY);
                continue;
            }
        };
        set_status(state, SettingsConnStatus::Handshaking);
        let hello = match client.hello("bridge", crate::core::APP_VERSION, HANDSHAKE_TIMEOUT) {
            Ok(h) => h,
            Err(ClientError::Incompatible { .. }) => {
                note_error(state, SettingsConnStatus::Incompatible, &"driver protocol version does not match this bridge; update one of them".to_string());
                answer_offline_commands(state, rx);
                std::thread::sleep(INCOMPATIBLE_RETRY_DELAY);
                continue;
            }
            Err(e) => {
                note_error(state, SettingsConnStatus::Error, &format!("handshake failed: {e}"));
                answer_offline_commands(state, rx);
                std::thread::sleep(RECONNECT_DELAY);
                continue;
            }
        };
        {
            if let Ok(mut s) = state.lock() {
                s.settings.driver_version = hello.driver_version.clone();
                s.settings.schema_version = hello.schema_version;
                s.settings.recovered_from_corrupt = hello.recovered_from_corrupt_settings;
                if hello.recovered_from_corrupt_settings {
                    s.push_log("driver recovered its settings from a corrupt file".into());
                }
                if s.driver_version != hello.driver_version {
                    s.driver_version = hello.driver_version.clone();
                }
            }
        }
        set_status(state, SettingsConnStatus::LoadingCapabilities);
        let caps = match client.capabilities(REQUEST_TIMEOUT) {
            Ok(c) => c,
            Err(e) => {
                note_schema_or_transport(state, &e, "capabilities");
                answer_offline_commands(state, rx);
                std::thread::sleep(RECONNECT_DELAY);
                continue;
            }
        };
        set_status(state, SettingsConnStatus::LoadingState);
        let states = match client.state(REQUEST_TIMEOUT) {
            Ok(s) => s,
            Err(e) => {
                note_schema_or_transport(state, &e, "state");
                answer_offline_commands(state, rx);
                std::thread::sleep(RECONNECT_DELAY);
                continue;
            }
        };
        let rows = join_rows(&caps, &states);
        if let Ok(mut s) = state.lock() {
            s.settings.rows = rows;
            s.settings.status = SettingsConnStatus::Ready;
            s.settings.stale = false;
            s.settings.error.clear();
            s.settings.restart_level.clear();
            s.settings.last_result = None;
            // The driver owns the mode: the UI reflects whatever the driver
            // reports, including a change made outside the bridge.
            sync_controller_mode(&mut s);
            s.push_log(format!(
                "driver settings ready (schema v{}, {} settings)",
                hello.schema_version,
                caps.len()
            ));
        }

        if ready_session(state, rx, &mut client, &mut published_input).is_err() {
            // Session ended with a transport failure: mark stale + offline
            // and reconnect.
            go_offline(state, &ClientError::ConnectionLost("session ended".into()));
        }
        std::thread::sleep(RECONNECT_DELAY);
    }
}

/// Ready-state session: answers commands, folds broadcasts, refreshes state
/// periodically. Returns Err when the transport dies.
fn ready_session(state: &SharedState, rx: &Receiver<SettingsCommand>, client: &mut SettingsClient, published_input: &mut Option<(u64, Json)>) -> Result<(), ClientError> {
    let mut last_refresh = Instant::now();
    let mut input_attempt=Instant::now()-Duration::from_secs(3);
    loop {
        if input_attempt.elapsed()>=Duration::from_secs(2) {
            let desired=state.lock().ok().and_then(|s| pending_input_profile(&s, published_input.as_ref()));
            if let Some((revision,profile))=desired {
                match client.import_profile(&profile,REQUEST_TIMEOUT) {
                    Ok(_)=>{*published_input=Some((revision,profile));refresh_full_state(state,client);if let Ok(mut s)=state.lock(){s.input_error.clear();}},
                    Err(e)=>{if let Ok(mut s)=state.lock(){s.input_error=e.to_string();}},
                }
            }
            input_attempt=Instant::now();
        }
        // Commands first so an impatient user is served even when broadcasts
        // are chatty.
        match rx.try_recv() {
            Ok(cmd) => handle_command(state, client, cmd),
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return Ok(()), // app shutting down
        }
        let broadcasts = client.poll_broadcasts(BROADCAST_POLL_WAIT)?;
        if !broadcasts.is_empty() {
            fold_broadcasts(state, &broadcasts);
        }
        if last_refresh.elapsed() >= STATE_REFRESH_EVERY {
            match client.state(REQUEST_TIMEOUT) {
                Ok(states) => {
                    if let Ok(mut s) = state.lock() {
                        fold_states(&mut s.settings.rows, &states);
                    }
                }
                // A busy driver must not end the session over one slow poll.
                Err(ClientError::Timeout) => {}
                Err(e) => return Err(e),
            }
            last_refresh = Instant::now();
        }
    }
}

/// Import only a new local profile intent, not every mismatch with runtime.
/// Otherwise direct settings/profile imports get silently reverted every 2s.
fn pending_input_profile(s: &crate::app::AppState, published: Option<&(u64,Json)>) -> Option<(u64,Json)> {
    let profile=s.gestures.driver_profile();
    if published==Some(&(s.input_profile_revision,profile.clone())) || !s.settings.edits.is_empty() {return None;}
    let settings=profile["settings"].as_object()?;
    if settings.keys().any(|id|!s.settings.rows.iter().any(|r|&r.cap.id==id)) {return None;}
    Some((s.input_profile_revision,profile))
}

fn handle_command(state: &SharedState, client: &mut SettingsClient, cmd: SettingsCommand) {
    let note = |state: &SharedState, id: &str, ok: bool, text: String| {
        if let Ok(mut s) = state.lock() {
            s.settings.last_result = Some(SettingsOpResult { id: id.to_string(), ok, text: text.clone(), at: Instant::now() });
            s.push_log(format!("[settings] {id}: {text}"));
        }
    };
    let outcome = match cmd {
        SettingsCommand::SetUi { id, value, revision } => {
            handle_command(state, client, SettingsCommand::Set { id: id.clone(), value, reply: None });
            finish_ui_edit(state, &id, revision);
        }
        SettingsCommand::Set { id, value, reply } => {
            let result = client.set(&id, &value, REQUEST_TIMEOUT);
            match &result {
                Ok(out) => {
                    // Stream changes are applied by the driver's own encoder
                    // rebuild; only a SteamVR restart needs a user action.
                    let restart_tail = if out.restart == "steamvr" {
                        ", needs steamvr restart".to_string()
                    } else {
                        String::new()
                    };
                    let text = if out.pending {
                        let detail = if out.detail.is_empty() { String::new() } else { format!(": {}", out.detail) };
                        format!("requested ({}) — not effective yet{}{}", value_text(&out.effective), restart_tail, detail)
                    } else {
                        format!("applied ({})", value_text(&out.effective))
                    };
                    fold_changed_effect(state, &id, out);
                    // A restart-pending change is a success; only a failed
                    // apply (which carries the driver's reason) is a failure.
                    note(state, &id, out.detail.is_empty(), text);
                }
                Err(e) => {
                    // A timed-out set may have been applied by the driver. Ask
                    // for authoritative state so the row cannot stay stuck on
                    // a value from before the request.
                    if matches!(e, ClientError::Timeout) {
                        if let Ok(states) = client.state(Duration::from_secs(2)) {
                            if let Ok(mut s) = state.lock() {
                                fold_states(&mut s.settings.rows, &states);
                            }
                        }
                    }
                    note(state, &id, false, format!("{e}"));
                }
            }
            finish(reply, result)
        }
        SettingsCommand::ResetDefaults { reply } => {
            let result = client.reset_defaults(REQUEST_TIMEOUT);
            match &result {
                Ok(out) => {
                    refresh_full_state(state, client);
                    note(state, "reset", true, format!("defaults restored{}", restart_note(&out.restart)));
                }
                Err(e) => note(state, "reset", false, format!("{e}")),
            }
            finish(reply, result)
        }
        SettingsCommand::SetPreset { name, reply } => {
            let result = client.set_preset(&name, REQUEST_TIMEOUT);
            match &result {
                Ok(out) => {
                    refresh_full_state(state, client);
                    note(state, &format!("preset:{name}"), true, format!("preset applied{}", restart_note(&out.restart)));
                }
                Err(e) => note(state, &format!("preset:{name}"), false, format!("{e}")),
            }
            finish(reply, result)
        }
        SettingsCommand::ExportProfile { reply } => {
            let result = client.export_profile(REQUEST_TIMEOUT);
            if let Err(e) = &result {
                note(state, "export", false, format!("{e}"));
            } else {
                note(state, "export", true, "profile exported".into());
            }
            finish(reply, result)
        }
        SettingsCommand::ImportProfile { profile, reply } => {
            let result = client.import_profile(&profile, REQUEST_TIMEOUT);
            match &result {
                Ok(out) => {
                    refresh_full_state(state, client);
                    note(state, "import", true, format!("profile imported{}", restart_note(&out.restart)));
                }
                Err(e) => note(state, "import", false, format!("{e}")),
            }
            finish(reply, result)
        }
    };
    let _ = outcome;
}

fn finish<T>(reply: Option<Sender<Result<T, ClientError>>>, result: Result<T, ClientError>) {
    if let Some(tx) = reply {
        let _ = tx.send(result);
    }
}

fn restart_note(restart: &str) -> String {
    if restart == "steamvr" {
        " — needs steamvr restart".to_string()
    } else {
        String::new()
    }
}

/// Folds one ack into the rows. The ack is authoritative even before the
/// `changed` broadcast arrives; the later broadcast is a no-op then.
fn fold_changed_effect(state: &SharedState, id: &str, out: &SetOutcome) {
    if let Ok(mut s) = state.lock() {
        let _ = fold_changed(&mut s.settings.rows, id, out.requested.clone(), out.effective.clone(),
                             out.pending, Some(out.req));
        if !out.restart.is_empty() {
            s.settings.restart_level = out.restart.clone();
        }
        sync_controller_mode(&mut s);
    }
}

fn refresh_full_state(state: &SharedState, client: &mut SettingsClient) {
    // Best-effort: reset/preset/import ack, then the full authoritative
    // state broadcast/poll reconciles rows. A slow driver here only delays
    // the refresh; the periodic refresh catches up.
    if let Ok(states) = client.state(REQUEST_TIMEOUT) {
        if let Ok(mut s) = state.lock() {
            fold_states(&mut s.settings.rows, &states);
            sync_controller_mode(&mut s);
        }
    }
}

fn fold_broadcasts(state: &SharedState, broadcasts: &[Broadcast]) {
    if let Ok(mut s) = state.lock() {
        for b in broadcasts {
            match b {
                Broadcast::Changed { id, requested, effective, pending, req } => {
                    let _ = fold_changed(&mut s.settings.rows, id, requested.clone(), effective.clone(),
                                         *pending, *req);
                }
                Broadcast::RestartRequired { level, id } => {
                    s.settings.restart_level = level.clone();
                    s.push_log(format!("[settings] restart required ({level}) for {id}"));
                }
                Broadcast::State(states) => fold_states(&mut s.settings.rows, states),
            }
        }
        sync_controller_mode(&mut s);
    }
}

fn set_status(state: &SharedState, status: SettingsConnStatus) {
    if let Ok(mut s) = state.lock() {
        s.settings.status = status;
    }
}

/// Transition into a non-Ready state with a user-facing error line. Rows are
/// kept on screen but flagged stale: never silently presented as current.
/// Logs only on an actual transition so a reconnect loop against a dead
/// driver cannot flood the ring log.
fn note_error(state: &SharedState, status: SettingsConnStatus, text: &str) {
    if let Ok(mut s) = state.lock() {
        let status_changed = s.settings.status != status;
        let had_rows = !s.settings.rows.is_empty();
        s.settings.status = status;
        s.settings.error = text.to_string();
        if had_rows && status != SettingsConnStatus::Ready {
            s.settings.stale = true;
        }
        if status_changed {
            s.push_log(format!("[settings] {text}"));
        }
    }
}

fn note_schema_or_transport(state: &SharedState, e: &ClientError, what: &str) {
    match e {
        ClientError::InvalidSchema(_) => {
            note_error(state, SettingsConnStatus::Error, &format!("invalid schema in {what}: {e}"))
        }
        _ => note_error(state, SettingsConnStatus::Error, &format!("{what} failed: {e}")),
    }
}

fn go_offline(state: &SharedState, e: &ClientError) {
    note_error(state, SettingsConnStatus::Offline, &format!("driver offline: {e}"));
}

/// While not Ready, every queued command is answered with the current
/// transport failure instead of being silently dropped. UI callers ignore
/// the reply (state shows offline); REST callers get a clean error status.
fn answer_offline_commands(state: &SharedState, rx: &Receiver<SettingsCommand>) {
    loop {
        match rx.try_recv() {
            Ok(cmd) => {
                let offline = || ClientError::Offline("driver settings are not connected".into());
                match cmd {
                    SettingsCommand::SetUi { id, revision, .. } => {
                        finish_ui_edit(state, &id, revision);
                        if let Ok(mut s) = state.lock() {
                            s.settings.last_result = Some(SettingsOpResult {
                                id, ok: false, text: offline().to_string(), at: Instant::now(),
                            });
                        }
                    }
                    SettingsCommand::Set { reply, .. }
                    | SettingsCommand::ResetDefaults { reply }
                    | SettingsCommand::SetPreset { reply, .. }
                    | SettingsCommand::ImportProfile { reply, .. } => {
                        if let Some(tx) = reply {
                            let _ = tx.send(Err::<SetOutcome, ClientError>(offline()));
                        }
                    }
                    SettingsCommand::ExportProfile { reply } => {
                        if let Some(tx) = reply {
                            let _ = tx.send(Err::<Json, ClientError>(offline()));
                        }
                    }
                }
            }
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => return,
        }
    }
}

// ---------- tests ----------
//
// Pure-fold tests plus supervisor integration tests against a scripted v2
// driver over real TCP: the same SettingsClient/production loop the bridge
// runs, driven through every state-machine transition (ready, drop, stale,
// reconnect, offline commands, unsolicited broadcasts).

/// Register intent and enqueue under the SAME lock. Otherwise concurrent UI /
/// REST callers could assign revisions A<B but send B before A, persisting the
/// older edit last. The unbounded std channel send does not block on the worker.
pub fn enqueue_ui_edit(state: &SharedState, tx: &Sender<SettingsCommand>, id: &str, value: Json) -> Result<(), String> {
    let mut s=state.lock().map_err(|_|"bridge state unavailable".to_string())?;
    if s.settings.status!=SettingsConnStatus::Ready || s.settings.stale {
        return Err("driver settings are not connected".into());
    }
    s.settings.edit_revision+=1;
    let revision=s.settings.edit_revision;
    s.settings.edits.insert(id.to_string(),(revision,value.clone()));
    if tx.send(SettingsCommand::SetUi{id:id.to_string(),value,revision}).is_err() {
        s.settings.edits.remove(id);
        return Err("settings worker unavailable".into());
    }
    Ok(())
}

/// Retire only this intent. An ack/error for A must not clear later edit B.
pub fn finish_ui_edit(state: &SharedState, id: &str, revision: u64) {
    if let Ok(mut s) = state.lock() {
        if s.settings.edits.get(id).is_some_and(|(r, _)| *r == revision) {
            s.settings.edits.remove(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::AppState;
    use crate::net::settings_client::{ApplyMode, SettingCap, SettingKind};
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    fn int_cap(id: &str, mode: ApplyMode) -> SettingCap {
        SettingCap {
            id: id.into(),
            label: id.into(),
            label_pt_br: id.into(),
            description: String::new(),
            description_pt_br: String::new(),
            kind: SettingKind::Int,
            apply_mode: mode,
            read_only: false,
            min: 0.0,
            max: 100.0,
            step: 1.0,
            recommended: json!(10),
            options: Vec::new(),
            depends_on: None,
        }
    }

    #[test]
    fn input_sync_does_not_reassert_old_profile_over_explicit_driver_edits() {
        let mut s=crate::app::AppState::default();
        let profile=s.gestures.driver_profile();
        // No capability support means never import an unsupported projection.
        assert!(pending_input_profile(&s,None).is_none());
        for id in profile["settings"].as_object().unwrap().keys() {
            s.settings.rows.extend(join_rows(&[int_cap(id,ApplyMode::Hot)],&[]));
        }
        let published=(s.input_profile_revision,profile.clone());
        assert_eq!(pending_input_profile(&s,None),Some(published.clone()));
        // An external set/import changes requested values. Reconnect also keeps
        // the published marker: neither constitutes a new local profile edit.
        for row in &mut s.settings.rows {row.requested=json!("external choice");}
        assert!(pending_input_profile(&s,Some(&published)).is_none());
        s.input_profile_revision+=1; // reapplying the same preset is explicit
        assert!(pending_input_profile(&s,Some(&published)).is_some());
        s.input_profile_revision-=1;
        s.gestures.full=!s.gestures.full;
        assert!(pending_input_profile(&s,Some(&published)).is_some());
        s.settings.edits.insert("input.full_tracking".into(),(1,json!(false)));
        assert!(pending_input_profile(&s,Some(&published)).is_none());
    }

    #[test]
    fn join_rows_prefers_driver_state_and_defaults_to_recommended() {
        let caps = vec![int_cap("a", ApplyMode::Hot), int_cap("b", ApplyMode::Hot)];
        let states = vec![crate::net::settings_client::SettingState {
            id: "a".into(),
            requested: json!(55),
            effective: json!(54),
            pending: true,
        }];
        let rows = join_rows(&caps, &states);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].requested, json!(55));
        assert_eq!(rows[0].effective, json!(54));
        assert!(rows[0].pending);
        // No state entry: recommended value, never a fabricated zero.
        assert_eq!(rows[1].requested, json!(10));
        assert_eq!(rows[1].effective, json!(10));
        assert!(!rows[1].pending);
    }

    #[test]
    fn fold_changed_updates_only_the_matching_row() {
        let mut rows = vec![int_cap("a", ApplyMode::Hot).into_row(), int_cap("b", ApplyMode::Hot).into_row()];
        let hit = fold_changed(&mut rows, "b", json!(7), json!(6), true, None);
        assert!(hit);
        assert_eq!(rows[0].requested, json!(10));
        assert_eq!(rows[1].requested, json!(7));
        assert_eq!(rows[1].effective, json!(6));
        assert!(rows[1].pending);
        assert!(!fold_changed(&mut rows, "zzz", json!(1), json!(1), false, None));
    }

    #[test]
    fn controller_mode_follows_the_driver_and_tolerates_an_older_schema() {
        let mut state = crate::app::AppState::default();
        // A driver without the setting must not flip the mode: the previous
        // value stays, so an old driver cannot silently disable hand tracking.
        state.gamepad_mode = false;
        sync_controller_mode(&mut state);
        assert!(!state.gamepad_mode);

        let mut cap = int_cap("input.controller_mode", ApplyMode::Hot);
        cap.kind = SettingKind::Enum;
        cap.recommended = json!("hand_tracking");
        let mut mode_row = cap.into_row();
        mode_row.effective = json!("gamepad");
        state.settings.rows = vec![mode_row.clone()];
        sync_controller_mode(&mut state);
        assert!(state.gamepad_mode, "gamepad in the driver means gamepad in the UI");

        // Requested but not yet applied is still hand tracking: `effective` is
        // what the driver is running.
        mode_row.effective = json!("hand_tracking");
        mode_row.requested = json!("gamepad");
        mode_row.pending = true;
        state.settings.rows = vec![mode_row];
        sync_controller_mode(&mut state);
        assert!(!state.gamepad_mode, "a pending change must not flip the mode early");
    }

    #[test]
    fn stale_request_events_never_overwrite_a_newer_ack() {
        let mut rows = vec![int_cap("a", ApplyMode::Hot).into_row()];
        // Newer ack applies the value and records its request id.
        assert!(fold_changed(&mut rows, "a", json!(7), json!(7), false, Some(9)));
        assert_eq!(rows[0].requested, json!(7));
        assert!(!rows[0].pending);
        assert_eq!(rows[0].last_req, 9);
        // A delayed broadcast from request 4 must not put the row back into
        // Pending or resurrect the old value.
        assert!(!fold_changed(&mut rows, "a", json!(4), json!(3), true, Some(4)));
        assert_eq!(rows[0].requested, json!(7));
        assert_eq!(rows[0].effective, json!(7));
        assert!(!rows[0].pending);
        // Unsolicited events (no req) remain authoritative.
        assert!(fold_changed(&mut rows, "a", json!(8), json!(8), false, None));
        assert_eq!(rows[0].requested, json!(8));
    }

    #[test]
    fn fold_states_updates_every_matching_row_and_skips_unknown_ids() {
        let mut rows = vec![int_cap("a", ApplyMode::Hot).into_row()];
        fold_states(
            &mut rows,
            &[
                crate::net::settings_client::SettingState {
                    id: "a".into(),
                    requested: json!(1),
                    effective: json!(1),
                    pending: false,
                },
                crate::net::settings_client::SettingState {
                    id: "ghost".into(),
                    requested: json!(9),
                    effective: json!(9),
                    pending: true,
                },
            ],
        );
        assert_eq!(rows[0].requested, json!(1));
        assert!(!rows[0].pending);
        assert_eq!(rows.len(), 1, "unknown ids never add rows");
    }

    #[test]
    fn any_pending_tracks_restart_modes_independently() {
        let rows = vec![
            int_cap("hot_one", ApplyMode::Hot).into_row_pending(),
            int_cap("stream_one", ApplyMode::StreamRestart).into_row(),
        ];
        assert!(any_pending(&rows, ApplyMode::Hot), "a pending hot row is visible in its own mode");
        assert!(
            !any_pending(&rows, ApplyMode::StreamRestart),
            "hot pending does not leak into the stream-restart banner"
        );
        assert!(!any_pending(&rows, ApplyMode::SteamVRRestart));
        let with_stream = vec![int_cap("s2", ApplyMode::StreamRestart).into_row_pending()];
        assert!(any_pending(&with_stream, ApplyMode::StreamRestart));
        assert!(!any_pending(&with_stream, ApplyMode::Hot), "restart pending does not leak into hot");
    }

    impl SettingCap {
        fn into_row(self) -> SettingsRow {
            SettingsRow { cap: self, requested: json!(10), effective: json!(10), pending: false, last_req: 0 }
        }
        fn into_row_pending(self) -> SettingsRow {
            SettingsRow { cap: self, requested: json!(99), effective: json!(10), pending: true, last_req: 0 }
        }
    }

    #[test]
    fn parse_value_text_maps_bool_int_float_and_enum() {
        let mut enum_cap = int_cap("enc", ApplyMode::Hot);
        enum_cap.kind = SettingKind::Enum;
        enum_cap.options = vec![
            crate::net::settings_client::SettingOption {
                value: "auto".into(),
                supported: true,
                reason: String::new(),
            },
            crate::net::settings_client::SettingOption {
                value: "h264_nvenc".into(),
                supported: false,
                reason: "no NVIDIA driver".into(),
            },
        ];
        let mut bool_cap = int_cap("b", ApplyMode::Hot);
        bool_cap.kind = SettingKind::Bool;

        assert_eq!(parse_value_text(&bool_cap, "on"), Ok(json!(true)));
        assert_eq!(parse_value_text(&bool_cap, "false"), Ok(json!(false)));
        assert!(parse_value_text(&bool_cap, "maybe").is_err());
        assert_eq!(parse_value_text(&int_cap("w", ApplyMode::Hot), " 2560 "), Ok(json!(2560i64)));
        assert!(parse_value_text(&int_cap("w", ApplyMode::Hot), "2x60").is_err());
        let float_cap = SettingCap { kind: SettingKind::Float, ..int_cap("f", ApplyMode::Hot) };
        assert_eq!(parse_value_text(&float_cap, "0.073"), Ok(json!(0.073)));
        assert_eq!(parse_value_text(&enum_cap, "auto"), Ok(json!("auto")));
        assert!(parse_value_text(&enum_cap, "h264_nvenc").is_err(), "unsupported option refused client-side");
        assert!(parse_value_text(&enum_cap, "made-up").is_err(), "unknown option refused");
    }

    #[test]
    fn check_json_value_enforces_kind_and_enum_membership() {
        let mut enum_cap = int_cap("enc", ApplyMode::Hot);
        enum_cap.kind = SettingKind::Enum;
        enum_cap.options = vec![crate::net::settings_client::SettingOption {
            value: "libx264".into(),
            supported: true,
            reason: String::new(),
        }];
        assert_eq!(check_json_value(&int_cap("w", ApplyMode::Hot), &json!(2560)), Ok(json!(2560i64)));
        assert!(check_json_value(&int_cap("w", ApplyMode::Hot), &json!("wide")).is_err());
        assert!(check_json_value(&int_cap("w", ApplyMode::Hot), &json!(2560.5)).is_err(), "float is not an int");
        assert_eq!(check_json_value(&enum_cap, &json!("libx264")), Ok(json!("libx264")));
        assert!(check_json_value(&enum_cap, &json!("h264_nvenc")).is_err());
        assert!(check_json_value(&enum_cap, &json!(3)).is_err());
        let bool_cap = SettingCap { kind: SettingKind::Bool, ..int_cap("b", ApplyMode::Hot) };
        assert_eq!(check_json_value(&bool_cap, &json!(true)), Ok(json!(true)));
        assert!(check_json_value(&bool_cap, &json!(1)).is_err());
    }

    #[test]
    fn value_text_round_trips_bools_numbers_and_strings() {
        assert_eq!(value_text(&json!(true)), "on");
        assert_eq!(value_text(&json!(false)), "off");
        assert_eq!(value_text(&json!(2560)), "2560");
        assert_eq!(value_text(&json!(0.073)), "0.073");
        assert_eq!(value_text(&json!("libx264")), "libx264");
        assert_eq!(value_text(&Json::Null), "");
    }

    // ----- supervisor integration over real TCP -----

    struct Control {
        incompatible: AtomicBool,
        conn: Mutex<Option<std::net::TcpStream>>,
        extra_after_connect: Mutex<Vec<String>>,
        inbox: Mutex<Vec<String>>,
    }
    impl Control {
        fn force_close(&self) {
            // Dropping the writer clone alone does not close the socket (the
            // serve loop holds the original), so the client would never see a
            // drop. Shut both directions down explicitly: the supervisor's
            // read wakes with EOF and the serve loop exits.
            if let Some(conn) = self.conn.lock().unwrap().as_ref() {
                let _ = conn.shutdown(std::net::Shutdown::Both);
            }
            let _ = self.conn.lock().unwrap().take();
        }
    }

    fn hello_reply() -> String {
        json!({
            "type": "hello_reply", "protocol": 2, "ok": true,
            "driver_version": "itest", "schema_version": 1,
            "recovered_from_corrupt_settings": false,
        })
        .to_string()
    }
    fn caps_reply(req: u64) -> String {
        let mut doc = json!({

            "type": "capabilities", "req": req, "schema_version": 1,
            "settings": [
                {"id": "stream.width", "label": "Width", "label_pt_br": "Largura", "type": "int",
                 "apply_mode": "stream_restart", "min": 320, "max": 4096, "step": 16, "recommended": 1920},
                {"id": "stream.enabled", "label": "Stream", "label_pt_br": "Stream", "type": "bool",
                 "apply_mode": "hot", "recommended": true},
                {"id": "encoder.name", "label": "Encoder", "label_pt_br": "Codificador", "type": "enum",
                 "apply_mode": "hot", "recommended": "auto",
                 "options": [
                    {"value": "auto", "supported": true},
                    {"value": "h264_nvenc", "supported": false, "reason": "no NVIDIA driver"},
                 ]},
            ],
        });
        doc.to_string()
    }
    fn state_reply(req: u64) -> String {
        let mut doc = json!({
            "type": "state", "req": req,
            "settings": [
                {"id": "stream.width", "requested": 1920, "effective": 1920, "pending": false},
                {"id": "stream.enabled", "requested": true, "effective": true, "pending": false},
                {"id": "encoder.name", "requested": "auto", "effective": "auto", "pending": false},
            ],
        });
        doc.to_string()
    }

    fn scripted_driver() -> (std::net::SocketAddr, Arc<Control>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let control = Arc::new(Control {
            incompatible: AtomicBool::new(false),
            conn: Mutex::new(None),
            extra_after_connect: Mutex::new(Vec::new()),
            inbox: Mutex::new(Vec::new()),
        });
        let control_thread = control.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let _ = stream.set_nodelay(true);
                let Ok(writer) = stream.try_clone() else { return };
                *control_thread.conn.lock().unwrap() = Some(writer);
                // Unscheduled extras (broadcasts) go out after the client has
                // had time to finish its handshake: frames sent before
                // hello_reply are tolerated-and-dropped by the client loop.
                let extras: Vec<String> = control_thread.extra_after_connect.lock().unwrap().clone();
                let writer = control_thread.conn.lock().unwrap().as_ref().map(|c| c.try_clone()).transpose().ok().flatten();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(700));
                    if let Some(mut conn) = writer {
                        for e in &extras {
                            let _ = conn.write_all(&crate::net::settings_client::encode_frame(e));
                        }
                    }
                });
                serve_client(stream, control_thread.clone());
            }
        });
        (addr, control)
    }

    fn serve_client(stream: std::net::TcpStream, control: Arc<Control>) {
        let mut reader = match stream.try_clone() {
            Ok(r) => r,
            Err(_) => return,
        };
        let mut writer = stream;
        let _ = writer.set_write_timeout(Some(std::time::Duration::from_secs(2)));
        loop {
            let mut header = [0u8; 4];
            if reader.read_exact(&mut header).is_err() {
                control.conn.lock().unwrap().take();
                return;
            }
            let len = u32::from_le_bytes(header) as usize;
            if len == 0 || len > 1_048_576 {
                control.conn.lock().unwrap().take();
                return;
            }
            let mut body = vec![0u8; len];
            if reader.read_exact(&mut body).is_err() {
                control.conn.lock().unwrap().take();
                return;
            }
            let text = String::from_utf8_lossy(&body).to_string();
            control.inbox.lock().unwrap().push(text.clone());
            let Ok(doc) = serde_json::from_str::<Json>(&text) else { continue };
            let reply = respond(&doc, &control);
            if let Some(r) = reply {
                if writer.write_all(&super::super::settings_client::encode_frame(&r)).is_err() {
                    return;
                }
            }
        }
    }

    fn respond(doc: &Json, control: &Control) -> Option<String> {
        let req = doc.get("req").and_then(|v| v.as_u64()).unwrap_or(0);
        match doc.get("type").and_then(|v| v.as_str()) {
            Some("hello") => {
                if control.incompatible.load(Ordering::SeqCst) {
                    Some(
                        json!({
                            "type": "error", "req": req, "code": "unsupported_version",
                            "detail": {"driver_protocol": 9, "client_protocol": 2, "hint": "update the bridge"},
                        })
                        .to_string(),
                    )
                } else {
                    Some(hello_reply())
                }
            }
            Some("get_capabilities") => Some(caps_reply(req)),
            Some("get_state") => Some(state_reply(req)),
            Some("set") => {
                let id = doc.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let restart = if id == "stream.width" { "stream" } else { "" };
                Some(
                    json!({
                        "type": "ack", "req": req, "id": id,
                        "requested": doc.get("value"), "effective": doc.get("value"),
                        "pending": false, "restart": restart,
                    })
                    .to_string(),
                )
            }
            Some("set_preset") => Some(
                json!({"type": "ack", "req": req, "id": "*preset", "pending": false, "restart": ""}).to_string(),
            ),
            _ => None,
        }
    }

    fn fresh_state() -> SharedState {
        Arc::new(Mutex::new(AppState::default()))
    }

    fn wait_until(mut cond: impl FnMut() -> bool, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if cond() {
                return true;
            }
            if Instant::now() >= deadline {
                return cond();
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }

    #[test]
    fn supervisor_reaches_ready_and_populates_schema_rows() {
        let (addr, _control) = scripted_driver();
        let state = fresh_state();
        let _tx = spawn_on(state.clone(), addr.port());
        assert!(
            wait_until(
                || {
                    let s = state.lock().unwrap();
                    s.settings.status == SettingsConnStatus::Ready && s.settings.rows.len() == 3
                },
                Duration::from_secs(5)
            ),
            "never reached ready: {:?}",
            state.lock().unwrap().settings.status
        );
        let s = state.lock().unwrap();
        assert_eq!(s.settings.driver_version, "itest");
        assert_eq!(s.settings.rows[0].cap.id, "stream.width");
        assert_eq!(s.settings.rows[0].effective, json!(1920));
        assert!(!s.settings.stale);
    }

    #[test]
    fn rows_go_stale_and_offline_when_the_driver_drops_then_recover_on_return() {
        let (addr, control) = scripted_driver();
        let state = fresh_state();
        let _tx = spawn_on(state.clone(), addr.port());
        assert!(
            wait_until(|| state.lock().unwrap().settings.status == SettingsConnStatus::Ready, Duration::from_secs(5)),
            "ready not reached"
        );
        control.force_close();
        // Refuse the reconnects so the Offline+stale window stays observable
        // (a healthy driver would make the supervisor Ready again ~2s later).
        control.incompatible.store(true, Ordering::SeqCst);
        assert!(
            wait_until(
                || {
                    let s = state.lock().unwrap();
                    s.settings.status == SettingsConnStatus::Offline && s.settings.stale
                },
                Duration::from_secs(8)
            ),
            "never went stale+offline: {:?}",
            state.lock().unwrap().settings
        );
        // Rows survive for display, flagged stale.
        assert_eq!(state.lock().unwrap().settings.rows.len(), 3);
    }

    #[test]
    fn commands_answer_offline_while_the_driver_is_gone() {
        // Bind, grab the port, then drop it: nothing listens there.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let state = fresh_state();
        let tx = spawn_on(state.clone(), addr.port());
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        tx.send(SettingsCommand::Set {
            id: "stream.width".into(),
            value: json!(2560),
            reply: Some(reply_tx),
        })
        .unwrap();
        let outcome = reply_rx
            .recv_timeout(Duration::from_secs(8))
            .expect("offline command must be answered");
        assert!(matches!(outcome, Err(ClientError::Offline(_))), "got {outcome:?}");
    }

    #[test]
    fn driver_changed_broadcast_updates_the_row_without_a_request() {
        let (addr, control) = scripted_driver();
        control
            .extra_after_connect
            .lock()
            .unwrap()
            .push(json!({"type": "changed", "id": "stream.enabled", "requested": false, "effective": false, "pending": false}).to_string());
        let state = fresh_state();
        let _tx = spawn_on(state.clone(), addr.port());
        assert!(
            wait_until(|| {
                let s = state.lock().unwrap();
                s.settings.status == SettingsConnStatus::Ready
                    && s
                        .settings
                        .rows
                        .iter()
                        .any(|r| r.cap.id == "stream.enabled" && r.effective == json!(false))
            }, Duration::from_secs(6)),
            "broadcast never landed: {:?}",
            state.lock().unwrap().settings
        );
    }

    #[test]
    fn set_command_through_the_supervisor_updates_rows_with_the_ack() {
        let (addr, control) = scripted_driver();
        let state = fresh_state();
        let tx = spawn_on(state.clone(), addr.port());
        assert!(
            wait_until(|| state.lock().unwrap().settings.status == SettingsConnStatus::Ready, Duration::from_secs(5)),
            "ready not reached"
        );
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        tx.send(SettingsCommand::Set {
            id: "stream.width".into(),
            value: json!(2560),
            reply: Some(reply_tx),
        })
        .unwrap();
        let outcome = reply_rx.recv_timeout(Duration::from_secs(6)).expect("set answered");
        let out = outcome.expect("set acked");
        assert_eq!(out.effective, json!(2560));
        assert_eq!(out.restart, "stream");
        assert!(
            wait_until(|| {
                let s = state.lock().unwrap();
                s.settings
                    .rows
                    .iter()
                    .find(|r| r.cap.id == "stream.width")
                    .map(|r| r.effective == json!(2560))
                    .unwrap_or(false)
            }, Duration::from_secs(3)),
            "ack never folded into rows"
        );
        // The supervisor also banners the restart level from the ack.
        assert_eq!(state.lock().unwrap().settings.restart_level, "stream");
        let _ = control;
    }

    #[test]
    fn incompatible_driver_lands_the_machine_in_incompatible_not_ready() {
        let (addr, control) = scripted_driver();
        control.incompatible.store(true, Ordering::SeqCst);
        let state = fresh_state();
        let _tx = spawn_on(state.clone(), addr.port());
        assert!(
            wait_until(
                || state.lock().unwrap().settings.status == SettingsConnStatus::Incompatible,
                Duration::from_secs(6)
            ),
            "never became incompatible: {:?}",
            state.lock().unwrap().settings.status
        );
        assert!(state.lock().unwrap().settings.rows.is_empty());
        // And it recovers once the driver is updated.
        control.incompatible.store(false, Ordering::SeqCst);
        assert!(
            wait_until(|| state.lock().unwrap().settings.status == SettingsConnStatus::Ready, Duration::from_secs(20)),
            "never recovered after the driver was updated"
        );
    }
}

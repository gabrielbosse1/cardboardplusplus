use std::io::Read;
use tiny_http::{Header, Method, Request, Response, StatusCode};
use crate::core::AppCore;
use crate::server::ENDPOINT_INDEX;
/// Cap on POST bodies (settings/debug). Anything larger is truncated, keeping
/// a malicious client from growing bridge memory.
const MAX_BODY_BYTES: u64 = 64 * 1024;
/// Routes one HTTP request to its handler by (method, path) and responds.
/// Unknown routes get a 404 pointing at the endpoint index. Runs on the
/// server.rs background thread, one request at a time.
pub fn handle(mut request: Request, core: &AppCore) {
    let method = request.method().clone();
    let (path, query) = match request.url().split_once('?') {
        Some((p, q)) => (p.to_string(), Some(q.to_string())),
        None => (request.url().to_string(), None),
    };
    if crate::app::debug_enabled() {
        core.push_log(format!("REST {} {}{}", method.as_str(), path, query.as_deref().map(|q| format!("?{q}")).unwrap_or_default()));
    }
    let response = match (method, path.as_str()) {
        (_, "/") | (_, "/index") => text(StatusCode(200), ENDPOINT_INDEX),
        (Method::Get, "/health") => ok_json(&health_payload()),
        (Method::Get, "/status") => ok_json(&core.status()),
        (Method::Get, "/logs") => ok_json(&logs_payload(core, query.as_deref())),
        (Method::Get, "/preview") => ok_json(&preview_payload(core)),
        (Method::Post, "/settings") => apply_settings(&mut request, core),
        (Method::Get, "/settings/state") => ok_json(&settings_state(core)),
        (Method::Post, "/settings/set") => settings_set_v2(&mut request, core),
        (Method::Post, "/settings/reset") => settings_reset_v2(core),
        (Method::Post, "/settings/preset") => settings_preset_v2(&mut request, core),
        (Method::Get, "/settings/profile") => settings_export_v2(core),
        (Method::Post, "/settings/profile") => settings_import_v2(&mut request, core),
        (Method::Get, "/debug") => ok_json(&debug_payload()),
        (Method::Post, "/debug") => set_debug(&mut request),
        (Method::Get, "/audio") => ok_json(&audio_payload(core)),
        (Method::Post, "/audio") => audio_set(&mut request, core),
        (Method::Get, "/audio/capabilities") => ok_json(&core.audio_capabilities()),
        (Method::Get, "/audio/vbcable") => ok_json(&core.vbcable_view()),
        (Method::Post, "/audio/vbcable") => vbcable_action(&mut request, core),
        (Method::Get, "/network_metrics") => ok_json(&core.status().net_metrics),
        _ => text(StatusCode(404), NOT_FOUND_BODY),
    };
    let _ = request.respond(response);
}
/// GET /preview shape: the driver's self-reported stream stats (from
/// BRIDGE_STATS) that power the bridge preview readout.
fn preview_payload(core: &AppCore) -> serde_json::Value {
    let s = core.status();
    serde_json::json!({
        "driver": {
            "fps": s.preview_driver_fps,
            "bitrate_kbps": s.preview_bitrate_kbps,
            "frames": s.preview_frames,
            "drops": s.preview_drops,
        },
    })
}
/// GET /health shape: liveness plus the baked app version. Used by
/// installers and smoke tests to confirm the bridge is up.
fn health_payload() -> serde_json::Value {
    serde_json::json!({
        "ok": true,
        "app_version": crate::core::APP_VERSION,
    })
}
/// GET /logs?n=50 shape: newest-first ring-log lines, default 50. `query` is
/// the raw URL query string; unparsable n falls back to the default.
fn logs_payload(core: &AppCore, query: Option<&str>) -> serde_json::Value {
    let n = query
        .and_then(|q| q.split('&').find_map(|part| part.strip_prefix("n=")))
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(50);
    serde_json::json!({ "logs": core.logs(n) })
}
/// POST /settings handler. Accepts a partial JSON object (missing fields keep
/// the live session values), pushes the merged set to the driver via
/// CARDBOARD_CAP + BRIDGE_CFG, and echoes what was sent. 400 on non-JSON.
fn apply_settings(request: &mut Request, core: &AppCore) -> Response<std::io::Cursor<Vec<u8>>> {
    use serde::Deserialize;
    #[derive(Deserialize, Default)]
    struct SettingsPayload {
        width: Option<i32>,
        height: Option<i32>,
        fps: Option<i32>,
        #[serde(rename = "bitrate")]
        bitrate_mbps: Option<i32>,
        encoder: Option<String>,
    }
    let body = read_body_bytes(request);
    let parsed: SettingsPayload = match serde_json::from_slice(&body) {
        Ok(p) => p,
        Err(_) => {
            return json(
                StatusCode(400),
                &serde_json::json!({"error": "body must be JSON like {\"width\":2880,\"height\":1620,\"fps\":60,\"bitrate\":20,\"encoder\":\"gpu\"}"}),
            );
        }
    };
    let live = core.applied_settings();
    let applied = core.apply_settings(
        parsed.width.unwrap_or(live.0),
        parsed.height.unwrap_or(live.1),
        parsed.fps.unwrap_or(live.2),
        parsed.bitrate_mbps.unwrap_or(live.3),
        parsed.encoder.as_deref().unwrap_or(&live.4),
    );
    ok_json(&serde_json::json!({
        "ok": true,
        "sent": applied,
        "message": "CARDBOARD_CAP + BRIDGE_CFG pushed to the driver over UDP",
    }))
}
/// Reads up to MAX_BODY_BYTES from a POST body. Short reads just yield
/// fewer bytes; over-long bodies are cut, never buffered whole.
fn read_body_bytes(request: &mut Request) -> Vec<u8> {
    let mut body = Vec::new();
    let _ = request.as_reader().take(MAX_BODY_BYTES).read_to_end(&mut body);
    body
}
/// Builds a JSON response with CORS open (the UI and local tools call from
/// any origin). Serialization cannot fail on the json! payloads used here.
fn json<T: serde::Serialize>(code: StatusCode, body: &T) -> Response<std::io::Cursor<Vec<u8>>> {
    let bytes = serde_json::to_string(body).unwrap_or_else(|_| "{}".into());
    Response::from_data(bytes)
        .with_status_code(code)
        .with_header(Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap())
        .with_header(
            Header::from_bytes(&b"Access-Control-Allow-Origin"[..], &b"*"[..]).unwrap(),
        )
}
/// Builds a plain-text response (endpoint index, 404 body).
fn text(code: StatusCode, body: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_data(body.to_string()).with_status_code(code)
}
/// 200 + JSON shorthand for the success paths.
fn ok_json<T: serde::Serialize>(body: &T) -> Response<std::io::Cursor<Vec<u8>>> {
    json(StatusCode(200), body)
}
const NOT_FOUND_BODY: &str = "{\"error\":\"not found — GET / for the endpoint index\"}";
/// GET /debug shape: current verbose-logging flag plus the toggle hint.
fn debug_payload() -> serde_json::Value {
    serde_json::json!({
        "debug": crate::app::debug_enabled(),
        "hint": "POST /debug {\"enabled\":true} to toggle verbose logging",
    })
}
/// GET /audio shape: persisted audio settings plus the live subsystem state
/// (downlink/uplink activity, phone mic state, virtual microphone name).
fn audio_payload(core: &AppCore) -> serde_json::Value {
    let s = core.status();
    let settings = core.audio_settings();
    serde_json::json!({
        "settings": settings,
        "audio_stream_active": s.audio_stream_active,
        "mic_stream_active": s.mic_stream_active,
        "phone_mic_state": s.phone_mic_state,
        "phone_mic_detail": s.phone_mic_detail,
        "virtual_mic_name": s.virtual_mic_name,
        "virtual_mic_setup_url": s.virtual_mic_setup_url,
    })
}
/// POST /audio handler: merges a partial audio settings object
/// ({"playback_enabled":bool,"phone_mic_enabled":bool,"quality":"auto|low|
/// medium|high","bandwidth_management":bool,"network_monitor":bool,
/// "capture_endpoint":"<output device id>|\"\" for the system default"}),
/// persists it, and coordinates the phone. 400 on non-JSON or an
/// unsupported value (unknown quality, unlisted device), 500 when the file
/// cannot be saved.
fn audio_set(request: &mut Request, core: &AppCore) -> Response<std::io::Cursor<Vec<u8>>> {
    use serde::Deserialize;
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct AudioPayload {
        playback_enabled: Option<bool>,
        phone_mic_enabled: Option<bool>,
        quality: Option<String>,
        bandwidth_management: Option<bool>,
        network_monitor: Option<bool>,
        capture_endpoint: Option<String>,
    }
    let body = read_body_bytes(request);
    let parsed: AudioPayload = match serde_json::from_slice(&body) {
        Ok(p) => p,
        Err(_) => {
            return json(
                StatusCode(400),
                &serde_json::json!({"error": "body must be JSON like {\"playback_enabled\":true,\"quality\":\"auto\"}"}),
            );
        }
    };
    match core.update_audio_settings(crate::audio_settings::AudioPatch {
        playback_enabled: parsed.playback_enabled,
        phone_mic_enabled: parsed.phone_mic_enabled,
        quality: parsed.quality,
        bandwidth_management: parsed.bandwidth_management,
        network_monitor: parsed.network_monitor,
        capture_endpoint: parsed.capture_endpoint,
    }) {
        Ok(settings) => ok_json(&serde_json::json!({"ok": true, "settings": settings})),
        Err(e @ crate::audio_settings::UpdateError::Invalid(_)) => json(StatusCode(400), &serde_json::json!({"error": e.to_string()})),
        Err(e) => json(StatusCode(500), &serde_json::json!({"error": e.to_string()})),
    }
}
/// POST /audio/vbcable {"action": "download|cancel|open_installer|
/// open_folder|open_website|open_sound_settings|install_finished|
/// restart_later|start_over"}: one explicit VB-CABLE tutorial action.
/// Answers with the resulting setup view; 400 when the action is refused.
fn vbcable_action(request: &mut Request, core: &AppCore) -> Response<std::io::Cursor<Vec<u8>>> {
    #[derive(serde::Deserialize)]
    struct Body {
        action: String,
    }
    let body = read_body_bytes(request);
    let Ok(parsed) = serde_json::from_slice::<Body>(&body) else {
        return json(StatusCode(400), &serde_json::json!({"error": "body must be JSON like {\"action\":\"download\"}"}));
    };
    match core.vbcable_action(&parsed.action) {
        Ok(()) => ok_json(&serde_json::json!({"ok": true, "setup": core.vbcable_view()})),
        Err(e) => json(StatusCode(400), &serde_json::json!({"error": e, "setup": core.vbcable_view()})),
    }
}
/// POST /debug handler: flips verbose logging at runtime from
/// {"enabled":bool}. Takes effect immediately for all debug_log! calls.
/// 400 on non-JSON.
fn set_debug(request: &mut Request) -> Response<std::io::Cursor<Vec<u8>>> {
    use serde::Deserialize;
    #[derive(Deserialize)]
    struct DebugPayload {
        enabled: bool,
    }
    let body = read_body_bytes(request);
    let parsed: DebugPayload = match serde_json::from_slice(&body) {
        Ok(p) => p,
        Err(_) => {
            return json(
                StatusCode(400),
                &serde_json::json!({"error": "body must be JSON like {\"enabled\":true}"}),
            );
        }
    };
    crate::app::set_debug_enabled(parsed.enabled);
    ok_json(&serde_json::json!({
        "ok": true,
        "debug": parsed.enabled,
    }))
}
/// GET /settings/state shape: the settings-plane snapshot from the v2
/// supervisor (status machine, stale flag, and the joined schema+state rows).
fn settings_state(core: &AppCore) -> serde_json::Value {
    let s = core.status();
    serde_json::json!({
        "status": s.settings_status,
        "stale": s.settings_stale,
        "error": s.settings_error,
        "restart_level": s.settings_restart_level,
        "driver_version": s.settings_driver_version,
        "recovered_from_corrupt_settings": s.settings_recovered_from_corrupt,
        "rows": s.settings_rows,
    })
}

/// POST /settings/set {"id": "...", "value": ...}: one v2 set with the
/// driver's authoritative ack. 503 while offline, 400 on schema/parse
/// failures, 200 with the ack otherwise.
fn settings_set_v2(request: &mut Request, core: &AppCore) -> Response<std::io::Cursor<Vec<u8>>> {
    let body = read_body_bytes(request);
    let parsed: Result<(String, serde_json::Value), String> =
        serde_json::from_slice::<serde_json::Value>(&body)
            .map_err(|e| format!("body must be JSON: {e}"))
            .and_then(|doc| {
                let id = doc
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing string id".to_string())?
                    .to_string();
                let value = doc.get("value").cloned().ok_or_else(|| "missing value".to_string())?;
                Ok((id, value))
            });
    let (id, value) = match parsed {
        Ok(v) => v,
        Err(e) => return json(StatusCode(400), &serde_json::json!({"error": e})),
    };
    match core.settings_set_json_blocking(&id, value) {
        Ok(out) => ok_json(&serde_json::json!({
            "ok": true,
            "id": out.id,
            "requested": out.requested,
            "effective": out.effective,
            "pending": out.pending,
            "restart": out.restart,
        })),
        Err(e) => json(StatusCode(503), &serde_json::json!({"error": e})),
    }
}

/// POST /settings/reset: driver-authoritative defaults.
fn settings_reset_v2(core: &AppCore) -> Response<std::io::Cursor<Vec<u8>>> {
    match core.settings_reset_blocking() {
        Ok(out) => ok_json(&serde_json::json!({"ok": true, "pending": out.pending, "restart": out.restart})),
        Err(e) => json(StatusCode(503), &serde_json::json!({"error": e})),
    }
}

/// POST /settings/preset {"name": "potato"}: driver-owned preset.
fn settings_preset_v2(request: &mut Request, core: &AppCore) -> Response<std::io::Cursor<Vec<u8>>> {
    let body = read_body_bytes(request);
    let name = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .and_then(|doc| doc.get("name").and_then(|v| v.as_str()).map(|s| s.to_string()));
    let Some(name) = name else {
        return json(StatusCode(400), &serde_json::json!({"error": "body must be {\"name\":\"potato|balanced|quality\"}"}));
    };
    match core.settings_preset_blocking(&name) {
        Ok(out) => ok_json(&serde_json::json!({"ok": true, "preset": name, "pending": out.pending, "restart": out.restart})),
        Err(e) => json(StatusCode(503), &serde_json::json!({"error": e})),
    }
}

/// GET /settings/profile: exports the driver's portable profile document.
fn settings_export_v2(core: &AppCore) -> Response<std::io::Cursor<Vec<u8>>> {
    match core.settings_export_profile() {
        Ok(profile) => ok_json(&serde_json::json!({"ok": true, "profile": profile})),
        Err(e) => json(StatusCode(503), &serde_json::json!({"error": e})),
    }
}

/// POST /settings/profile: imports a profile document (same shape export
/// returns, in "profile" or bare).
fn settings_import_v2(request: &mut Request, core: &AppCore) -> Response<std::io::Cursor<Vec<u8>>> {
    let body = read_body_bytes(request);
    let parsed: Result<serde_json::Value, String> = serde_json::from_slice::<serde_json::Value>(&body)
        .map_err(|e| format!("body must be JSON: {e}"))
        .and_then(|doc| {
            doc.get("profile").cloned().or(Some(doc)).ok_or_else(|| "missing profile".to_string())
        });
    let profile = match parsed {
        Ok(p) => p,
        Err(e) => return json(StatusCode(400), &serde_json::json!({"error": e})),
    };
    match core.settings_import_profile(profile) {
        Ok(()) => ok_json(&serde_json::json!({"ok": true})),
        Err(e) => json(StatusCode(503), &serde_json::json!({"error": e})),
    }
}

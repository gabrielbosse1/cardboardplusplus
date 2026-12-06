//! Regression coverage for the settings lifecycle: a change must leave Pending
//! only while the driver actually reports it unapplied. The scripted driver
//! speaks the real protocol-v2 frames (ack + changed + state, with `req`
//! correlation) so the production supervisor/client/fold code is exercised.

use cardboard_bridge::app::{AppState, SettingsConnStatus, SharedState};
use cardboard_bridge::net::settings_client::encode_frame;
use cardboard_bridge::net::settings_service::{spawn_on, SettingsCommand};
use serde_json::{json, Value as Json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

const HOT: &str = "hands.enabled";
const STREAM: &str = "stream.width";
const RESTART: &str = "render.width_per_eye";

struct Runtime {
    requested: HashMap<String, Json>,
    effective: HashMap<String, Json>,
    pending: HashMap<String, bool>,
}

struct Config {
    input_profiles: AtomicBool,
    imports: AtomicU64,
    runtime: Mutex<Runtime>,
    fail_apply: AtomicBool,
    delay_ms: AtomicU64,
    reject: AtomicBool,
    detail: Mutex<String>,
    drop_ack: AtomicBool,
    stale_changed: Mutex<Option<Json>>,
    writer: Mutex<Option<TcpStream>>,
}

struct Driver {
    addr: SocketAddr,
    cfg: Arc<Config>,
}

fn defaults() -> Runtime {
    let mut requested = HashMap::new();
    let mut effective = HashMap::new();
    let mut pending = HashMap::new();
    for (id, value) in [
        (HOT, json!(true)),
        (STREAM, json!(1920)),
        (RESTART, json!(960)),
    ] {
        requested.insert(id.to_string(), value.clone());
        effective.insert(id.to_string(), value);
        pending.insert(id.to_string(), false);
    }
    Runtime { requested, effective, pending }
}

fn scripted_driver() -> Driver {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let cfg = Arc::new(Config {
        input_profiles: AtomicBool::new(false),
        imports: AtomicU64::new(0),
        runtime: Mutex::new(defaults()),
        fail_apply: AtomicBool::new(false),
        delay_ms: AtomicU64::new(0),
        reject: AtomicBool::new(false),
        detail: Mutex::new(String::new()),
        drop_ack: AtomicBool::new(false),
        stale_changed: Mutex::new(None),
        writer: Mutex::new(None),
    });
    let cfg_copy = cfg.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let cfg = cfg_copy.clone();
            std::thread::spawn(move || serve(stream, cfg));
        }
    });
    Driver { addr, cfg }
}

fn send(stream: &mut TcpStream, doc: &Json) {
    let _ = stream.write_all(&encode_frame(&doc.to_string()));
}

fn serve(stream: TcpStream, cfg: Arc<Config>) {
    let mut reader = match stream.try_clone() {
        Ok(r) => r,
        Err(_) => return,
    };
    let mut writer = stream;
    *cfg.writer.lock().unwrap() = Some(match writer.try_clone() {
        Ok(w) => w,
        Err(_) => return,
    });
    loop {
        let mut header = [0u8; 4];
        if reader.read_exact(&mut header).is_err() {
            *cfg.writer.lock().unwrap() = None;
            return;
        }
        let len = u32::from_le_bytes(header) as usize;
        if len == 0 || len > 1_048_576 {
            return;
        }
        let mut body = vec![0u8; len];
        if reader.read_exact(&mut body).is_err() {
            return;
        }
        let Ok(doc) = serde_json::from_slice::<Json>(&body) else { continue };
        let req = doc.get("req").and_then(|v| v.as_u64()).unwrap_or(0);
        match doc.get("type").and_then(|v| v.as_str()) {
            Some("hello") => send(
                &mut writer,
                &json!({"type": "hello_reply", "protocol": 2, "ok": true,
                        "driver_version": "pending-test", "schema_version": 1,
                        "recovered_from_corrupt_settings": false}),
            ),
            Some("get_capabilities") => {
                let mut caps=json!({"type": "capabilities", "req": req, "schema_version": 1, "settings": [
                    {"id": HOT, "label": "Hands", "label_pt_br": "Mãos", "type": "bool",
                     "apply_mode": "hot", "recommended": true},
                    {"id": STREAM, "label": "Width", "label_pt_br": "Largura", "type": "int",
                     "apply_mode": "stream_restart", "min": 320, "max": 4096, "step": 16, "recommended": 1920},
                    {"id": RESTART, "label": "Render", "label_pt_br": "Render", "type": "int",
                     "apply_mode": "steamvr_restart", "min": 320, "max": 4096, "step": 16, "recommended": 960},
                ]});
                if cfg.input_profiles.load(Ordering::SeqCst) {
                    for id in ["input.capacitive_sensing","input.full_tracking","input.preset"] {
                        caps["settings"].as_array_mut().unwrap().push(json!({"id":id,"label":id,
                            "type":if id=="input.preset" {"enum"} else {"bool"},
                            "apply_mode":"hot","recommended":if id=="input.preset" {json!("full_hand")} else {json!(false)},
                            "options":[{"value":"full_hand","supported":true},{"value":"glove_index","supported":true},{"value":"custom","supported":true}]}));
                    }
                }
                send(&mut writer,&caps);
            },
            Some("get_state") => {
                let rt = cfg.runtime.lock().unwrap();
                let rows: Vec<Json> = rt.requested.iter()
                    .map(|(id,value)| {
                        json!({"id": id, "requested": value,
                               "effective": rt.effective[id], "pending": rt.pending[id]})
                    })
                    .collect();
                send(&mut writer, &json!({"type": "state", "req": req, "settings": rows}));
            }
            Some("import_profile") => {
                {
                    let mut rt=cfg.runtime.lock().unwrap();
                    for (id,value) in doc["profile"]["settings"].as_object().unwrap() {
                        rt.requested.insert(id.clone(),value.clone());
                        rt.effective.insert(id.clone(),value.clone());rt.pending.insert(id.clone(),false);
                    }
                }
                cfg.imports.fetch_add(1,Ordering::SeqCst);
                send(&mut writer,&json!({"type":"ack","req":req,"id":"*import","pending":false}));
            }
            Some("set") => {
                std::thread::sleep(Duration::from_millis(cfg.delay_ms.load(Ordering::SeqCst)));
                if cfg.reject.load(Ordering::SeqCst) {
                    send(&mut writer, &json!({"type":"error","req":req,"code":"unsupported_value","message":"test setting unsupported"}));
                    continue;
                }
                let id = doc.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let value = doc.get("value").cloned().unwrap_or(Json::Null);
                let (effective, pending, restart, detail);
                {
                    let mut rt = cfg.runtime.lock().unwrap();
                    rt.requested.insert(id.clone(), value.clone());
                    if id.starts_with("render.") || cfg.fail_apply.load(Ordering::SeqCst) {
                        pending = true;
                        effective = rt.effective.get(&id).cloned().unwrap_or(Json::Null);
                        restart = if id.starts_with("render.") { "steamvr" } else { "" };
                        detail = cfg.detail.lock().unwrap().clone();
                    } else {
                        rt.effective.insert(id.clone(), value.clone());
                        pending = false;
                        effective = value.clone();
                        restart = if id.starts_with("stream.") { "stream" } else { "" };
                        detail = String::new();
                    }
                    rt.pending.insert(id.clone(), pending);
                }
                if !cfg.drop_ack.load(Ordering::SeqCst) {
                    let mut ack = json!({"type": "ack", "req": req, "id": id,
                                         "requested": value, "effective": effective.clone(),
                                         "pending": pending, "restart": restart});
                    if !detail.is_empty() {
                        ack["detail"] = json!(detail);
                    }
                    send(&mut writer, &ack);
                    send(&mut writer, &json!({"type": "changed", "req": req, "id": id,
                                              "requested": value, "effective": effective,
                                              "pending": pending}));
                    if let Some(stale) = cfg.stale_changed.lock().unwrap().take() {
                        send(&mut writer, &stale);
                    }
                }
            }
            _ => {}
        }
    }
}

fn fresh_state() -> SharedState {
    Arc::new(Mutex::new(AppState::default()))
}

fn wait_until(mut cond: impl FnMut() -> bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while !cond() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    true
}

fn ready(state: &SharedState) -> bool {
    state.lock().unwrap().settings.status == SettingsConnStatus::Ready
}

fn row(state: &SharedState, id: &str) -> (Json, Json, bool) {
    let s = state.lock().unwrap();
    let r = s
        .settings
        .rows
        .iter()
        .find(|r| r.cap.id == id)
        .expect("row exists");
    (r.requested.clone(), r.effective.clone(), r.pending)
}

fn set(tx: &mpsc::Sender<SettingsCommand>, id: &str, value: Json) -> Result<(), String> {
    let (reply_tx, reply_rx) = mpsc::channel();
    tx.send(SettingsCommand::Set {
        id: id.to_string(),
        value,
        reply: Some(reply_tx),
    })
    .unwrap();
    match reply_rx.recv_timeout(Duration::from_secs(12)) {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(e) => Err(e.to_string()),
    }
}

fn start(driver: &Driver) -> (SharedState, mpsc::Sender<SettingsCommand>) {
    let state = fresh_state();
    let tx = spawn_on(state.clone(), driver.addr.port());
    assert!(wait_until(|| ready(&state), Duration::from_secs(6)), "supervisor never reached ready");
    (state, tx)
}

#[test]
fn successful_hot_and_stream_changes_clear_pending_immediately() {
    let driver = scripted_driver();
    let (state, tx) = start(&driver);

    assert!(set(&tx, HOT, json!(false)).is_ok());
    assert_eq!(row(&state, HOT), (json!(false), json!(false), false));

    assert!(set(&tx, STREAM, json!(2560)).is_ok());
    assert_eq!(row(&state, STREAM), (json!(2560), json!(2560), false));
    assert_eq!(state.lock().unwrap().settings.restart_level, "stream");
}

#[test]
fn rapid_changes_settle_on_the_last_value_without_sticking_pending() {
    let driver = scripted_driver();
    let (state, tx) = start(&driver);

    for width in [1984, 2048, 2112, 2176] {
        tx.send(SettingsCommand::Set {
            id: STREAM.to_string(),
            value: json!(width),
            reply: None,
        })
        .unwrap();
    }
    assert!(
        wait_until(|| row(&state, STREAM) == (json!(2176), json!(2176), false), Duration::from_secs(8)),
        "rapid changes settled on {:?}",
        row(&state, STREAM)
    );
}

#[test]
fn failed_apply_is_reported_as_failure_and_clears_on_the_next_success() {
    let driver = scripted_driver();
    let (state, tx) = start(&driver);

    driver.cfg.fail_apply.store(true, Ordering::SeqCst);
    *driver.cfg.detail.lock().unwrap() = "encoder rebuild failed".to_string();
    assert!(set(&tx, STREAM, json!(1280)).is_ok());
    assert_eq!(row(&state, STREAM), (json!(1280), json!(1920), true));
    let last = state.lock().unwrap().settings.last_result.clone().expect("result reported");
    assert!(!last.ok, "a failed apply must not be reported as success");
    assert!(last.text.contains("encoder rebuild failed"), "detail reaches the UI note: {}", last.text);

    driver.cfg.fail_apply.store(false, Ordering::SeqCst);
    assert!(set(&tx, STREAM, json!(1280)).is_ok());
    assert_eq!(row(&state, STREAM), (json!(1280), json!(1280), false));
    assert!(state.lock().unwrap().settings.last_result.as_ref().unwrap().ok);
}

#[test]
fn restart_required_setting_stays_pending_until_a_driver_reload_is_observed() {
    let driver = scripted_driver();
    let (state, tx) = start(&driver);

    assert!(set(&tx, RESTART, json!(1024)).is_ok());
    assert_eq!(row(&state, RESTART), (json!(1024), json!(960), true));
    assert_eq!(state.lock().unwrap().settings.restart_level, "steamvr");
    assert!(
        state.lock().unwrap().settings.last_result.as_ref().unwrap().ok,
        "restart-pending is a successful request, not a failed apply"
    );
    // A reconnect that still reports the old effective value must not clear it.
    tx.send(SettingsCommand::Set {
        id: HOT.to_string(),
        value: json!(false),
        reply: None,
    })
    .unwrap();
    assert!(wait_until(|| row(&state, HOT) == (json!(false), json!(false), false), Duration::from_secs(4)));
    assert_eq!(row(&state, RESTART), (json!(1024), json!(960), true), "unrelated change keeps restart pending");

    // Simulate SteamVR restarting the driver: effective now matches requested.
    {
        let mut rt = driver.cfg.runtime.lock().unwrap();
        rt.effective.insert(RESTART.to_string(), json!(1024));
        rt.pending.insert(RESTART.to_string(), false);
    }
    if let Some(mut w) = driver.cfg.writer.lock().unwrap().take() {
        let _ = w.shutdown(std::net::Shutdown::Both);
    }
    assert!(
        wait_until(|| row(&state, RESTART) == (json!(1024), json!(1024), false), Duration::from_secs(10)),
        "restart-pending row never cleared after reload: {:?}",
        row(&state, RESTART)
    );
}

#[test]
fn stale_broadcast_cannot_resurrect_pending_after_a_newer_ack() {
    let driver = scripted_driver();
    let (state, tx) = start(&driver);

    *driver.cfg.stale_changed.lock().unwrap() = Some(json!({
        "type": "changed", "req": 1, "id": STREAM,
        "requested": 1920, "effective": 1920, "pending": true,
    }));
    assert!(set(&tx, STREAM, json!(2560)).is_ok());
    assert!(
        wait_until(|| row(&state, STREAM) == (json!(2560), json!(2560), false), Duration::from_secs(4)),
        "stale broadcast overrode the ack: {:?}",
        row(&state, STREAM)
    );
    // Give the delayed fold a moment to prove it stays clear.
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(row(&state, STREAM), (json!(2560), json!(2560), false));
}

#[test]
fn configured_value_diverging_from_runtime_is_reported_without_a_pending_flag() {
    let driver = scripted_driver();
    let (state, tx) = start(&driver);
    // Mimic a driver that sanitizes a requested value: requested changes,
    // effective stays at the old value, but the change WAS applied (pending=false).
    {
        let mut rt = driver.cfg.runtime.lock().unwrap();
        rt.requested.insert(STREAM.to_string(), json!(1920));
        rt.effective.insert(STREAM.to_string(), json!(1888));
        rt.pending.insert(STREAM.to_string(), false);
    }
    if let Some(mut w) = driver.cfg.writer.lock().unwrap().take() {
        let _ = w.shutdown(std::net::Shutdown::Both);
    }
    assert!(
        wait_until(|| row(&state, STREAM) == (json!(1920), json!(1888), false), Duration::from_secs(10)),
        "divergent configured/runtime values must be preserved: {:?}",
        row(&state, STREAM)
    );
}

#[test]
fn missing_ack_is_reported_and_authoritative_state_reconciles_the_row() {
    let driver = scripted_driver();
    let (state, tx) = start(&driver);

    driver.cfg.drop_ack.store(true, Ordering::SeqCst);
    let result = set(&tx, STREAM, json!(2304));
    assert!(result.is_err(), "a missing ack must surface as a failure");
    let last = state.lock().unwrap().settings.last_result.clone().expect("failure noted");
    assert!(!last.ok);
    assert!(
        wait_until(|| row(&state, STREAM) == (json!(2304), json!(2304), false), Duration::from_secs(6)),
        "state refresh after a lost ack never reconciled: {:?}",
        row(&state, STREAM)
    );
    // And the row survives a reconnect without recreating a pending state.
    driver.cfg.drop_ack.store(false, Ordering::SeqCst);
    if let Some(mut w) = driver.cfg.writer.lock().unwrap().take() {
        let _ = w.shutdown(std::net::Shutdown::Both);
    }
    assert!(wait_until(|| ready(&state) && !state.lock().unwrap().settings.stale, Duration::from_secs(10)));
    assert_eq!(row(&state, STREAM), (json!(2304), json!(2304), false));
}


fn ui_set(state:&SharedState, tx:&mpsc::Sender<SettingsCommand>, id:&str, value:Json) {
    cardboard_bridge::net::settings_service::enqueue_ui_edit(state,tx,id,value).unwrap();
}
fn visible(state:&SharedState,id:&str)->(String,bool) {
    let s=state.lock().unwrap();
    let snap=cardboard_bridge::core::StatusSnapshot::from(&*s);
    let row=snap.settings_rows.iter().find(|r|r.id==id).unwrap();
    (row.value_text.clone(),row.pending)
}

#[test]
fn rapid_ui_edits_survive_older_acks_unrelated_updates_and_reconnect() {
    let driver=scripted_driver();let (state,tx)=start(&driver);
    driver.cfg.delay_ms.store(150,Ordering::SeqCst);
    ui_set(&state,&tx,STREAM,json!(2048));
    ui_set(&state,&tx,HOT,json!(false));
    ui_set(&state,&tx,STREAM,json!(2304));
    assert_eq!(visible(&state,STREAM),("2304".into(),true));
    let deadline=Instant::now()+Duration::from_secs(6);
    while !state.lock().unwrap().settings.edits.is_empty() {
        assert!(Instant::now()<deadline,"queued edits did not retire");
        assert_eq!(visible(&state,STREAM).0,"2304","older ack replaced newer UI intent");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(row(&state,STREAM),(json!(2304),json!(2304),false));
    assert_eq!(visible(&state,HOT),("off".into(),false));
    if let Some(w)=driver.cfg.writer.lock().unwrap().take() {let _=w.shutdown(std::net::Shutdown::Both);}
    assert!(wait_until(||ready(&state)&&!state.lock().unwrap().settings.stale,Duration::from_secs(10)));
    assert_eq!(visible(&state,STREAM),("2304".into(),false));
}

#[test]
fn rejected_ui_edit_reports_error_and_retires_only_its_revision() {
    let driver=scripted_driver();let (state,tx)=start(&driver);
    driver.cfg.reject.store(true,Ordering::SeqCst);
    ui_set(&state,&tx,STREAM,json!(2304));
    assert!(wait_until(||state.lock().unwrap().settings.edits.is_empty(),Duration::from_secs(6)));
    let s=state.lock().unwrap();let result=s.settings.last_result.as_ref().unwrap();
    assert!(!result.ok);assert!(result.text.contains("unsupported"));drop(s);
    assert_eq!(visible(&state,STREAM),("1920".into(),false));
}

#[test]
fn old_completion_never_clears_newer_intent_even_for_same_value() {
    let state=fresh_state();
    state.lock().unwrap().settings.edits.insert(STREAM.into(),(2,json!(2304)));
    cardboard_bridge::net::settings_service::finish_ui_edit(&state,STREAM,1);
    assert_eq!(state.lock().unwrap().settings.edits[STREAM].0,2);
    cardboard_bridge::net::settings_service::finish_ui_edit(&state,STREAM,2);
    assert!(state.lock().unwrap().settings.edits.is_empty());
}

#[test]
fn simultaneous_ui_callers_persist_in_revision_order() {
    let driver=scripted_driver();let (state,tx)=start(&driver);
    driver.cfg.delay_ms.store(150,Ordering::SeqCst);
    let barrier=Arc::new(std::sync::Barrier::new(2));
    let mut threads=Vec::new();
    for value in [2048,2304] {
        let state=state.clone();let tx=tx.clone();let barrier=barrier.clone();
        threads.push(std::thread::spawn(move||{barrier.wait();ui_set(&state,&tx,STREAM,json!(value));}));
    }
    for t in threads {t.join().unwrap();}
    let latest=visible(&state,STREAM).0;
    assert!(wait_until(||state.lock().unwrap().settings.edits.is_empty(),Duration::from_secs(6)));
    assert_eq!(visible(&state,STREAM).0,latest);
    assert_eq!(row(&state,STREAM).0.to_string(),latest);
}

#[test]
fn input_profile_sync_respects_direct_edits_reconnect_and_explicit_reapply() {
    let driver=scripted_driver();driver.cfg.input_profiles.store(true,Ordering::SeqCst);
    let (state,tx)=start(&driver);
    assert!(wait_until(||driver.cfg.imports.load(Ordering::SeqCst)==1,Duration::from_secs(6)));
    set(&tx,"input.full_tracking",json!(false)).unwrap();
    // At least one 2s reconciliation tick: old code would re-import here.
    std::thread::sleep(Duration::from_millis(2300));
    assert_eq!(row(&state,"input.full_tracking").0,json!(false));
    assert_eq!(driver.cfg.imports.load(Ordering::SeqCst),1);
    if let Some(w)=driver.cfg.writer.lock().unwrap().take() {let _=w.shutdown(std::net::Shutdown::Both);}
    std::thread::sleep(Duration::from_secs(3));
    assert!(wait_until(||ready(&state)&&!state.lock().unwrap().settings.stale,Duration::from_secs(8)));
    assert_eq!(driver.cfg.imports.load(Ordering::SeqCst),1,"reconnect must not invent new profile intent");
    assert_eq!(row(&state,"input.full_tracking").0,json!(false));
    state.lock().unwrap().input_profile_revision+=1; // explicit Apply of same preset
    assert!(wait_until(||driver.cfg.imports.load(Ordering::SeqCst)==2,Duration::from_secs(6)));
    assert!(wait_until(||row(&state,"input.full_tracking").0==json!(true),Duration::from_secs(2)));
    state.lock().unwrap().gestures=cardboard_bridge::gestures::builtin_preset("glove_index").unwrap();
    assert!(wait_until(||row(&state,"input.preset").0==json!("glove_index"),Duration::from_secs(6)));
}

//! UI regression tests for Controller Mode.
//!
//! No Slint compiler is available in the bridge's test environment (the Slint
//! runtime is not compiled here), so these are static checks over the `.slint`
//! sources plus the Rust wiring. They are deliberately structural: they pin the
//! properties the page reads, the callbacks it fires, and the invariants that a
//! hand-written UI drifts away from first (both modes stay reachable, the tester
//! never invents an input, localisation stays complete).

use std::fs;
use std::path::{Path, PathBuf};

/// Reads a source file with LF line endings. A Windows checkout converts them
/// to CRLF, which would silently stop every multi-line literal in this suite
/// from matching.
fn read_lf(path: impl AsRef<Path>) -> String {
    let path = path.as_ref();
    fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
        .replace("\r\n", "\n")
}

/// The text of one function, from its signature to the brace that closes its
/// root block. Searching for a newline-brace-newline is not enough: a body can
/// contain nested blocks, and slicing to the next `fn` runs past the function
/// into whatever follows it.
fn function_body(source: &str, signature: &str) -> String {
    let start = source
        .find(signature)
        .unwrap_or_else(|| panic!("{signature} not found"));
    let mut depth = 0i32;
    for (index, ch) in source[start..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return source[start..start + index].to_string();
                }
            }
            _ => {}
        }
    }
    panic!("{signature} has an unbalanced body");
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn ui_dir() -> PathBuf {
    repo_root().join("bridge/crates/cardboard-bridge/ui")
}

/// Every `.rs` file under `dir`, for the "declared once" checks.
fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    out
}

fn read(name: &str) -> String {
    read_lf(ui_dir().join(name))
}

#[test]
fn the_mode_switch_is_present_and_names_both_modes() {
    let controls = read("controls_page.slint");
    let state = read("state.slint");
    let i18n = read("i18n.slint");

    assert!(
        state.contains("in-out property <int> input-controller-mode: 0"),
        "the mode lives in shared state so every page can read it"
    );
    assert!(state.contains("callback set-controller-mode(int)"));
    assert!(controls.contains("set-controller-mode(0)"), "hand tracking reachable");
    assert!(controls.contains("set-controller-mode(1)"), "gamepad reachable");
    assert!(i18n.contains("pad-mode-hand"));
    assert!(i18n.contains("pad-mode-gamepad"));
}

#[test]
fn switching_modes_shows_exactly_one_mode_body() {
    let controls = read("controls_page.slint");
    // Both bodies are guarded, and the guards are complementary: an unguarded
    // body would leave the hand diagram visible inside gamepad mode.
    assert!(controls.contains("if BridgeState.input-controller-mode == 0 : SectionHeader"));
    assert!(controls.contains("if BridgeState.input-controller-mode == 0 : VerticalLayout"));
    assert!(controls.contains("if BridgeState.input-controller-mode == 1 : GamepadPage"));
    // The hand page keeps everything it had: the diagram, both binding columns
    // and the preset toolbar are inside the guarded block, not deleted.
    for kept in [
        "KnucklesPairDiagram",
        "HandBindingsColumn {\n                            hand: 0",
        "HandBindingsColumn {\n                            hand: 1",
        "input-preset-options",
        "DisclosureHeader { title:I18n.joystick-title",
    ] {
        assert!(controls.contains(kept), "hand tracking lost `{kept}`");
    }
}

#[test]
fn the_tester_renders_only_inputs_the_device_reported() {
    let page = read("gamepad_page.slint");
    // The illustration iterates the bridge-built region list. It must never
    // hardcode a button: a pad without paddles would show paddles.
    assert!(page.contains("for region in root.regions : PadControl"));
    assert!(page.contains("in property <[PadRegionItem]> regions"));
    // No literal input names in the component tree: labels come from the model.
    for forbidden in ["\"LB\"", "\"RB\"", "\"Guide\"", "\"Start\"", "\"Back\""] {
        assert!(
            !page.contains(forbidden),
            "the tester must not hardcode the control label {forbidden}"
        );
    }
    // The visual state must distinguish bound, live and selected.
    assert!(page.contains("region.bound-rows > 0"));
    assert!(page.contains("region.active"));
    assert!(page.contains("region.selected"));
}

#[test]
fn the_ui_never_reads_a_raw_os_input_api() {
    // The page talks to BridgeState only. Device discovery, evdev and XInput
    // stay behind it, so a platform detail cannot leak into the layout.
    let page = read("gamepad_page.slint");
    for forbidden in ["evdev", "XInput", "InputDevice", "/dev/input", "ioctl", "vendor-id"] {
        assert!(
            !page.contains(forbidden),
            "the gamepad page must not mention `{forbidden}`"
        );
    }
    for required in ["BridgeState.pad-regions", "BridgeState.pad-rows", "BridgeState.pad-devices"] {
        assert!(page.contains(required), "missing model binding {required}");
    }
}

#[test]
fn every_gamepad_callback_is_declared_and_registered() {
    let state = read("state.slint");
    let page = read("gamepad_page.slint");
    let controls = read("controls_page.slint");
    let main = read_lf(repo_root().join("bridge/crates/cardboard-bridge/src/main.rs"));

    let callbacks = [
        "callback pad-hover(int, int, int)",
        "callback pad-listen-start(int)",
        "callback pad-listen-accept()",
        "callback pad-listen-cancel()",
        "callback pad-unbind-row(int)",
        "callback pad-reset-row(int)",
        "callback pad-reset-all()",
        "callback pad-select-device(string)",
        "callback pad-row-options(int, int, int, bool, int, int)",
        "callback set-controller-mode(int)",
        "callback pad-hand-changed(int)",
    ];
    for cb in callbacks {
        assert!(state.contains(cb), "state.slint must declare `{cb}`");
        let name = cb
            .trim_start_matches("callback ")
            .split('(')
            .next()
            .expect("callback name")
            .replace('-', "_");
        let handler = format!("on_{name}(");
        assert!(
            main.contains(&handler),
            "main.rs must register `on_{name}` for `{cb}`"
        );
    }
    // Pure callbacks read models, so they are registered but never pushed.
    for pure in [
        "pure callback pad-conflict-target(int) -> bool",
        "pure callback pad-region-for(int, int) -> PadRegionItem",
        "pure callback pad-row-for(int) -> PadRowItem",
    ] {
        assert!(state.contains(pure), "state.slint must declare `{pure}`");
    }
    for handler in ["on_pad_conflict_target(", "on_pad_region_for(", "on_pad_row_for("] {
        assert!(main.contains(handler), "main.rs must register {handler}");
    }
    // The page fires each one, so no handler is dead wiring.
    for fired in [
        "BridgeState.pad-hover(",
        "BridgeState.pad-listen-start(",
        "BridgeState.pad-listen-accept()",
        "BridgeState.pad-listen-cancel()",
        "BridgeState.pad-unbind-row(",
        "BridgeState.pad-reset-row(",
        "BridgeState.pad-reset-all()",
        "BridgeState.pad-select-device(",
        "BridgeState.pad-row-options(",
        "BridgeState.pad-hand-changed(",
        "BridgeState.set-controller-mode(",
    ] {
        // The mode switch itself lives on the Controls page, which owns it.
        let haystack = if fired.contains("set-controller-mode") { &controls } else { &page };
        assert!(
            haystack.contains(fired) || haystack.contains(&fired.replace("BridgeState.", "")),
            "nothing fires {fired}"
        );
    }
}

#[test]
fn the_page_is_localised_in_english_and_portuguese() {
    let i18n = read("i18n.slint");
    // Each user-visible string is one property with both locales chosen in
    // place, so a missing translation is a missing property, not a silent
    // English fallback.
    let keys = [
        "pad-mode-title",
        "pad-mode-hand",
        "pad-mode-gamepad",
        "pad-mode-hint",
        "pad-title",
        "pad-subtitle",
        "pad-no-device",
        "pad-device-list",
        "pad-active",
        "pad-source-pc",
        "pad-source-phone",
        "pad-conn-usb",
        "pad-conn-bluetooth",
        "pad-hand-label",
        "pad-hand-left",
        "pad-hand-right",
        "pad-hand-both",
        "pad-tester-title",
        "pad-tester-hint",
        "pad-bindings-title",
        "pad-col-input",
        "pad-col-target",
        "pad-col-value",
        "pad-unbound",
        "pad-bind",
        "pad-unbind",
        "pad-reset",
        "pad-reset-all",
        "pad-listen",
        "pad-listen-hint",
        "pad-listen-waiting",
        "pad-listen-candidate",
        "pad-listen-confirm",
        "pad-listen-cancel",
        "pad-listen-timeout",
        "pad-listen-lost",
        "pad-listen-taken",
        "pad-listen-ambiguous",
        "pad-notice-disconnected",
        "pad-cleared",
        "pad-conflict",
        "pad-curve",
        "pad-curve-linear",
        "pad-curve-smooth",
        "pad-curve-aggressive",
        "pad-threshold",
        "pad-gain",
        "pad-mode-analog",
        "pad-mode-digital",
        "pad-invert",
        "pad-family-xbox",
        "pad-family-playstation",
        "pad-family-switch",
        "pad-family-generic",
        "pad-value-active",
        "pad-value-idle",
        "pad-type-button",
        "pad-type-axis",
        "pad-drives",
        "pad-nothing-bound",
    ];
    for key in keys {
        let line = format!("out property <string> {key}:");
        assert!(i18n.contains(&line), "missing i18n key `{key}`");
        if key != "pad-family-xbox" && key != "pad-family-playstation" {
            // Both locales present on the same line.
            let full = i18n
                .lines()
                .find(|l| l.contains(&line))
                .expect("key line");
            assert!(full.contains("root.pt"), "`{key}` has no pt-BR variant");
        }
    }
}

#[test]
fn the_page_only_names_layout_properties_that_exist() {
    // Caught by the real Slint compiler, twice: layouts take `alignment` for
    // the cross axis (`vertical-alignment` is a Text property), and the
    // built-in layouts are language built-ins, not `std-widgets` exports.
    let page = read("gamepad_page.slint");
    assert!(
        !page.contains("import { VerticalLayout"),
        "VerticalLayout/HorizontalLayout are built-ins and cannot be imported"
    );
    // A `vertical-alignment` is only legal inside a Text. Walk the enclosing
    // elements for each occurrence and require a Text owner.
    let lines: Vec<&str> = page.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        if !line.contains("vertical-alignment") {
            continue;
        }
        if line.contains("Text {") {
            continue;
        }
        let mut owner_is_text = false;
        for prev in lines[..i].iter().rev() {
            let t = prev.trim();
            if t.starts_with("Text {") || t.starts_with("Text{") {
                owner_is_text = true;
                break;
            }
            if t.ends_with('}') {
                break;
            }
        }
        assert!(
            owner_is_text,
            "line {}: vertical-alignment outside a Text: {line}",
            i + 1
        );
    }
    // Struct types come from state.slint, and importing the global alone does
    // not bring them into scope.
    assert!(page.contains("PadRegionItem, PadRowItem"));
}

#[test]
fn the_page_uses_shared_tokens_and_widgets() {
    let page = read("gamepad_page.slint");
    // Themes: colours come from tokens, so light and dark both work without a
    // second component tree.
    assert!(page.contains("import { Theme } from \"tokens.slint\";"));
    for token in ["Theme.surface", "Theme.border", "Theme.text-primary", "Theme.accent", "Theme.warn"] {
        assert!(page.contains(token), "missing token usage {token}");
    }
    // No literal colours: a hardcoded hex value is how a dark-only component
    // sneaks in.
    assert!(
        !page.contains("#0") && !page.contains("#F") && !page.contains("#f"),
        "the gamepad page must not hardcode a colour"
    );
    // Shared widgets keep spacing, focus rings and accessibility consistent.
    for widget in ["SectionHeader", "InlineBanner", "ActionButton", "SegmentedTrack", "StateTag", "Divider"] {
        assert!(page.contains(widget), "missing shared widget {widget}");
    }
    // Status and errors are banners, never a modal the user must dismiss.
    assert!(!page.contains("PopupWindow"));
    assert!(page.contains("InlineBanner"));
}

#[test]
fn the_periodic_push_does_not_fight_the_page_over_open_controls() {
    // `pad-editing-target` is clicked by the user; a poller that wrote it every
    // tick would collapse the inline controls immediately. It must be absent
    // from the push function, which is the only periodic writer.
    let main = read_lf(repo_root().join("bridge/crates/cardboard-bridge/src/main.rs"));
    let body = function_body(&main, "fn push_pad_state(");
    assert!(
        !body.contains("pad_editing_target"),
        "the poller must not overwrite the page-owned edit selection"
    );
    // No lock is taken while the pure callbacks run: they read pushed models.
    let pure = function_body(&main, "fn register_pad_pure_callbacks(");
    assert!(
        !pure.contains("core."),
        "pure callbacks must not touch AppCore from inside the layout pass"
    );
}

#[test]
fn the_binding_rows_show_the_same_value_the_driver_receives() {
    let page = read("gamepad_page.slint");
    // A live percentage per row, sourced from the mapper's post-binding value.
    assert!(page.contains("Math.round(binding.value * 100)"));
    // `row` is a built-in Rectangle property, so the component's own property
    // cannot take that name.
    assert!(page.contains("in property <PadRowItem> binding"));
    // Listen for input is reachable from the row it applies to.
    assert!(page.contains("root.listen()"));
    // Conflicts are visible on the row itself.
    assert!(page.contains("border-color: conflict ? Theme.warn"));
}

#[test]
fn the_gamepad_binding_file_is_separate_from_the_hand_one() {
    let paths = fs::read_to_string(
        repo_root().join("bridge/crates/bridge-core/src/paths.rs"),
    )
    .expect("read paths.rs");
    assert!(paths.contains("gamepad_bindings.json"));
    assert!(paths.contains("gesture_bindings.json"));
    // Two files, so a mode switch cannot rewrite the other mode's mapping.
    // The loader names the file exactly once, in paths.rs: a second literal is
    // how the two modes' configurations start overwriting each other.
    let mut hits = Vec::new();
    for entry in walk(&repo_root().join("bridge/crates/cardboard-bridge/src")) {
        let text = fs::read_to_string(&entry).unwrap_or_default();
        if text.contains("gamepad_bindings.json") {
            hits.push(entry);
        }
    }
    assert!(
        hits.is_empty(),
        "the gamepad path belongs in paths.rs, not inlined in {hits:?}"
    );
}

#[test]
fn the_ui_model_matches_the_properties_the_page_reads() {
    // Every field the page reads off a struct must exist in state.slint, or the
    // Slint compiler would reject the page at build time.
    let state = read("state.slint");
    let page = read("gamepad_page.slint");
    let struct_fields: [(&str, &[&str]); 3] = [
        ("PadRowItem", &["target", "source-kind", "source-id", "direction", "mode", "deadzone", "threshold", "invert", "gain", "curve", "value", "label", "target-label", "bound"]),
        ("PadRegionItem", &["input-kind", "input-id", "direction", "x", "y", "w", "h", "travel", "label", "bound-rows", "value", "active", "selected"]),
        ("PadDeviceItem", &["key", "name", "family", "connection", "source", "connected", "active", "button-count", "axis-count"]),
    ];
    for (name, fields) in struct_fields {
        let start = state
            .find(&format!("export struct {name}"))
            .unwrap_or_else(|| panic!("state.slint declares {name}"));
        let end = state[start..].find('}').expect("struct body") + start;
        let body = &state[start..end];
        for field in fields {
            assert!(
                body.contains(&format!("    {field}:")),
                "{name} is missing `{field}`"
            );
        }
    }
    // The page must not build an English sentence from bridge-owned text: the
    // two bridge-driven strings are codes/flags the page localises itself.
    assert!(state.contains("in-out property <int> pad-listen-state: 0;"));
    assert!(state.contains("in-out property <bool> pad-notice: false;"));
    assert!(page.contains("I18n.pad-listen-waiting"));
    assert!(page.contains("I18n.pad-notice-disconnected"));
    // And the page reads a representative slice of each.
    for read_field in ["binding.target-label", "region.bound-rows", "device.button-count"] {
        assert!(page.contains(read_field), "the page never reads {read_field}");
    }
}

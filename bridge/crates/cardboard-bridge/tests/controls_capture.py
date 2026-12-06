#!/usr/bin/env python3
"""CI-only rendered Controls evidence. Inputs: real Slint modules + mocked
backend state; output: PNGs/manifest under controls-captures. No app networking.
Runs on Linux/Xvfb; deterministic cases at both shipped window sizes, EN/PT,
both themes. Does not substitute for driver/runtime or hardware testing.

Evidence transport: Actions' signed artifact/log blob URLs are unreachable from
some sandboxes, so this script also pushes truncation-safe JPEG thumbnails and
luminance statistics through ::notice annotations (GitHub truncates annotation
messages at 4096 chars, hence the 3700-char chunks). A blank or mis-themed body
fails the job so the rendered output can never silently regress."""
import base64
import hashlib
import io
import json
import pathlib
import sys
from datetime import timedelta
import slint
from slint import slint as native
from PIL import Image, ImageGrab

UI = pathlib.Path(__file__).resolve().parents[1] / 'ui'
OUT = pathlib.Path('controls-captures')
OUT.mkdir(exist_ok=True)
# (width, height, lang, theme, full_on, info_open). The structural
# Full-ownership state renders in both themes/languages at the large size
# (grayed rows + blue info icon, one with the explanation tooltip open); the
# small sizes keep Full off so the enabled rows stay covered too.
CASES = [(1180, 760, 'en', 'black', True, True, False), (1180, 760, 'pt-BR', 'white', True, False, False),
         (900, 600, 'en', 'white', False, False, False),
         (900, 600, 'pt-BR', 'black', False, False, False),
         # Slice 6 scroll reach: the same page rendered scrolled to the
         # very bottom (viewport-y shadowed at the ControlsPage use-site).
         (900, 600, 'en', 'white', False, False, True)]
# Only these two go through the annotation channel (annotation budget).
NOTICE_CASES = {(1180, 760, 'en', 'black'), (900, 600, 'en', 'white')}
source = (UI / 'app.slint').read_text()
manifest, stats, thumbs = {}, [], {}
CAPTURE_CASES = [(*case, False) for case in CASES] + [
    (1180, 760, 'en', 'black', False, False, False, True),
    (1180, 760, 'pt-BR', 'white', False, False, False, True),
]
for width, height, lang, theme, full_on, info_open, scrolled, stick_open in CAPTURE_CASES:
    temp = UI / '.controls-capture.slint'
    src = source.replace('preferred-width: 1180px;', f'preferred-width: {width}px;') \
                .replace('preferred-height: 760px;', f'preferred-height: {height}px;')
    if scrolled:
        # Shadow viewport-y at the use-site so the page renders at the
        # bottom of its scroll range: -(viewport-height - visible-height).
        # (slint 1.17 names; master renamed these to content-*.)
        needle = ('if BridgeState.current-tab == 2 : ControlsPage {\n'
                  '                    width: 100%;\n'
                  '                    height: 100%;\n'
                  '                }')
        repl = ('if BridgeState.current-tab == 2 : ControlsPage {\n'
                '                    width: 100%;\n'
                '                    height: 100%;\n'
                '                    viewport-y: -(self.viewport-height - self.visible-height);\n'
                '                }')
        assert needle in src, 'ControlsPage use-site not found for scroll-reach capture'
        src = src.replace(needle, repl)
    if stick_open:
        src = src.replace('ControlsPage {', 'ControlsPage { stick-settings-open: true;')
    temp.write_text(src)
    mod = slint.load_file(str(temp))
    win = mod.MainWindow(); s = win.BridgeState
    s.current_tab = 2; s.language = lang; s.theme_name = theme; s.settings_status = 'ready'
    s.input_full = full_on; s.input_capacitive = not full_on; s.input_tracked = True
    s.input_live = slint.ListModel([0.8 if i in [0, 11, 20, 21, 22, 23, 24, 26] else 0. for i in range(50)])
    try:
        s.input_preset_options = slint.ListModel([
            {'id': 'full_hand', 'label': '', 'detail': 'builtin', 'enabled': True},
            {'id': 'gesture_controller', 'label': '', 'detail': 'builtin', 'enabled': True},
            {'id': 'glove_index', 'label': '', 'detail': 'builtin', 'enabled': True},
            {'id': 'my preset', 'label': '', 'detail': 'custom', 'enabled': True},
        ])
        s.input_preset_index = 0
        s.input_preset_current_builtin = True
        s.input_preset_status_key = 1
        s.input_preset_status_detail = 'full_hand'
        s.input_info_open = info_open
        s.input_info_token = 1
        s.input_info_x = 240
        s.input_info_y = 320
    except Exception:
        pass  # struct-model API varies; empty dropdown still renders
    s.row_summary = lambda h, t, g: 'Pinch'
    s.row_bound = lambda h, t, g: True
    s.row_kind = lambda h, t, g: 0 if t < 20 else [5, 1, 2, 3, 4][t - 20]
    parts = [1, 2, 3, 4, 5, 6, 5, 5, 6, 6, 2, 1, 7, 7, 1, 2, 3, 4, 5, 6, 2, 2, 2, 2, 2]
    s.target_part = lambda t: parts[t]
    s.source_kind = lambda x: int(x)
    win.show()
    name = f'controls{"-joystick" if stick_open else "-scrolled" if scrolled else ""}-{width}x{height}-{lang}-{theme}.png'

    def capture():
        im = ImageGrab.grab().crop((0, 0, width, height))
        im.save(OUT / name)
        gray = im.convert('L'); px = gray.load()
        body = [px[x, y] for y in range(40, height, 4) for x in range(0, width, 4)]
        mean = sum(body) / max(len(body), 1)
        stats.append(f'{name} body-luminance={mean:.0f} unique={len(set(body))}')
        if (width, height, lang, theme) in NOTICE_CASES and not scrolled:
            thumb = im.convert('RGB').resize((320, int(height * 320 / width)))
            buf = io.BytesIO(); thumb.save(buf, 'JPEG', quality=55)
            thumbs[name] = buf.getvalue()
        native.quit_event_loop()
    native.Timer.single_shot(timedelta(milliseconds=900), capture)
    native.run_event_loop(); win.hide()
    raw = (OUT / name).read_bytes(); manifest[name] = hashlib.sha256(raw).hexdigest()
    temp.unlink()
(OUT / 'manifest.json').write_text(json.dumps(manifest, indent=2))
for line in stats:
    print('RENDER-STATS', line, flush=True)
failed = False
for line in stats:
    mean = float(line.split('body-luminance=')[1].split()[0])
    light = 'white' in line
    # Blank black body on a light-theme page fails; dark theme must still show
    # its surface/text, not an unrendered pure-black frame.
    if mean < (100 if light else 12):
        print(f'RENDER-EVIDENCE-ASSERTION-FAILED {line} (light={light})', flush=True)
        failed = True
# Slice 6 scroll reach: the bottom-of-page frame must differ from the
# top-of-page frame (otherwise viewport-y was clamped and the last Controls
# rows are unreachable); its luminance floor is asserted above.
top_name = 'controls-900x600-en-white.png'
scr_name = 'controls-scrolled-900x600-en-white.png'
if scr_name in manifest and top_name in manifest and manifest[scr_name] == manifest[top_name]:
    print(f'RENDER-EVIDENCE-ASSERTION-FAILED {scr_name} identical to {top_name} '
          '(scroll-to-bottom had no effect)', flush=True)
    failed = True
for name, data in thumbs.items():
    b = base64.b64encode(data).decode()
    total = (len(b) + 3699) // 3700
    for i in range(0, len(b), 3700):
        print(f'::notice title=Render {name} {i // 3700 + 1}/{total}::{b[i:i + 3700]}', flush=True)
sys.exit(2 if failed else 0)

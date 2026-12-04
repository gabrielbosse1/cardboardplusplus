#!/usr/bin/env python3
"""CI-only rendered Controls evidence. Inputs: real Slint modules + mocked
backend state; output: PNGs/manifest under controls-captures. No app networking.
Runs on Linux/Xvfb; deterministic cases at both shipped window sizes, EN/PT,
both themes. Does not substitute for driver/runtime or hardware testing."""
import base64
import hashlib
import json
import pathlib
from datetime import timedelta
import slint
from slint import slint as native
from PIL import ImageGrab

UI = pathlib.Path(__file__).resolve().parents[1] / 'ui'
OUT = pathlib.Path('controls-captures')
OUT.mkdir(exist_ok=True)
source = (UI/'app.slint').read_text()
manifest = {}
for width,height,lang,theme in [(1180,760,'en','black'), (1180,760,'pt-BR','white'), (900,600,'en','white'), (900,600,'pt-BR','black')]:
    temp=UI/'.controls-capture.slint'
    temp.write_text(source.replace('preferred-width: 1180px;', f'preferred-width: {width}px;').replace('preferred-height: 760px;',f'preferred-height: {height}px;'))
    mod=slint.load_file(str(temp))
    win=mod.MainWindow(); s=win.BridgeState
    s.current_tab=2;s.language=lang;s.theme_name=theme;s.settings_status='ready'
    s.input_full=False;s.input_capacitive=True;s.input_tracked=True
    s.input_live=slint.ListModel([0.8 if i in [0,11,20,21,22,23,24,26] else 0. for i in range(50)])
    s.row_summary=lambda h,t,g:'Pinch'
    s.row_bound=lambda h,t,g:True
    s.row_kind=lambda h,t,g:0 if t<20 else [5,1,2,3,4][t-20]
    parts=[1,2,3,4,5,6,5,5,6,6,2,1,7,7,1,2,3,4,5,6,2,2,2,2,2]
    s.target_part=lambda t:parts[t]
    s.source_kind=lambda x:int(x)
    win.show()
    name=f'controls-{width}x{height}-{lang}-{theme}.png'
    def capture():
        # Screen capture is the fallback for Python 1.17 builds without the
        # newer window.take_snapshot API; both capture actual rendered pixels.
        im=ImageGrab.grab().crop((0,0,width,height));im.save(OUT/name)
        native.quit_event_loop()
    native.Timer.single_shot(timedelta(milliseconds=350),capture)
    native.run_event_loop();win.hide()
    raw=(OUT/name).read_bytes();manifest[name]=hashlib.sha256(raw).hexdigest()
    # Also expose the small overview through checks API when this sandbox
    # cannot download Actions' signed blob-storage URLs.
    if width==900 and lang=='en':
        data=base64.b64encode(raw).decode()
        for i in range(0,len(data),55000):
            print(f'::notice title=Controls PNG {i//55000}::{data[i:i+55000]}',flush=True)
    temp.unlink()
(OUT/'manifest.json').write_text(json.dumps(manifest,indent=2))

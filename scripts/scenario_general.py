# Scenario: General page under the harness (T11 verification).
# Mirrors main.rs on_set_theme / on_set_language in Python (no Rust in this
# process): normalize + set the driving props so theme/language switches
# render live.

bs = win.BridgeState


def _set_theme(theme):
    t = str(theme).strip().lower()
    bs.theme_name = "white" if t in ("white", "light") else "black"


def _set_language(lang):
    low = str(lang).strip().lower().replace("_", "-")
    bs.language = "pt-BR" if low.startswith("pt") else "en"


bs.set_theme = _set_theme
bs.set_language = _set_language

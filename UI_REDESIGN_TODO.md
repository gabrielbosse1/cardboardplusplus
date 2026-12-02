# UI Redesign Task List (CardboardPlusPlus)

> **Historical record.** This file documents a past work phase and is kept for
> history only; it does not describe the current code. Current behavior:
> `ARCHITECTURE.md`, `PROTOCOL.md`, `DESIGN.md`, `docs/LINUX_PORT.md`.

Status: completed

## Phase 0 — Audit
- [x] T1. Read entire UI (app.slint, main.rs, app.rs, icons, styles)
- [x] T2. Layout preservation analysis (L-shaped preview)
- [x] T3. Impeccable skill setup + read SKILL.md
- [x] T4. UI anti-pattern inventory

## Phase 1 — Design direction
- [x] T5. Design direction (palette, type, spacing, component style)
- [x] T6. Design tokens + theme architecture (black/white)

## Phase 2 — Theme + i18n foundations
- [x] T7. Theme tokens, persistence, selection
- [x] T8. Localization architecture (EN/PT-BR), persistence
- [x] T9. General Settings controls (theme + language)

## Phase 3 — Settings reorganization
- [x] T10. Remove Driver Settings tab, relocate all its settings
- [x] T11. Stream tab sections (basic/advanced)
- [x] T12. Hand Tracking tab sections
- [x] T13. Other tabs get their settings

## Phase 4 — Main layout + preview
- [x] T14. Preserve/improve L-shaped preview layout
- [x] T15. Remove nested cards / pills / technical clutter
- [x] T16. Empty/loading/offline states

## Phase 5 — Icons
- [x] T17. Icon cleanup (consistent set; app icon untouched)

## Phase 6 — Component cleanup
- [x] T18. Buttons, toggles, dropdowns, inputs, badges, dialogs, tooltips, nav

## Phase 7 — Responsive + a11y
- [x] T19. Responsive/adaptive review
- [x] T20. Accessibility (contrast, focus, labels)

## Phase 8 — Verification
- [x] T21. Build + functional regression (cargo test / build)
- [x] T22. Visual verification (render screenshots matrix)
- [x] T23. Final Impeccable critique + fixes
- [x] T24. Final report

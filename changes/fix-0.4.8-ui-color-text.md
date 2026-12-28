Changed
- A `ui` color given as text (`color: "#888"`, `"red"`, a text value) where `[u8 × 4]` is declared is an error (E0401) since 0.4.8, as decided when colors became `[u8 × 4]` in 0.4.7 (it was a warning, the text read as a color when the program ran): write the literal, `#888`, or `color::hex(text)` for a color known only when running (`tests/fixtures/fail/ui_text_color.mim`, `ui_text_color_value.mim`).

Gaps
- set gaps | A `ui` color given as text (`color: "#888"`, `"red"`, a text value) | ✅ 0.4.8: an error (E0401), with the literal suggested (`tests/fixtures/fail/ui_text_color.mim`)

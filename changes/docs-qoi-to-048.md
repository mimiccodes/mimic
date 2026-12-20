Changed
- `docs/versions.md`, `docs/gaps.md`: `qoi` within 1.5× of C moved from 0.4.5 to 0.4.8, beside byte storage (approved by the owner 2026-12-20): what is left of its gap is memory, its outputs kept as i64; it is 2.3–3.5× C on x86 and 2.9–3.7× on macOS after #456 and #460 (one core, GitHub runners, speed probe runs 50621708851 and 50624079773).

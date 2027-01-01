Changed
- BENCHMARK.md shows the whole corpus measured on 0.4.9 on the three CI systems, against 0.4.8, with the held-out set's 1.18× C.

Gaps
- add gaps | Found by the 0.4.0 corpus | `intervals` and `semver` slower in wall time by more than 10% on all three CI systems at 0.4.9 than at 0.4.8 (one core: `intervals` 0.17–0.18× → 0.20–0.21× C on macOS and Windows, 0.14× → 0.41× on Linux across two kinds of processor; `semver` 1.15–1.45× → 1.43–1.60×; bench runs 52614987468 and 53053256226); `intervals` also +2.7% in one-core instructions (the 0.4.9 gate), `semver` not flagged by it. Found by the 0.4.9 benchmarks, 2027-01-01 | none | open, 0.4.10

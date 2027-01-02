Changed
- Release executables carry fewer symbols: when a large program is compiled in parts, a variable only one part uses stays local to that part, and a small constant or C string several parts use is copied into each, instead of every one becoming a global symbol. `lru` on macOS has 215 symbols instead of 368. The corpus's median executable on Linux is 127.0 → 118.1 KB, on Windows 149.0 → 135.7 KB; crash reports and profiles name functions as before.


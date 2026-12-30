Fixed
- A `--verify-opt` build of a file has a cache directory of its own (`release-verify`, `debug-verify`): built at the same time as the same file's release build (the golden tests do), one build's object files were linked with the other's (undefined symbols, or "unhandled file type" for an object still being written).

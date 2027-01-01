## 0.3 — The Workbench: packages, manual, editors, AI agents, audit

Every tool for working with Mimic, before the GPU stages and long before bootstrap. It is **one feature**: a single analysis engine that knows the project (files, errors, types, symbols, docs, effects, where code runs in parallel), with thin front ends on top. A capability added to the engine shows up in all of them at once. The stage also finishes what Phase G left: packages with versions, values in the debugger, and benchmarks against Rust and Go.

```
                 ┌─────────────────── Mimic Workbench engine ───────────────────┐
                 │ files · packages · parse · check · types · symbols · docs ·  │
                 │ effects · parallelism · fixes · audit rules · manual index   │
                 └───┬──────────┬──────────┬──────────┬──────────┬──────────┬───┘
                 mimic man  mimic lsp  mimic mcp  mimic doc  mimic audit  mimic edit
                 (manual)   (editors,  (AI        (docs,     (quality,    (terminal
                            VS Code)   agents)    by agents  security,    editor)
                                                  too)       verification)
```

The front ends talk to the engine through one JSON protocol, the one the language server and MCP use. When the compiler is rewritten in Mimic (0.11), only the engine side of that protocol is rewritten; the front ends keep working.

**Three repositories, developed side by side.** The main repository holds the engine and every `mimic` command. Two more are submodules of it:

| Repository | Path in `mimic` | Holds |
|---|---|---|

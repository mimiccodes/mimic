## 0.5 — One GPU layer, and Vulkan

GPU code written once for every backend, then the first backend for every vendor.

The layer talks to each API directly (Metal, Vulkan, then CUDA and HIP in 0.6), with kernels from LLVM, so every number type the hardware has is available; no portable graphics library such as wgpu is used, and the layer is rewritten in Mimic with the compiler at bootstrap (0.13). Approved by the owner (2026-12-30).

| Version | Contents | Done when |
|---|---|---|

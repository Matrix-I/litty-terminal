# Architecture

Litty decouples I/O throughput from rendering to guarantee smooth UI interaction even during heavy terminal output:

```text
               ┌──────────────────────────────┐
               │    Shell Process (zsh/bash)  │
               └──────────────┬───────────────┘
                              │ OS PTY Pipe
                              ▼
┌─────────────────────────────────────────────────────────────┐
│ Thread 1: PTY Reader Thread                                  │
│  • Reads raw stream via 64 KB static buffer                 │
│  • Parses ANSI / VT sequences via `vte` state machine       │
│  • Writes directly into locked contiguous RingBuffer Grid   │
│  • Dispatches throttled WakeUp event to EventLoop           │
└─────────────────────────────┬───────────────────────────────┘
                              │ Atomic Dirty Flag + WakeUp
                              ▼
┌─────────────────────────────────────────────────────────────┐
│ Thread 2: Main Event & Render Thread                        │
│  • Event-driven: Sleeps at 0.0% CPU when idle               │
│  • Native event loop: AppKit, Wayland or X11                │
│  • Maps visible cells into single GPU Instance Buffer       │
│  • 1 instanced draw call for the grid (Metal / Vulkan)      │
└─────────────────────────────────────────────────────────────┘
```

An image under the text takes the grid a second draw call.

## Source layers

[`src/layering_tests.rs`](../../src/layering_tests.rs) fails `cargo test`
when a layer uses a crate module it may not:

| Layer | Contains | May use |
| :--- | :--- | :--- |
| `src/terminal/` | Grid, VT parsing, PTY, search, shell history | Only itself |
| `src/render/` | Glyph atlas, renderer, Metal and Vulkan backends | `terminal` |
| `src/platform/` | Windows, event loop, input, OS integration (`macos/`, `linux/`) | Only itself |
| `src/app/` and crate-root modules | The application that connects the layers | Anything |

An exception has to be listed, with its reason, in `TOLERATED` in that file.

---

Back to the [README](../../README.md).

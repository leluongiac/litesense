# LiteSense

![Language](https://img.shields.io/badge/language-Rust-orange.svg)
![License](https://img.shields.io/badge/license-GPL--2.0-blue.svg)

An ultra-lightweight, zero-diagnostics **Code Completion** engine written in Rust, built for instant response in lightweight editors like **Micro**.

## Why LiteSense?

Traditional LSPs consume heavy RAM/CPU for continuous diagnostics and refactoring. **LiteSense** strips all diagnostics away to focus on one thing: **fast, non-blocking code completion**.

* **Zero Config:** Open a file and it works immediately.
* **Instant Response:** Requests are sent on every keystroke with no debounce delay.
* **Modular:** Language-independent core (`LanguageModule`) + editor-agnostic NDJSON protocol (`stdin`/`stdout`).

## Features

* **Tree-sitter Parsing (`python`):** Extracts functions, parameters, variables, classes, and imports. Ignores comments/strings, but still completes inside f-string `{...}`.
* **Smart Dot Completion (`.`):** Infers `self.`, class attributes/methods, inheritance across files, imported modules, and built-in types (`str`, `list`, `dict`, `set`).
* **Fuzzy Match & Ranking:** Supports abbreviations (e.g., `tt` -> `tinh_tong`) and prioritizes results by context: current file -> project files -> builtins.
* **Background Scanner:** Recursively indexes project files on a separate thread without overwriting unsaved edits.
* **Micro Editor Plugin:** Zero-dependency Lua adapter. Displays suggestions passively in the bottom bar; press `Tab` to insert or cycle through candidates.

## Project Structure

```text
litesense/
├── core/                       # Rust core binary
│   └── src/
│       ├── main.rs             # NDJSON stdin/stdout loop
│       ├── engine.rs           # Completion, inference & ranking
│       ├── index.rs            # In-memory symbol index
│       ├── scanner.rs          # Background file scanner
│       └── languages/          # Language modules (Python)
└── adapters/
    └── micro/litesense.lua     # Micro Editor plugin
```

## Protocol (`stdin` / `stdout`)

0-indexed `line` and `col` over newline-delimited JSON:

* **Update buffer:** `{"id":1,"cmd":"update","file":"/path/main.py","content":"..."}`
* **Complete:** `{"id":2,"cmd":"complete","file":"/path/main.py","line":1,"col":4}` -> `{"id":2,"items":[{"label":"hello","kind":"function"}]}`
* **Shutdown:** `{"id":3,"cmd":"shutdown"}`

## Installation & Usage

### 1. Build Core
```bash
cd core
cargo build --release
mkdir -p ~/.local/bin
ln -sf "$(pwd)/target/release/litesense" ~/.local/bin/litesense
```

### 2. Install Micro Plugin
```bash
mkdir -p ~/.config/micro/plug/litesense
ln -sf "$(pwd)/../adapters/micro/litesense.lua" ~/.config/micro/plug/litesense/litesense.lua
```

### 3. Use
Open any `.py` file with `micro main.py`. Type to see suggestions in the bottom bar, and press **`Tab`** to insert or cycle.

# symgraft (Node.js / npx distribution)

Zero-dependency npm wrapper for **`symgraft`** — the transactional AST edit engine and multi-agent symbol-lease daemon written in Rust.

## Usage

```bash
npx symgraft doctor
npx symgraft index src/
npx symgraft refs verify_token
npx symgraft mcp --agent claude-code
```

Or install globally:

```bash
npm install -g symgraft
symgraft init --write
```

On install, `symgraft` downloads the precompiled native binary matching your OS/architecture (`darwin-arm64`, `darwin-x64`, `linux-x64`, `win32-x64`) and verifies its SHA-256 checksum against `SHA256SUMS.txt`.

## License

MIT — Copyright (c) 2026 seedfunded.

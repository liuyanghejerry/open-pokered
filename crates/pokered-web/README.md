# pokered-web — Browser Build and Deployment Guide

This crate builds Pokémon Red for the browser. The Rust side (`src/lib.rs`) is a
thin game-specific shell over the engine's `dotzuki_web::game_shell`
(pixels + winit canvas loop, GB-frame pacing, key mapping) and runs the shared
`pokered_app::PokemonGame`, so web and native builds behave identically. The
host page is a small Vite + Vue 3 app in `frontend/`.

## Prerequisites

1. **wasm32-unknown-unknown target**
   ```bash
   rustup target add wasm32-unknown-unknown
   ```

2. **wasm-bindgen-cli** — its version must exactly match the `wasm-bindgen`
   crate version in the workspace `Cargo.lock` (the CI deploy job reads it from
   there):
   ```bash
   cargo install wasm-bindgen-cli --version <version from Cargo.lock> --locked
   ```

3. **Node.js** (the build scripts call `npm`; CI uses `pnpm` with
   `frontend/pnpm-lock.yaml`).

4. **`gfx/` assets** — run `scripts/fetch-gfx.sh` from the repository root
   once; the WASM binary embeds them at build time.

## Building

From this directory (`crates/pokered-web`):

```bash
# Production build (optimized WASM + Vite bundle)
./build-web.sh release

# Development build (faster compile, larger WASM, better debugging)
./build-web.sh debug
```

`make release` / `make debug` wrap the same script.

The build script will:
1. Compile the crate with `cargo build --target wasm32-unknown-unknown`
2. Generate the JavaScript glue with `wasm-bindgen --target web --no-typescript`
   into `frontend/src/wasm/`
3. Install frontend dependencies on first use and run the Vite build
4. Write the deployable site to `frontend/dist/`

## Development server

```bash
./dev.sh
```

`dev.sh` performs a debug WASM build, then starts the Vite dev server on
`http://localhost:8080`. If `cargo-watch` is installed it also rebuilds the
WASM and reruns `wasm-bindgen` when `src/` or the `pokered-app`,
`pokered-renderer`, or `pokered-core` sources change.

## Output Structure

After a build, `frontend/dist/` contains:

```
frontend/dist/
├── index.html             # Host page
├── assets/                # Bundled JS/CSS and the hashed WASM binary
├── favicon.ico
└── favicon.svg
```

## Local Testing

Preview the production bundle:

```bash
cd frontend && npm run preview
```

Or serve `frontend/dist/` with any static file server. The Vite dev and preview
servers send `Cross-Origin-Opener-Policy: same-origin` and
`Cross-Origin-Embedder-Policy: require-corp`; configure a custom server the
same way if you rely on cross-origin isolation.

**Browser requirements:** a browser with WebGL2. The shell renders through
wgpu's WebGL backend.

## Deployment

### GitHub Pages (CI)

`.github/workflows/deploy-web.yml` builds and publishes the site. It fetches
`gfx/`, installs the matching `wasm-bindgen-cli`, builds the release WASM,
generates the bindings, and runs `pnpm run build` with
`VITE_BASE_PATH=/<repo-name>/`. The same Pages site also hosts the editor under
`/<repo-name>/editor/`.

### Any static host

Build with the base path that matches where the site will be served, then
upload `frontend/dist/`:

```bash
# Root-domain hosting: VITE_BASE_PATH defaults to '/'
./build-web.sh release

# Sub-path hosting, e.g. https://example.com/pokered/
VITE_BASE_PATH=/pokered/ ./build-web.sh release
```

Servers must serve `.wasm` files as `application/wasm`.

## Link play

The web build supports Cable Club link play between two tabs on the same origin
over a `BroadcastChannel` (no server). Open the page with
`?link=<channel>`, and add `&linkHost=1` in the hosting tab. The host page can
also join or leave a session at runtime through the exported
`linkJoin` / `linkLeave` controls.

## Troubleshooting

### "wasm-bindgen not found"
Install it with `cargo install wasm-bindgen-cli`, using the version from
`Cargo.lock`. A mismatched CLI version fails with a schema-version error.

### "wasm32-unknown-unknown target not installed"
Add the target: `rustup target add wasm32-unknown-unknown`

### "Failed to load WASM module"
- Check the browser console for errors
- Ensure `.wasm` is served as `application/wasm`
- When hosting under a sub-path, rebuild with the matching `VITE_BASE_PATH`

### Slow performance
- Use the `release` build
- Ensure hardware acceleration is enabled in the browser

## Save Files

On the web build the in-game **SAVE** option persists progress to the
browser's `window.localStorage` under the key `pokered.save`, as a JSON
serialization of `SaveData`. Runtime-only script-flag extras with no bit in
the SRAM event-flag region (for example `__OBJ_HIDDEN_*`) are stored
separately under `pokered.script_flags`, the web equivalent of the native
`pokered.script_flags.json` sidecar. The game automatically reloads the save
(and enables the **CONTINUE** menu entry) on the next visit to the same
origin.

Notes:
- Storage is per-origin and per-browser-profile. Clearing site data
  will erase the save.
- Private/Incognito modes or browsers with `localStorage` disabled fall
  back to running without persistence; saving emits a warning to the
  console in that case.
- To wipe an existing save, run
  `localStorage.removeItem('pokered.save'); localStorage.removeItem('pokered.script_flags')`
  in the browser DevTools console and reload the page.

## License

MIT. See workspace root LICENSE file.

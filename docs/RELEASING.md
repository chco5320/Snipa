# Releasing

How to compile a new Snipa build and publish it so people can download it. Written for an agent
or contributor cutting a release. Prerequisite: the dev toolchain from the README Build section
(Node, Rust, MSVC C++ build tools).

## When to compile a new exe and publish

- A change is on `main` that users should get: a feature, a user-facing fix, anything that
  changes what the app does.
- The state is **verified** — build succeeds and the app runs (see `docs/VERIFICATION.md`).
- Batch during testing. One release per meaningful, tested state, **not** one per commit.

Do **not** release for changes that touch only tests, docs, or dev tooling — there is nothing new
to ship.

## Steps

1. Be on an up-to-date `main`:
   ```bash
   git checkout main && git pull --ff-only
   ```
2. Bump the version so all three stay in sync — `package.json`, `src-tauri/tauri.conf.json`,
   `src-tauri/Cargo.toml` (e.g. `0.1.0` → `0.1.1`), then commit and push:
   ```bash
   git commit -am "Release 0.1.1"
   git push
   ```
3. Build the installer:
   ```bash
   npm install
   npm run tauri build
   ```
   Output: `src-tauri/target/release/bundle/nsis/Snipa_<version>_x64-setup.exe`
4. Verify before publishing — launch the built exe, or run `npm run test:app -- src-tauri/target/release/snipa.exe`.
5. Tag and publish a GitHub Release with the installer attached:
   ```bash
   gh release create v0.1.1 \
     "src-tauri/target/release/bundle/nsis/Snipa_0.1.1_x64-setup.exe" \
     --title "Snipa 0.1.1" --notes "What changed in this build."
   ```

The `.exe` lives on the Release page, **not** in the git tree — never commit build artifacts.

## Notes

- Windows x64 only. There is no Mac/Linux build.
- End users download just the `.exe`; the toolchain is only for whoever runs the build.
- A fresh terminal is needed after first installing Rust, so `cargo` is on `PATH`.

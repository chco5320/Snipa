// Ensure the Rust toolchain exists before a Tauri build/dev run.
// Checks for cargo + rustc; on Windows installs rustup via winget if missing.
// `--check` only reports presence (exit 0/1), installs nothing — runnable check / CI gate.
import { spawnSync } from 'node:child_process';

const win = process.platform === 'win32';
const has = (cmd) =>
  spawnSync(cmd, ['--version'], { stdio: 'ignore', shell: win }).status === 0;

if (has('cargo') && has('rustc')) process.exit(0);

if (process.argv.includes('--check')) {
  console.error('Rust toolchain not found. Install from https://rustup.rs');
  process.exit(1);
}

console.error('Rust toolchain not found — needed to build the Snipa backend.');
if (win) {
  const r = spawnSync(
    'winget',
    ['install', '--id', 'Rustlang.Rustup', '-e',
      '--accept-source-agreements', '--accept-package-agreements'],
    { stdio: 'inherit', shell: true },
  );
  if (r.status !== 0) {
    console.error('\nAutomatic install failed. Install Rust from https://rustup.rs, then re-run.');
  } else {
    console.error('\nRust installed. You also need the MSVC "Desktop development with C++"');
    console.error('build tools: https://visualstudio.microsoft.com/visual-cpp-build-tools/');
    console.error('Then open a NEW terminal (so cargo is on PATH) and re-run `npm run tauri build`.');
  }
} else {
  console.error('Install Rust: curl --proto "=https" --tlsv1.2 -sSf https://sh.rustup.rs | sh');
}
// Non-zero: cargo is not on this shell's PATH yet even after a successful install,
// so the tauri step cannot proceed in the same process.
process.exit(1);

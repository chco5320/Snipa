import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

// Encoded personal-identifier patterns so public CI enforces them without committing literals.
const d = (s) => Buffer.from(s, 'base64').toString('utf8');
const PERSONAL_EMAIL_RE = new RegExp(
  `${d('Y29sb3JhZG9cLmVkdQ==')}|${d('Z21haWxcLmNvbQ==')}|${d('Y293YW5jaGFzZQ==')}`,
  'i',
);
const PERSONAL_CONTENT_RES = [
  new RegExp(d('Y29sb3JhZG9cLmVkdQ=='), 'i'),
  new RegExp(d('Y293YW5jaGFzZQ=='), 'i'),
  new RegExp(`${d('Y2hjbzUzMjBA')}(?!users\\.noreply\\.github\\.com)`, 'i'),
  new RegExp(`${d('YzpcXHVzZXJzXFxjb3dhbg==')}|${d('YzovdXNlcnMvY293YW4=')}`, 'i'),
  new RegExp(`[/\\\\]${d('dXNlcnNbL1xcXWNvd2Fu')}`, 'i'),
];
const SURNAME_RE = new RegExp(d('Y293YW4='), 'i');
const FULL_ATTR_NAME = d('Q2hhc2UgQ293YW4=');

const LEGAL_ATTR_FILES = new Set([
  'NOTICE',
  'README.md',
  'src-tauri/Cargo.toml',
  'src/windows/settings/sections/About.tsx',
]);

const SKIP_DIRS = new Set([
  '.git',
  'node_modules',
  'dist',
  'target',
  'src-tauri/target',
  'src-tauri/target-check',
  'test-results',
  'playwright-report',
  '.public-export',
]);

const BINARY_EXTS = new Set([
  '.png', '.jpg', '.jpeg', '.gif', '.webp', '.ico',
  '.woff', '.woff2', '.ttf', '.otf',
  '.exe', '.dll', '.pdb', '.lib', '.node',
  '.zip', '.mp4', '.pdf', '.db', '.sqlite',
]);

const FORBIDDEN_BOTH_RES = [
  /^\.env(\..+)?$/i,
  /^\.envrc$/i,
  /\.(pem|key)$/i,
  /^\.claude\//,
  /^\.gemini\//,
  /^\.cursor\//,
  /^\.codex\//,
  /(^|\/)AGENTS\.md$/i,
  /(^|\/)CLAUDE\.md$/i,
  /^scratch\//,
  /\.local(\.[^/]+)?$/i,
  /^\.public-export\//,
];

const FORBIDDEN_PUBLIC_RES = [
  /^docs\//,
  /^tests\//,
  /^src-tauri\/tests\//,
  /^Snipa_PRD/i,
  /^src-tauri\/src\/recording\/tests\.rs$/,
  /^src-tauri\/src\/app\/e2e\.rs$/,
  /^scripts\/publish-public\.mjs$/,
  /^scripts\/gen-types\.mjs$/,
  /^src-tauri\/\.cargo\/config\.toml$/,
  /^\.githooks\//,
  /\.test\.[jt]sx?$/,
  /\.spec\.[jt]sx?$/,
];

const ALWAYS_SECRET_RES = [
  /AIza[0-9A-Za-z_-]{25,}/,
  /gh[pousr]_[A-Za-z0-9]{20,}/,
  /github_pat_[A-Za-z0-9_]{20,}/,
  /AKIA[0-9A-Z]{16}/,
  /-----BEGIN [A-Z ]*PRIVATE KEY-----/,
];

const DEV_SK_RES = [
  /sk-(?:proj-|ant-api\d+-)[A-Za-z0-9_-]{24,}/,
  /(?<![A-Za-z0-9_-])sk-[A-Za-z0-9_-]{32,}/,
];

const PUBLIC_SK_RES = [
  /(?<![A-Za-z0-9_/-])sk-[A-Za-z0-9_-]{10,}/,
  /(?<![A-Za-z0-9_/-])sk-ant-[A-Za-z0-9_-]{4,}/,
];

function parseArgs(argv) {
  let mode = 'dev';
  let root = process.cwd();
  let staged = false;
  let checkAuthor = false;
  let checkHistory = false;
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i];
    if (a === '--mode=dev' || a === '--mode=public') mode = a.slice(7);
    else if (a === '--mode' && argv[i + 1]) { mode = argv[++i]; }
    else if (a.startsWith('--root=')) root = path.resolve(a.slice(7));
    else if (a === '--root' && argv[i + 1]) root = path.resolve(argv[++i]);
    else if (a === '--staged') staged = true;
    else if (a === '--check-author') checkAuthor = true;
    else if (a === '--check-history') checkHistory = true;
    else throw new Error(`Unknown flag: ${a}`);
  }
  if (mode !== 'dev' && mode !== 'public') throw new Error(`Invalid mode: ${mode}`);
  return { mode, root, staged, checkAuthor, checkHistory };
}

function toPosix(rel) {
  return rel.split(path.sep).join('/');
}

function walkFiles(dir, baseDir = dir, out = []) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    const rel = toPosix(path.relative(baseDir, full));
    if (entry.isDirectory()) {
      if (SKIP_DIRS.has(entry.name) || SKIP_DIRS.has(rel)) continue;
      walkFiles(full, baseDir, out);
    } else if (entry.isFile()) {
      out.push(rel);
    }
  }
  return out;
}

function listFiles(root, mode, staged) {
  const hasGit = fs.existsSync(path.join(root, '.git'));
  if (staged) {
    if (!hasGit) throw new Error('--staged requires a git repository');
    const buf = execFileSync('git', ['diff', '--cached', '--name-only', '--diff-filter=ACMR', '-z'], { cwd: root });
    return buf.toString('utf8').split('\0').filter(Boolean);
  }
  if (hasGit && mode === 'dev') {
    const buf = execFileSync('git', ['ls-files', '-z'], { cwd: root });
    return buf.toString('utf8').split('\0').filter(Boolean);
  }
  return walkFiles(root);
}

const args = parseArgs(process.argv.slice(2));
const errors = [];
const fail = (msg) => errors.push(msg);

if (args.checkAuthor) {
  const email = (
    process.env.GIT_AUTHOR_EMAIL ||
    (() => {
      try {
        return execFileSync('git', ['config', 'user.email'], { cwd: args.root }).toString('utf8').trim();
      } catch {
        return '';
      }
    })()
  ).trim();
  if (!email) {
    fail('git user.email is not configured; set repo user.email to your GitHub noreply address.');
  } else if (PERSONAL_EMAIL_RE.test(email)) {
    fail(`git user.email exposes personal email (${email}); use your GitHub noreply address.`);
  }
}

if (args.checkHistory) {
  const raw = execFileSync('git', ['log', '--all', '--format=%H%x09%an%x09%ae%x09%cn%x09%ce'], { cwd: args.root })
    .toString('utf8')
    .trim();
  for (const line of raw ? raw.split(/\r?\n/) : []) {
    const [sha, an, ae, cn, ce] = line.split('\t');
    if (PERSONAL_EMAIL_RE.test(ae) || PERSONAL_EMAIL_RE.test(ce)) {
      fail(`commit ${sha.slice(0, 7)} exposes personal email (${an} <${ae}> / ${cn} <${ce}>)`);
    }
  }
}

const files = listFiles(args.root, args.mode, args.staged);
for (const relRaw of files) {
  const rel = toPosix(relRaw);
  for (const re of FORBIDDEN_BOTH_RES) {
    if (re.test(rel)) fail(`${rel}: forbidden path (${re})`);
  }
  if (args.mode === 'public') {
    for (const re of FORBIDDEN_PUBLIC_RES) {
      if (re.test(rel)) fail(`${rel}: forbidden in public repo (${re})`);
    }
  }

  const ext = path.extname(rel).toLowerCase();
  if (BINARY_EXTS.has(ext)) continue;

  const fullPath = path.join(args.root, ...rel.split('/'));
  if (!fs.existsSync(fullPath)) continue;
  const text = fs.readFileSync(fullPath, 'utf8');
  if (text.includes('\0')) continue;

  const skRes = args.mode === 'public' ? PUBLIC_SK_RES : DEV_SK_RES;
  const lines = text.split(/\r?\n/);
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    const lineNo = i + 1;
    for (const re of [...ALWAYS_SECRET_RES, ...skRes]) {
      if (re.test(line)) fail(`${rel}:${lineNo}: possible secret matches ${re}`);
    }
    for (const re of PERSONAL_CONTENT_RES) {
      if (re.test(line)) fail(`${rel}:${lineNo}: personal identifier matches ${re}`);
    }
    if (SURNAME_RE.test(line)) {
      if (!LEGAL_ATTR_FILES.has(rel) || !line.includes(FULL_ATTR_NAME)) {
        fail(`${rel}:${lineNo}: unexpected personal surname outside legal attribution`);
      }
    }
    if (args.mode === 'public' && ext === '.rs' && line.includes('#[cfg(test)]')) {
      fail(`${rel}:${lineNo}: #[cfg(test)] is forbidden in public repo`);
    }
  }

  if (args.mode === 'public' && rel === 'package.json') {
    const pkg = JSON.parse(text);
    const deps = { ...(pkg.dependencies ?? {}), ...(pkg.devDependencies ?? {}) };
    for (const bad of ['vitest', '@playwright/test', 'jsdom']) {
      if (Object.hasOwn(deps, bad)) fail(`package.json: dependency ${bad} must be stripped from public repo`);
    }
    for (const key of Object.keys(deps)) {
      if (key.startsWith('@testing-library/')) {
        fail(`package.json: dependency ${key} must be stripped from public repo`);
      }
    }
    for (const badScript of ['test', 'test:watch', 'test:e2e', 'test:app', 'publish:public']) {
      if (pkg.scripts && Object.hasOwn(pkg.scripts, badScript)) {
        fail(`package.json: script "${badScript}" must be stripped from public repo`);
      }
    }
  }

  if (args.mode === 'public' && rel === 'README.md') {
    if (/^## Test\b/m.test(text) || text.includes('tests/e2e/')) {
      fail('README.md: internal test section must be stripped from public repo');
    }
  }
}

if (errors.length > 0) {
  console.error(`Hygiene check (${args.mode}) failed with ${errors.length} issue(s):`);
  for (const err of errors) console.error(`  - ${err}`);
  process.exit(1);
}

console.log(`Hygiene check (${args.mode}) passed (${files.length} files scanned).`);

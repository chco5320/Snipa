/**
 * Client-side LaTeX math preprocessing and plain-text fallback helpers.
 *
 * Runs locally right before Markdown rendering so model API calls stay fast and untouched:
 * - Normalizes `\[...\]` and `\(...\)` delimiters to `$$...$$` / `$...$` outside code spans.
 * - Preserves escaped dollar signs (`\$`) inside math expressions so `remark-math` never closes
 *   a math span prematurely on currency equations like `$\$400,000$` or `\$200,000 \times 6\%`.
 * - Promotes standalone single-line `$$...$$` (including indented inside lists) to display math.
 * - Escapes plain-prose currency `$` (e.g. `$59.27`, `$50 to $60`) so it is never misread as math.
 */

const ESCAPED_DOLLAR_SENTINEL = '\uE000';
const FENCE_OPEN = /^[ \t]{0,3}(`{3,}|~{3,})/;
const AUTOLINK = /^<[a-zA-Z][a-zA-Z0-9+.-]{1,31}:[^\s<>]*>/;
const LINE_PREFIX = /^[ \t>]*$/;

function isWhitespace(ch: string | undefined): boolean {
  return ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r';
}

function isDigit(ch: string | undefined): boolean {
  return ch !== undefined && ch >= '0' && ch <= '9';
}

function countPrecedingBackslashes(s: string, index: number): number {
  let count = 0;
  for (let k = index - 1; k >= 0 && s[k] === '\\'; k -= 1) count += 1;
  return count;
}

/** Mask `\$` (odd backslash run before `$`) inside math so micromark-extension-math ignores it. */
function maskEscapedDollars(mathBody: string): string {
  return mathBody.replace(/(\\+)\$/g, (match, slashes: string) =>
    slashes.length % 2 === 1 ? `${slashes.slice(0, -1)}${ESCAPED_DOLLAR_SENTINEL}` : match,
  );
}

/** Find the closing `$$` starting from `from`, skipping backslash-escaped delimiters. */
function findClosingDoubleDollar(s: string, from: number): number {
  for (let i = from; i < s.length - 1; i += 1) {
    if (s[i] === '\\') {
      i += 1;
      continue;
    }
    if (s[i] === '$' && s[i + 1] === '$') return i;
  }
  return -1;
}

/** Find a closing `\]` or `\)` starting from `from`, optionally stopping at blank lines. */
function findClosingBracket(s: string, from: number, closeChar: ']' | ')', stopAtBlankLine: boolean): number {
  for (let i = from; i < s.length - 1; i += 1) {
    if (stopAtBlankLine && s[i] === '\n') {
      let j = i + 1;
      while (j < s.length && (s[j] === ' ' || s[j] === '\t' || s[j] === '\r')) j += 1;
      if (s[j] === '\n') return -1;
    }
    if (s[i] === '\\') {
      if (s[i + 1] === closeChar) return i;
      i += 1;
    }
  }
  return -1;
}

/**
 * Find the matching closing single `$` for an inline math span starting at `openIndex`.
 * Applies Pandoc-style currency guards:
 * - Opening `$` cannot be followed by whitespace.
 * - Closing `$` cannot be preceded by whitespace or immediately followed by an ASCII digit.
 * - Cannot cross a blank line or contain an unescaped `$` / `$$`.
 */
function findClosingSingleDollar(s: string, openIndex: number): number {
  if (openIndex + 1 >= s.length || isWhitespace(s[openIndex + 1])) return -1;
  for (let i = openIndex + 1; i < s.length; i += 1) {
    const ch = s[i];
    if (ch === '\\') {
      i += 1;
      continue;
    }
    if (ch === '\n') {
      let j = i + 1;
      while (j < s.length && (s[j] === ' ' || s[j] === '\t' || s[j] === '\r')) j += 1;
      if (s[j] === '\n') return -1;
      continue;
    }
    if (ch === '$') {
      if (s[i + 1] === '$') return -1;
      if (isWhitespace(s[i - 1])) return -1;
      if (isDigit(s[i + 1])) return -1;
      return i;
    }
  }
  return -1;
}

/** Find the end index (exclusive) of a Markdown link destination starting at `(` right after `]`. */
function findLinkDestinationEnd(s: string, openParen: number): number {
  let depth = 0;
  for (let i = openParen; i < s.length; i += 1) {
    const ch = s[i];
    if (ch === '\\') {
      i += 1;
      continue;
    }
    if (ch === '\n') return -1;
    if (ch === '(') depth += 1;
    else if (ch === ')') {
      depth -= 1;
      if (depth === 0) return i + 1;
    }
  }
  return -1;
}

/** Format a display math body as a block `$$ ... $$` preserving `linePrefix` (list/blockquote indent). */
function formatDisplayBlock(body: string, linePrefix: string): string {
  const trimmed = body.trim();
  if (!trimmed) return '$$$$';
  const lines = trimmed.split('\n').map((line) => {
    const cleaned = linePrefix && line.startsWith(linePrefix) ? line.slice(linePrefix.length) : line;
    return `${linePrefix}${cleaned}`;
  });
  return `$$\n${lines.join('\n')}\n${linePrefix}$$`;
}

/** Check if the slice from `index` to the next newline (or EOF) is only horizontal whitespace. */
function restOfLineIsBlank(s: string, index: number): boolean {
  for (let i = index; i < s.length && s[i] !== '\n'; i += 1) {
    if (s[i] !== ' ' && s[i] !== '\t' && s[i] !== '\r') return false;
  }
  return true;
}

/** Get the current line's content before `index` (from the previous `\n` to `index`). */
function lineBefore(s: string, index: number): string {
  const nl = s.lastIndexOf('\n', index - 1);
  return s.slice(nl + 1, index);
}

/**
 * Normalize LaTeX math in Markdown on the client right before parsing/rendering.
 * Leaves fenced code blocks, inline code spans, and link URLs untouched.
 */
export function preprocessMath(markdown: string): string {
  if (!markdown || (!markdown.includes('$') && !markdown.includes('\\(') && !markdown.includes('\\['))) {
    return markdown;
  }

  let out = '';
  let i = 0;
  let atLineStart = true;
  let codeFence: { char: string; len: number } | null = null;

  while (i < markdown.length) {
    // Handle fenced code blocks line-by-line so nothing inside them is ever touched.
    if (atLineStart) {
      const nl = markdown.indexOf('\n', i);
      const lineEnd = nl === -1 ? markdown.length : nl + 1;
      const line = markdown.slice(i, lineEnd);
      const trimmedLine = line.replace(/\r?\n$/, '');

      if (codeFence) {
        out += line;
        i = lineEnd;
        const closeMatch = FENCE_OPEN.exec(trimmedLine);
        if (
          closeMatch &&
          closeMatch[1][0] === codeFence.char &&
          closeMatch[1].length >= codeFence.len &&
          trimmedLine.trim() === closeMatch[1]
        ) {
          codeFence = null;
        }
        continue;
      }

      const openMatch = FENCE_OPEN.exec(trimmedLine);
      if (openMatch) {
        codeFence = { char: openMatch[1][0], len: openMatch[1].length };
        out += line;
        i = lineEnd;
        continue;
      }
    }

    const ch = markdown[i];

    if (ch === '\n') {
      out += ch;
      i += 1;
      atLineStart = true;
      continue;
    }

    // Inline code spans: exact backtick-run matching.
    if (ch === '`') {
      let run = 0;
      while (i + run < markdown.length && markdown[i + run] === '`') run += 1;
      let j = i + run;
      let found = -1;
      while (j < markdown.length) {
        if (markdown[j] === '`') {
          let closeRun = 0;
          while (j + closeRun < markdown.length && markdown[j + closeRun] === '`') closeRun += 1;
          if (closeRun === run) {
            found = j + closeRun;
            break;
          }
          j += closeRun;
          continue;
        }
        j += 1;
      }
      if (found !== -1) {
        out += markdown.slice(i, found);
        i = found;
      } else {
        out += markdown.slice(i, i + run);
        i += run;
      }
      atLineStart = false;
      continue;
    }

    // Autolinks `<https://...>` — never touch `$` inside URLs.
    if (ch === '<') {
      const auto = AUTOLINK.exec(markdown.slice(i));
      if (auto) {
        out += auto[0];
        i += auto[0].length;
        atLineStart = false;
        continue;
      }
    }

    // Markdown link/image destinations `](...)` — never touch `$` inside URLs.
    if (ch === ']' && markdown[i + 1] === '(') {
      const end = findLinkDestinationEnd(markdown, i + 1);
      if (end !== -1) {
        out += markdown.slice(i, end);
        i = end;
        atLineStart = false;
        continue;
      }
    }

    // Backslash escapes and LaTeX `\[...\]` / `\(...\)` delimiters outside math.
    if (ch === '\\' && i + 1 < markdown.length) {
      const next = markdown[i + 1];

      if (next === '[') {
        const close = findClosingBracket(markdown, i + 2, ']', false);
        if (close !== -1) {
          const body = maskEscapedDollars(markdown.slice(i + 2, close));
          const before = lineBefore(markdown, i);
          const standaloneStart = LINE_PREFIX.test(before);
          const standaloneEnd = restOfLineIsBlank(markdown, close + 2);
          if (standaloneStart) {
            out += formatDisplayBlock(body, before);
            if (!standaloneEnd) out += `\n${before}`;
          } else {
            out += `\n${formatDisplayBlock(body, '')}`;
            if (!standaloneEnd) out += '\n';
          }
          i = close + 2;
          atLineStart = false;
          continue;
        }
      }

      if (next === '(') {
        const close = findClosingBracket(markdown, i + 2, ')', true);
        if (close !== -1) {
          const inner = maskEscapedDollars(markdown.slice(i + 2, close).trim());
          if (inner) {
            const hasUnescapedDollar = /(?:^|[^\\])(?:\\\\)*\$/.test(inner);
            out += hasUnescapedDollar ? `$$${inner}$$` : `$${inner}$`;
          } else {
            out += markdown.slice(i, close + 2);
          }
          i = close + 2;
          atLineStart = false;
          continue;
        }
      }

      // Preserve escaped characters (`\$`, `\\`, etc.) without letting `$` start math.
      out += ch + next;
      i += 2;
      atLineStart = false;
      continue;
    }

    // Display math `$$...$$`.
    if (ch === '$' && markdown[i + 1] === '$') {
      const close = findClosingDoubleDollar(markdown, i + 2);
      if (close !== -1) {
        const body = maskEscapedDollars(markdown.slice(i + 2, close));
        const before = lineBefore(markdown, i);
        const standaloneStart = LINE_PREFIX.test(before);
        const standaloneEnd = restOfLineIsBlank(markdown, close + 2);
        if (standaloneStart && standaloneEnd) {
          out += formatDisplayBlock(body, before);
        } else {
          out += `$$${body}$$`;
        }
        i = close + 2;
        atLineStart = false;
        continue;
      }
      out += '$$';
      i += 2;
      atLineStart = false;
      continue;
    }

    // Single `$` — either inline math `$...$` or plain-prose currency `$59.27`.
    if (ch === '$') {
      const close = findClosingSingleDollar(markdown, i);
      if (close !== -1) {
        const body = maskEscapedDollars(markdown.slice(i + 1, close));
        out += `$${body}$`;
        i = close + 1;
      } else {
        // Escape stray/currency `$` so remark-math never mispairs it with another `$`.
        out += '\\$';
        i += 1;
      }
      atLineStart = false;
      continue;
    }

    out += ch;
    i += 1;
    atLineStart = false;
  }

  return out;
}

interface AstNode {
  type?: string;
  value?: string;
  children?: AstNode[];
  data?: { hChildren?: AstNode[] };
}

function restoreSentinelsInTree(node: AstNode): void {
  if (typeof node.value === 'string' && node.value.includes(ESCAPED_DOLLAR_SENTINEL)) {
    node.value = node.value.split(ESCAPED_DOLLAR_SENTINEL).join('\\$');
  }
  if (Array.isArray(node.children)) {
    for (const child of node.children) restoreSentinelsInTree(child);
  }
}

/**
 * Remark plugin that runs right after `remark-math` and restores masked `\$` inside
 * `math` and `inlineMath` AST nodes so KaTeX receives the exact original LaTeX.
 */
export function remarkRestoreMathDollars() {
  return (tree: AstNode) => {
    const walk = (node: AstNode) => {
      if (node.type === 'math' || node.type === 'inlineMath') {
        restoreSentinelsInTree(node);
        if (Array.isArray(node.data?.hChildren)) {
          for (const child of node.data.hChildren) restoreSentinelsInTree(child);
        }
        return;
      }
      if (Array.isArray(node.children)) {
        for (const child of node.children) walk(child);
      }
    };
    walk(tree);
  };
}

/** Read a balanced `{...}` group starting at `start` (index of `{`), or return null. */
function readBraceGroup(s: string, start: number): { content: string; end: number } | null {
  if (s[start] !== '{') return null;
  let depth = 0;
  for (let i = start; i < s.length; i += 1) {
    if (s[i] === '\\') {
      i += 1;
      continue;
    }
    if (s[i] === '{') depth += 1;
    else if (s[i] === '}') {
      depth -= 1;
      if (depth === 0) return { content: s.slice(start + 1, i), end: i + 1 };
    }
  }
  return null;
}

const SYMBOL_MAP: Record<string, string> = {
  times: '×',
  cdot: '·',
  div: '÷',
  pm: '±',
  mp: '∓',
  approx: '≈',
  neq: '≠',
  ne: '≠',
  leq: '≤',
  le: '≤',
  geq: '≥',
  ge: '≥',
  infty: '∞',
  to: '→',
  rightarrow: '→',
  leftarrow: '←',
  Rightarrow: '⇒',
  Leftarrow: '⇐',
  Delta: 'Δ',
  delta: 'δ',
  alpha: 'α',
  beta: 'β',
  gamma: 'γ',
  theta: 'θ',
  lambda: 'λ',
  mu: 'μ',
  pi: 'π',
  sigma: 'σ',
  Sigma: 'Σ',
  omega: 'ω',
  Omega: 'Ω',
  sum: '∑',
  prod: '∏',
  int: '∫',
  partial: '∂',
  quad: ' ',
  qquad: ' ',
};

const WRAPPER_COMMANDS = new Set([
  'text', 'textrm', 'textbf', 'textit', 'mathrm', 'mathbf', 'mathit', 'mathsf', 'mathtt', 'operatorname', 'boldsymbol', 'bm',
]);

/** Convert a single LaTeX math expression into compact human-readable plain text (for previews). */
export function latexExpressionToText(expr: string): string {
  let out = '';
  let i = 0;
  while (i < expr.length) {
    const ch = expr[i];
    if (ch === '\\' && i + 1 < expr.length) {
      const next = expr[i + 1];
      if (next === '$' || next === '%' || next === '&' || next === '#' || next === '_' || next === '{' || next === '}') {
        out += next;
        i += 2;
        continue;
      }
      if (next === ',' || next === ';' || next === ':' || next === ' ' || next === '!') {
        if (next !== '!') out += ' ';
        i += 2;
        continue;
      }
      if (next === '\\') {
        out += ' ';
        i += 2;
        continue;
      }
      const cmdMatch = /^[a-zA-Z]+/.exec(expr.slice(i + 1));
      if (cmdMatch) {
        const cmd = cmdMatch[0];
        const afterCmd = i + 1 + cmd.length;
        if (cmd === 'left' || cmd === 'right' || cmd === 'big' || cmd === 'Big' || cmd === 'bigg' || cmd === 'Bigg') {
          i = afterCmd;
          continue;
        }
        if (cmd === 'frac' || cmd === 'dfrac' || cmd === 'tfrac') {
          let cursor = afterCmd;
          while (cursor < expr.length && expr[cursor] === ' ') cursor += 1;
          const num = readBraceGroup(expr, cursor);
          if (num) {
            cursor = num.end;
            while (cursor < expr.length && expr[cursor] === ' ') cursor += 1;
            const den = readBraceGroup(expr, cursor);
            if (den) {
              const a = latexExpressionToText(num.content);
              const b = latexExpressionToText(den.content);
              out += `${a} / ${b}`;
              i = den.end;
              continue;
            }
          }
        }
        if (cmd === 'sqrt') {
          let cursor = afterCmd;
          while (cursor < expr.length && expr[cursor] === ' ') cursor += 1;
          const arg = readBraceGroup(expr, cursor);
          if (arg) {
            out += `√(${latexExpressionToText(arg.content)})`;
            i = arg.end;
            continue;
          }
        }
        if (WRAPPER_COMMANDS.has(cmd)) {
          let cursor = afterCmd;
          while (cursor < expr.length && expr[cursor] === ' ') cursor += 1;
          const arg = readBraceGroup(expr, cursor);
          if (arg) {
            out += latexExpressionToText(arg.content);
            i = arg.end;
            continue;
          }
        }
        if (cmd in SYMBOL_MAP) {
          out += SYMBOL_MAP[cmd];
          i = afterCmd;
          continue;
        }
        i = afterCmd;
        continue;
      }
      i += 1;
      continue;
    }
    if (ch === '{' || ch === '}') {
      i += 1;
      continue;
    }
    out += ch;
    i += 1;
  }
  return out.replace(/\s+/g, ' ').trim();
}

/**
 * Convert any LaTeX math segments on a single preview line into readable plain text while
 * keeping plain currency (`$59.27`) and ordinary text intact.
 */
export function stripMathForPreview(line: string): string {
  if (!line || (!line.includes('$') && !line.includes('\\(') && !line.includes('\\['))) {
    return line;
  }
  let out = '';
  let i = 0;
  while (i < line.length) {
    const ch = line[i];
    if (ch === '\\' && i + 1 < line.length) {
      const next = line[i + 1];
      if (next === '[' || next === '(') {
        const close = findClosingBracket(line, i + 2, next === '[' ? ']' : ')', true);
        if (close !== -1) {
          out += latexExpressionToText(line.slice(i + 2, close));
          i = close + 2;
          continue;
        }
      }
      if (next === '$' && countPrecedingBackslashes(line, i) % 2 === 0) {
        out += '$';
        i += 2;
        continue;
      }
    }
    if (ch === '$' && line[i + 1] === '$') {
      const close = findClosingDoubleDollar(line, i + 2);
      if (close !== -1) {
        out += latexExpressionToText(line.slice(i + 2, close));
        i = close + 2;
        continue;
      }
    }
    if (ch === '$') {
      const close = findClosingSingleDollar(line, i);
      if (close !== -1) {
        out += latexExpressionToText(line.slice(i + 1, close));
        i = close + 1;
        continue;
      }
    }
    out += ch;
    i += 1;
  }
  return out.replace(/\s+/g, ' ').trim();
}

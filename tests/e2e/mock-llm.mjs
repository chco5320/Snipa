// A tiny local stand-in for the three HTTP providers, used by the end-to-end suite so the real
// app can be driven without API keys or network access. It speaks just enough of each wire
// format to stream an answer, records every request it receives, and saves the images it was
// sent so a test (or a person) can check exactly which pixels left the app.
//
//   node tests/e2e/mock-llm.mjs [port] [dump-dir]
//
//   POST /v1/chat/completions                              OpenAI-compatible (SSE)
//   POST /v1/messages                                      Anthropic Messages (SSE)
//   POST /v1beta/models/<model>:streamGenerateContent      Gemini (SSE)
//   GET  /requests   every recorded request     POST /reset   forget them
//   POST /config     { ttftMs, chunkMs, chunks, fail }  tune the next answers
//   POST /hook       a webhook target; GET /hooks lists what arrived
import { createServer } from 'node:http';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const port = Number(process.argv[2] ?? 47950);
const dumpDir = process.argv[3] ?? null;
if (dumpDir) mkdirSync(dumpDir, { recursive: true });

const config = { ttftMs: 120, chunkMs: 40, chunks: 8, fail: null };
let requests = [];
let hooks = [];
let counter = 0;

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function readBody(req) {
  return new Promise((resolve) => {
    const parts = [];
    req.on('data', (c) => parts.push(c));
    req.on('end', () => resolve(Buffer.concat(parts)));
  });
}

function pngSize(buf) {
  if (buf.length > 24 && buf.readUInt32BE(0) === 0x89504e47) return { width: buf.readUInt32BE(16), height: buf.readUInt32BE(20) };
  return null;
}

function saveMedia(record, mime, base64) {
  const buf = Buffer.from(base64, 'base64');
  const ext = mime.includes('png') ? 'png' : mime.includes('jpeg') ? 'jpg' : mime.includes('mp4') ? 'mp4' : mime.includes('webp') ? 'webp' : 'bin';
  const entry = { mime, bytes: buf.length, ...(pngSize(buf) ?? {}) };
  if (dumpDir) {
    entry.file = join(dumpDir, `req${String(record.n).padStart(3, '0')}-${record.media.length}.${ext}`);
    writeFileSync(entry.file, buf);
  }
  record.media.push(entry);
}

// Pull the transcript and attachments out of each provider's request shape.
function digestOpenAi(body, record) {
  record.model = body.model;
  record.stream = body.stream === true;
  for (const message of body.messages ?? []) {
    const turn = { role: message.role, text: '', images: 0 };
    if (typeof message.content === 'string') turn.text = message.content;
    else
      for (const part of message.content ?? []) {
        if (part.type === 'text') turn.text += part.text;
        if (part.type === 'image_url') {
          const match = /^data:([^;]+);base64,(.*)$/s.exec(part.image_url?.url ?? '');
          if (match) saveMedia(record, match[1], match[2]);
          turn.images += 1;
        }
      }
    record.turns.push(turn);
  }
}

function digestClaude(body, record) {
  record.model = body.model;
  record.stream = body.stream === true;
  record.system = typeof body.system === 'string' ? body.system : (body.system ?? []).map((b) => b.text).join('');
  record.systemCached = Array.isArray(body.system) && body.system.some((b) => b.cache_control);
  record.params = Object.keys(body).sort();
  for (const message of body.messages ?? []) {
    const turn = { role: message.role, text: '', images: 0 };
    if (typeof message.content === 'string') turn.text = message.content;
    else
      for (const part of message.content ?? []) {
        if (part.type === 'text') turn.text += part.text;
        if (part.type === 'image') {
          saveMedia(record, part.source?.media_type ?? 'image/png', part.source?.data ?? '');
          turn.images += 1;
        }
      }
    record.turns.push(turn);
  }
}

function digestGemini(body, record) {
  record.system = (body.systemInstruction?.parts ?? body.system_instruction?.parts ?? []).map((p) => p.text).join('');
  for (const content of body.contents ?? []) {
    const turn = { role: content.role, text: '', images: 0, videos: 0 };
    for (const part of content.parts ?? []) {
      if (part.text) turn.text += part.text;
      const inline = part.inlineData ?? part.inline_data;
      if (inline) {
        const mime = inline.mimeType ?? inline.mime_type ?? '';
        saveMedia(record, mime, inline.data ?? '');
        if (mime.startsWith('video/')) turn.videos += 1;
        else turn.images += 1;
      }
    }
    record.turns.push(turn);
  }
}

function answerFor(record) {
  const users = record.turns.filter((t) => t.role === 'user');
  const last = users.at(-1) ?? { text: '', images: 0 };
  const images = record.media.filter((m) => m.mime.startsWith('image/')).length;
  const videos = record.media.filter((m) => m.mime.startsWith('video/')).length;
  return `Mock answer ${record.n}\n\nI received **${images} image(s)** and ${videos} video(s) across ${record.turns.length} turn(s).\n\n- Last message: \`${last.text.slice(0, 80).replace(/`/g, "'")}\`\n- Model: ${record.model ?? 'n/a'}\n\n\`\`\`js\nconsole.log('snipa');\n\`\`\`\n`;
}

function chunksOf(text) {
  const size = Math.max(1, Math.ceil(text.length / config.chunks));
  const out = [];
  for (let i = 0; i < text.length; i += size) out.push(text.slice(i, i + size));
  return out;
}

async function stream(req, res, record, frame, finish) {
  res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache', connection: 'keep-alive' });
  let open = true;
  res.on('close', () => {
    open = false;
    if (!record.completed) record.aborted = true;
  });
  await sleep(config.ttftMs);
  for (const piece of chunksOf(answerFor(record))) {
    if (!open) return;
    res.write(frame(piece));
    record.sentChunks += 1;
    await sleep(config.chunkMs);
  }
  if (!open) return;
  record.completed = true;
  res.end(finish());
}

const server = createServer(async (req, res) => {
  const url = new URL(req.url, 'http://localhost');
  const json = (code, value) => {
    res.writeHead(code, { 'content-type': 'application/json' });
    res.end(JSON.stringify(value));
  };
  if (req.method === 'GET' && url.pathname === '/requests') return json(200, requests);
  if (req.method === 'GET' && url.pathname === '/hooks') return json(200, hooks);
  if (req.method === 'GET' && url.pathname === '/health') return json(200, { ok: true });
  if (req.method === 'GET' && url.pathname === '/v1/models') return json(200, { object: 'list', data: [{ id: 'mock-fast', object: 'model' }] });
  if (req.method !== 'POST') return json(404, { error: 'not found' });
  const raw = await readBody(req);
  if (url.pathname === '/reset') {
    requests = [];
    hooks = [];
    counter = 0;
    return json(200, { ok: true });
  }
  let body = {};
  try {
    body = raw.length ? JSON.parse(raw.toString('utf8')) : {};
  } catch {
    return json(400, { error: 'bad json' });
  }
  if (url.pathname === '/config') {
    Object.assign(config, body);
    return json(200, config);
  }
  // A stand-in for a Discord / Slack / plain HTTP webhook.
  if (url.pathname.startsWith('/hook')) {
    hooks.push({ at: Date.now(), path: url.pathname, body });
    return json(200, { ok: true });
  }

  const record = { n: ++counter, path: url.pathname, at: Date.now(), turns: [], media: [], sentChunks: 0, completed: false, aborted: false, headers: { auth: Boolean(req.headers.authorization || req.headers['x-api-key'] || req.headers['x-goog-api-key'] || url.searchParams.get('key')), anthropicVersion: req.headers['anthropic-version'] ?? null } };
  requests.push(record);
  if (config.fail) {
    record.failed = config.fail;
    return json(config.fail, { error: { message: `mock failure ${config.fail}`, type: 'mock' } });
  }

  if (url.pathname.endsWith('/chat/completions')) {
    digestOpenAi(body, record);
    const id = `chatcmpl-mock-${record.n}`;
    if (!record.stream) {
      record.completed = true;
      return json(200, { id, object: 'chat.completion', choices: [{ index: 0, message: { role: 'assistant', content: 'ok' }, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } });
    }
    return stream(
      req,
      res,
      record,
      (piece) => `data: ${JSON.stringify({ id, object: 'chat.completion.chunk', choices: [{ index: 0, delta: { content: piece }, finish_reason: null }] })}\n\n`,
      () => `data: ${JSON.stringify({ id, object: 'chat.completion.chunk', choices: [{ index: 0, delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 100, completion_tokens: 20 } })}\n\ndata: [DONE]\n\n`,
    );
  }

  if (url.pathname.endsWith('/v1/messages')) {
    digestClaude(body, record);
    const event = (type, data) => `event: ${type}\ndata: ${JSON.stringify({ type, ...data })}\n\n`;
    if (!record.stream) {
      record.completed = true;
      return json(200, { id: `msg_mock_${record.n}`, type: 'message', role: 'assistant', model: body.model, content: [{ type: 'text', text: 'ok' }], stop_reason: 'end_turn', usage: { input_tokens: 1, output_tokens: 1 } });
    }
    let started = false;
    return stream(
      req,
      res,
      record,
      (piece) => {
        const head = started
          ? ''
          : event('message_start', { message: { id: `msg_mock_${record.n}`, type: 'message', role: 'assistant', model: body.model, content: [], stop_reason: null, usage: { input_tokens: 100, output_tokens: 0, cache_read_input_tokens: 0 } } }) +
            event('content_block_start', { index: 0, content_block: { type: 'text', text: '' } });
        started = true;
        return head + event('content_block_delta', { index: 0, delta: { type: 'text_delta', text: piece } });
      },
      () => event('content_block_stop', { index: 0 }) + event('message_delta', { delta: { stop_reason: 'end_turn', stop_sequence: null }, usage: { output_tokens: 20 } }) + event('message_stop', {}),
    );
  }

  if (url.pathname.includes(':streamGenerateContent') || url.pathname.includes(':generateContent')) {
    digestGemini(body, record);
    record.model = /models\/([^:]+):/.exec(url.pathname)?.[1];
    record.stream = url.pathname.includes(':streamGenerateContent');
    if (!record.stream) {
      record.completed = true;
      return json(200, { candidates: [{ content: { role: 'model', parts: [{ text: 'ok' }] }, finishReason: 'STOP' }] });
    }
    return stream(
      req,
      res,
      record,
      (piece) => `data: ${JSON.stringify({ candidates: [{ content: { role: 'model', parts: [{ text: piece }] } }] })}\n\n`,
      () => `data: ${JSON.stringify({ candidates: [{ content: { role: 'model', parts: [{ text: '' }] }, finishReason: 'STOP' }], usageMetadata: { promptTokenCount: 100, candidatesTokenCount: 20 } })}\n\n`,
    );
  }
  return json(404, { error: `no mock for ${url.pathname}` });
});

server.listen(port, '127.0.0.1', () => console.log(`mock-llm listening on http://127.0.0.1:${port}`));

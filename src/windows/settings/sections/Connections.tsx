import { useCallback, useEffect, useState } from 'react';
import { Copy, RefreshCw } from 'lucide-react';
import { api, errorMessage } from '../../../lib/ipc';
import type { McpInfo, SendTo } from '../../../lib/types';
import { IconButton, Switch } from '../../../ui/kit';
import { SEND_TO_OPTIONS } from '../constants';
import { Chip, Group, NumberField, Page, PathPicker, Result, Row, SecretField } from '../parts';
import { useStore } from '../store';

function CopyLine({ label, value, shown }: { label: string; value: string; shown?: string }) {
  const [copied, setCopied] = useState(false);
  const copy = async () => {
    await api.copyText(value);
    setCopied(true);
    window.setTimeout(() => setCopied(false), 1500);
  };
  return (
    <div className="set-copyline">
      <span className="meta">{label}</span>
      <code className={shown ? 'truncate' : 'truncate selectable'}>{shown ?? value}</code>
      <IconButton tip={copied ? 'Copied' : `Copy ${label.toLowerCase()}`} size="sm" aria-label={`Copy ${label.toLowerCase()}`} onClick={() => void copy()}><Copy size={14} /></IconButton>
    </div>
  );
}

function McpDetails({ port }: { port: number }) {
  const [info, setInfo] = useState<McpInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = useCallback(() => api.mcpInfo().then((i) => { setInfo(i); setError(null); }, (e) => setError(errorMessage(e))), []);
  useEffect(() => {
    void load();
    // The server restarts after the setting is written; look again once it has had time to.
    const again = window.setTimeout(() => void load(), 900);
    return () => window.clearTimeout(again);
  }, [load, port]);

  if (error) return <div className="set-row-result"><Result ok={false}>{error}</Result></div>;
  if (!info) return null;
  return (
    <div className="set-block">
      <div className="set-block-actions">
        <Chip tone={info.running ? 'ok' : 'warn'}>{info.running ? `Running on port ${info.port}` : 'Not running yet'}</Chip>
        <span className="grow" />
        <IconButton tip="Refresh" size="sm" onClick={() => void load()}><RefreshCw size={14} /></IconButton>
      </div>
      <CopyLine label="URL" value={info.url} />
      {info.token && <CopyLine label="Token" value={info.token} shown={'•'.repeat(24)} />}
      <CopyLine label="Stdio command" value={info.stdioCommand} />
    </div>
  );
}

export function Connections() {
  const { settings: s, update } = useStore();
  const [hasWebhook, setHasWebhook] = useState(false);
  const refreshWebhook = useCallback(async () => setHasWebhook(await api.hasSecret('webhook')), []);
  useEffect(() => {
    void refreshWebhook().catch(() => undefined);
  }, [refreshWebhook]);

  return (
    <Page lead="Where finished answers go, and how other tools can ask Snipa for a capture.">
      <Group title="Send answers to">
        <Row label="Default target" hint="Each Window can override this in Windows.">
          <select className="field set-select" aria-label="Default send to target" value={s.sendTo} onChange={(e) => update((d) => { d.sendTo = e.target.value as SendTo; })}>
            {SEND_TO_OPTIONS.map((o) => <option key={o.value} value={o.value}>{o.label}</option>)}
          </select>
        </Row>
        <Row label="File folder" stack>
          <PathPicker
            path={s.sendToConfig.fileDir}
            emptyLabel={'Documents\\Snipa'}
            pickLabel="Choose folder"
            onPick={async () => {
              const dir = await api.pickFolder('Choose where answers are saved');
              if (dir) update((d) => { d.sendToConfig.fileDir = dir; });
              return dir;
            }}
            onClear={() => update((d) => { d.sendToConfig.fileDir = ''; })}
          />
        </Row>
        <Row label="Obsidian note" hint="Each answer and its image are added to the end of this note." stack>
          <PathPicker
            path={s.sendToConfig.obsidianNote}
            emptyLabel="No note chosen"
            pickLabel="Choose note"
            onPick={async () => {
              const file = await api.pickMarkdownFile('Choose the note answers are added to');
              if (file) update((d) => { d.sendToConfig.obsidianNote = file; });
              return file;
            }}
          />
        </Row>
        <Row label="Webhook URL" hint="For Discord, Slack or any HTTP endpoint. Kept in Windows Credential Manager and never shown again." stack>
          <SecretField name="webhook" saved={hasWebhook} label="Webhook URL" savedLabel="Webhook saved" placeholder="Paste the webhook URL" onChanged={refreshWebhook} />
        </Row>
      </Group>

      <Group title="MCP server">
        <Row label="Run the local MCP server" hint="Lets agents on this PC, such as Claude Code, list your Windows and request a capture. Off unless you turn it on.">
          <Switch label="Run the local MCP server" checked={s.mcp.enabled} onChange={(on) => update((d) => { d.mcp.enabled = on; })} />
        </Row>
        <Row label="Ask before every capture" hint="Snipa shows a prompt each time an agent asks for pixels.">
          <Switch label="Ask before every capture" checked={s.mcp.requireApproval} onChange={(on) => update((d) => { d.mcp.requireApproval = on; })} />
        </Row>
        <Row label="Port">
          <NumberField label="MCP port" min={1024} max={65535} value={s.mcp.port} onChange={(port) => update((d) => { d.mcp.port = port; }, { debounce: true })} />
        </Row>
        {s.mcp.enabled && <McpDetails port={s.mcp.port} />}
      </Group>
    </Page>
  );
}

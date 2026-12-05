import { useCallback, useEffect, useRef, useState } from 'react';
import { api, errorMessage, on } from '../../../lib/ipc';
import type { UpdateInfo, UpdateProgress } from '../../../lib/types';
import { Button } from '../../../ui/kit';
import { PROJECT_URL } from '../constants';
import { Chip, Group, Page, Row } from '../parts';
import { useStore } from '../store';

type Phase =
  | { kind: 'idle' }
  | { kind: 'checking' }
  | { kind: 'result'; info: UpdateInfo }
  | { kind: 'installing'; progress: UpdateProgress | null }
  | { kind: 'error'; message: string };

const megabytes = (n: number) => `${(n / (1024 * 1024)).toFixed(1)} MB`;

const STAGE_TEXT: Record<string, string> = { downloading: 'Downloading', verifying: 'Verifying the download', installing: 'Installing; Snipa will restart' };

/** Checks GitHub Releases for a newer Snipa and, on request, installs it in place. */
function Updates() {
  const { settings } = useStore();
  const localOnly = settings.privacy.localOnly;
  const [phase, setPhase] = useState<Phase>({ kind: 'idle' });
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  const check = useCallback(async () => {
    setPhase({ kind: 'checking' });
    try {
      const info = await api.checkForUpdate();
      if (mounted.current) setPhase({ kind: 'result', info });
    } catch (e) {
      if (mounted.current) setPhase({ kind: 'error', message: errorMessage(e) });
    }
  }, []);

  // Look once when the page opens, unless Local only mode forbids the network.
  useEffect(() => {
    if (!localOnly) void check();
  }, [localOnly, check]);

  useEffect(() => on('snipa://update', (progress) => {
    setPhase((p) => (p.kind === 'installing' ? { kind: 'installing', progress } : p));
  }), []);

  const install = async () => {
    setPhase({ kind: 'installing', progress: null });
    try {
      await api.installUpdate();
    } catch (e) {
      if (mounted.current) setPhase({ kind: 'error', message: errorMessage(e) });
    }
  };

  const busy = phase.kind === 'checking' || phase.kind === 'installing';
  const info = phase.kind === 'result' ? phase.info : null;

  let hint: string;
  let chip: { tone: 'ok' | 'warn' | 'alert' | 'quiet'; text: string } | null = null;
  if (localOnly) {
    hint = 'Local only mode is on, so Snipa will not contact GitHub. Turn it off in Privacy to check for updates.';
  } else if (phase.kind === 'checking') {
    hint = 'Looking for a newer release on GitHub…';
  } else if (phase.kind === 'error') {
    hint = phase.message;
    chip = { tone: 'alert', text: 'Not checked' };
  } else if (phase.kind === 'installing') {
    const p = phase.progress;
    const stage = STAGE_TEXT[p?.stage ?? 'downloading'] ?? 'Working';
    hint = p && p.stage === 'downloading' && p.total > 0 ? `${stage}… ${megabytes(p.downloaded)} of ${megabytes(p.total)}` : `${stage}…`;
  } else if (info?.available) {
    hint = info.installable
      ? `Version ${info.latest} is out${info.size ? ` (${megabytes(info.size)})` : ''}. Snipa downloads it, checks it, then restarts into the new version.`
      : `Version ${info.latest} is out, but it has no Windows installer attached. Get it from the release page.`;
    chip = { tone: 'warn', text: `${info.latest} available` };
  } else if (info) {
    hint = 'You have the newest release.';
    chip = { tone: 'ok', text: 'Up to date' };
  } else {
    hint = 'Checks the project’s GitHub releases.';
  }

  return (
    <Group title="Updates">
      <Row label="Software updates" hint={hint}>
        {chip && <Chip tone={chip.tone}>{chip.text}</Chip>}
        {info?.available && info.installable ? (
          <Button variant="primary" size="sm" disabled={busy} onClick={() => void install()}>Update to {info.latest}</Button>
        ) : info?.available && info.releaseUrl ? (
          <Button size="sm" onClick={() => void api.openUrl(info.releaseUrl)}>Open release page</Button>
        ) : (
          <Button size="sm" disabled={busy || localOnly} onClick={() => void check()}>Check for updates</Button>
        )}
      </Row>
      {info?.available && info.notes && (
        <Row label="What’s new" stack>
          <pre className="meta selectable" style={{ margin: 0, whiteSpace: 'pre-wrap', fontFamily: 'inherit', maxHeight: 180, overflow: 'auto' }}>{info.notes}</pre>
        </Row>
      )}
    </Group>
  );
}

export function About() {
  const { version } = useStore();
  return (
    <Page lead="Snipa is a snipping tool for Windows 11 with live AI Windows.">
      <Group>
        <Row label="Version"><span className="mono selectable">{version}</span></Row>
        <Row label="Author"><span>Chase Cowan</span></Row>
        <Row label="License" hint="Source-available for noncommercial use. Sharing and modifying are allowed; commercial use needs a written license from the author."><span>PolyForm Noncommercial 1.0.0</span></Row>
        {PROJECT_URL && (
          <Row label="Project" hint="Source code, issues and build instructions.">
            <a href={PROJECT_URL} onClick={(e) => { e.preventDefault(); void api.openUrl(PROJECT_URL); }}>Open on GitHub</a>
          </Row>
        )}
      </Group>
      <Updates />
    </Page>
  );
}

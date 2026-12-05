import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { FolderOpen, FolderPlus, RefreshCw, Trash2 } from 'lucide-react';
import { api, errorMessage, viewParams } from '../../../lib/ipc';
import type { FolderActions, FolderConfig, FolderConfigDoc, FolderEntry } from '../../../lib/types';
import { Button, Switch } from '../../../ui/kit';
import { Group, Page, Result, Row } from '../parts';

export const MAX_FOLDER_CONTEXT_CHARS = 8000;
const STARTER_CONTEXT_BODY = '<!-- Snipa folder settings. Edit in Snipa > Settings > Folders or here. Agents may read this file. -->\n';

interface FolderDraft {
  exists: boolean;
  config: FolderConfig;
  body: string;
  baseBody: string;
  modifiedAt: number;
  error: string | null;
  conflict: null | { kind: 'changed'; incoming: FolderConfigDoc } | { kind: 'deleted' };
}

function folderKey(path: string): string {
  let s = path.trim().replace(/\//g, '\\');
  while (s.endsWith('\\')) {
    if (s.length === 1 || (s.length === 3 && s[1] === ':' && /[a-z]/i.test(s[0]))) break;
    s = s.slice(0, -1);
  }
  return s.toLowerCase();
}

function sameConfig(a: FolderConfig, b: FolderConfig): boolean {
  return a.ai === b.ai && a.actions.snip === b.actions.snip && a.actions.text === b.actions.text && a.actions.redact === b.actions.redact;
}

function toDraft(doc: FolderConfigDoc): FolderDraft {
  return {
    exists: doc.exists,
    config: doc.config,
    body: doc.body,
    baseBody: doc.body,
    modifiedAt: doc.modifiedAt,
    error: doc.error,
    conflict: null,
  };
}

/** One-line plain-English summary of the §4 behavior matrix for the chosen toggles. */
export function describeFolderOutput(config: FolderConfig): string {
  const { snip, text, redact } = config.actions;
  const ai = config.ai;
  if (!snip && !text && !redact && !ai) {
    return 'All actions and AI are off — captures save legacy Window PNGs and run AI as usual.';
  }
  if (!text && !ai) {
    return redact
      ? 'Each capture writes one redacted PNG image (plain if no PII is found).'
      : 'Each capture writes one PNG image and nothing else.';
  }
  if (text && !ai) {
    if (redact) return 'Each capture writes one Markdown file with the redacted image and redacted OCR text.';
    if (snip) return 'Each capture writes one Markdown file with the image and OCR text.';
    return 'Each capture writes one Markdown file with OCR text only.';
  }
  const hasImage = snip || redact || !text;
  if (hasImage && text) {
    return redact
      ? 'Each capture writes one Markdown file with the redacted image, redacted OCR text, and the AI answer.'
      : 'Each capture writes one Markdown file with the image, OCR text, and the AI answer.';
  }
  if (hasImage) {
    return redact
      ? 'Each capture writes one Markdown file with the redacted image and the AI answer.'
      : 'Each capture writes one Markdown file with the image and the AI answer.';
  }
  return 'Each capture writes one Markdown file with OCR text and the AI answer.';
}

function charLength(text: string): number {
  let n = 0;
  for (const _ of text) n += 1;
  return n;
}

export function Folders() {
  const initialFolder = useMemo(() => viewParams().folder?.trim() || null, []);
  const [folders, setFolders] = useState<FolderEntry[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [selected, setSelected] = useState<string | null>(initialFolder);
  const [drafts, setDrafts] = useState<Record<string, FolderDraft>>({});
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<{ ok: boolean; text: string } | null>(null);

  const draftsRef = useRef(drafts);
  draftsRef.current = drafts;

  const patchDraft = useCallback((path: string, patch: Partial<FolderDraft>) => {
    setDrafts((prev) => (prev[path] ? { ...prev, [path]: { ...prev[path], ...patch } } : prev));
  }, []);

  const syncFolderEntry = useCallback((doc: FolderConfigDoc) => {
    setFolders((prev) => {
      const key = folderKey(doc.path);
      const existing = prev.find((f) => folderKey(f.path) === key);
      const next: FolderEntry = {
        path: existing?.path ?? doc.path,
        lastUsed: Date.now(),
        hasConfig: doc.exists,
        config: doc.exists && !doc.error ? doc.config : null,
        error: doc.error,
      };
      const idx = prev.findIndex((f) => folderKey(f.path) === key);
      if (idx === -1) return [next, ...prev];
      return prev.map((f, i) => (i === idx ? next : f));
    });
  }, []);

  useEffect(() => {
    let live = true;
    api.listFolders().then(
      (list) => {
        if (!live) return;
        let nextList = list;
        let nextSelected: string | null = list[0]?.path ?? null;
        if (initialFolder) {
          const match = list.find((f) => folderKey(f.path) === folderKey(initialFolder));
          if (match) {
            nextSelected = match.path;
          } else {
            nextList = [{ path: initialFolder, lastUsed: Date.now(), hasConfig: false, config: null, error: null }, ...list];
            nextSelected = initialFolder;
          }
        }
        setFolders(nextList);
        setSelected(nextSelected);
        setLoaded(true);
      },
      (e) => {
        if (!live) return;
        setResult({ ok: false, text: errorMessage(e) });
        setLoaded(true);
      },
    );
    return () => {
      live = false;
    };
  }, [initialFolder]);

  const draft = selected ? drafts[selected] : undefined;

  // Read the selected folder's snipa.md when opened for the first time.
  useEffect(() => {
    if (!selected || drafts[selected]) return;
    let live = true;
    api.readFolderConfig(selected).then(
      (doc) => {
        if (!live) return;
        setDrafts((prev) => (prev[selected] ? prev : { ...prev, [selected]: toDraft(doc) }));
        syncFolderEntry(doc);
      },
      (e) => live && setResult({ ok: false, text: errorMessage(e) }),
    );
    return () => {
      live = false;
    };
  }, [selected, drafts, syncFolderEntry]);

  // Re-check disk when the Settings window regains focus so external edits surface cleanly.
  const checkDisk = useCallback((path: string) => {
    void api.readFolderConfig(path).then((doc) => {
      setDrafts((prev) => {
        const now = prev[path];
        if (!now) return { ...prev, [path]: toDraft(doc) };
        const dirty = now.body !== now.baseBody;
        if (!dirty) {
          if (doc.modifiedAt === now.modifiedAt && doc.exists === now.exists && doc.body === now.body && doc.error === now.error && sameConfig(doc.config, now.config)) {
            return prev;
          }
          return { ...prev, [path]: toDraft(doc) };
        }
        if (!doc.exists && now.exists) {
          return { ...prev, [path]: { ...now, exists: false, conflict: { kind: 'deleted' } } };
        }
        if (doc.error) {
          return { ...prev, [path]: { ...now, error: doc.error, modifiedAt: doc.modifiedAt } };
        }
        const changedOnDisk = doc.modifiedAt !== now.modifiedAt || doc.body !== now.baseBody || !sameConfig(doc.config, now.config);
        if (!changedOnDisk) return prev;
        if (doc.body === now.body && sameConfig(doc.config, now.config)) {
          return { ...prev, [path]: { ...now, baseBody: doc.body, modifiedAt: doc.modifiedAt, error: null, conflict: null } };
        }
        return { ...prev, [path]: { ...now, error: null, conflict: { kind: 'changed', incoming: doc } } };
      });
      syncFolderEntry(doc);
    }, () => undefined);
  }, [syncFolderEntry]);

  useEffect(() => {
    if (!selected) return;
    const onFocus = () => checkDisk(selected);
    window.addEventListener('focus', onFocus);
    return () => window.removeEventListener('focus', onFocus);
  }, [selected, checkDisk]);

  const act = async (work: () => Promise<string | null>) => {
    setBusy(true);
    setResult(null);
    try {
      const msg = await work();
      if (msg) setResult({ ok: true, text: msg });
    } catch (e) {
      setResult({ ok: false, text: errorMessage(e) });
    } finally {
      setBusy(false);
    }
  };

  const addFolder = async () => {
    const picked = await api.pickFolder('Add folder for Folder Actions').catch(() => null);
    if (!picked) return;
    setResult(null);
    const doc = await api.readFolderConfig(picked);
    syncFolderEntry(doc);
    setDrafts((prev) => ({ ...prev, [picked]: toDraft(doc) }));
    setSelected(picked);
  };

  const createConfig = () => act(async () => {
    if (!selected) return null;
    const doc = await api.createFolderConfig(selected);
    setDrafts((prev) => ({ ...prev, [selected]: toDraft(doc) }));
    syncFolderEntry(doc);
    return 'Created snipa.md';
  });

  const persistConfig = (nextConfig: FolderConfig) => {
    if (!selected || !draft || draft.error || draft.conflict) return;
    const bodyToSave = !draft.exists && draft.body === '' ? STARTER_CONTEXT_BODY : draft.body;
    const count = charLength(bodyToSave);
    if (count > MAX_FOLDER_CONTEXT_CHARS) {
      patchDraft(selected, { config: nextConfig });
      setResult({ ok: false, text: `Context exceeds ${MAX_FOLDER_CONTEXT_CHARS.toLocaleString()} characters.` });
      return;
    }
    patchDraft(selected, { config: nextConfig });
    void act(async () => {
      const doc = await api.saveFolderConfig(selected, nextConfig, bodyToSave);
      setDrafts((prev) => {
        const current = prev[selected];
        const stillDirty = current && current.body !== bodyToSave;
        return {
          ...prev,
          [selected]: {
            exists: doc.exists,
            config: doc.config,
            body: stillDirty ? current.body : doc.body,
            baseBody: doc.body,
            modifiedAt: doc.modifiedAt,
            error: doc.error,
            conflict: null,
          },
        };
      });
      syncFolderEntry(doc);
      return 'Saved';
    });
  };

  const toggleAction = (key: keyof FolderActions, checked: boolean) => {
    if (!draft) return;
    persistConfig({ ...draft.config, actions: { ...draft.config.actions, [key]: checked } });
  };

  const toggleAi = (checked: boolean) => {
    if (!draft) return;
    persistConfig({ ...draft.config, ai: checked });
  };

  const saveContext = () => act(async () => {
    if (!selected || !draft) return null;
    const bodyToSave = !draft.exists && draft.body === '' ? STARTER_CONTEXT_BODY : draft.body;
    const count = charLength(bodyToSave);
    if (count > MAX_FOLDER_CONTEXT_CHARS) {
      throw new Error(`Context must be ${MAX_FOLDER_CONTEXT_CHARS.toLocaleString()} characters or fewer.`);
    }
    const doc = await api.saveFolderConfig(selected, draft.config, bodyToSave);
    setDrafts((prev) => ({ ...prev, [selected]: toDraft(doc) }));
    syncFolderEntry(doc);
    return 'Saved';
  });

  const forget = () => act(async () => {
    if (!selected) return null;
    const removed = selected;
    await api.forgetFolder(removed);
    const key = folderKey(removed);
    const remaining = folders.filter((f) => folderKey(f.path) !== key);
    setFolders(remaining);
    setDrafts(({ [removed]: _gone, ...rest }) => rest);
    setSelected(remaining[0]?.path ?? null);
    return 'Removed folder from list';
  });

  const charCount = draft ? charLength(draft.body) : 0;
  const overLimit = charCount > MAX_FOLDER_CONTEXT_CHARS;
  const isDirty = draft ? draft.body !== draft.baseBody : false;
  const controlsLocked = Boolean(draft?.error || draft?.conflict);

  return (
    <Page lead="Configure what Snipa writes into each capture folder via snipa.md, along with optional Markdown context for AI captures.">
      <Group>
        <Row label="Folder" stack>
          <div className="set-folder-bar">
            <select
              className="field set-folder-select"
              aria-label="Folder"
              value={selected ?? ''}
              disabled={!loaded || folders.length === 0}
              onChange={(e) => { setSelected(e.target.value || null); setResult(null); }}
            >
              {folders.length === 0 ? (
                <option value="">No folders saved yet</option>
              ) : (
                folders.map((f) => (
                  <option key={f.path} value={f.path}>
                    {f.path}{f.error ? ' (invalid snipa.md)' : !f.hasConfig ? ' (no snipa.md)' : ''}
                  </option>
                ))
              )}
            </select>
            <Button size="sm" onClick={() => void addFolder()}><FolderPlus size={14} />Add folder…</Button>
            {selected && (
              <>
                <Button size="sm" variant="ghost" onClick={() => void api.openFolder(selected)}><FolderOpen size={14} />Open in Explorer</Button>
                <Button size="sm" variant="ghost" disabled={busy} onClick={() => void forget()}><Trash2 size={14} />Forget folder</Button>
              </>
            )}
          </div>
        </Row>
      </Group>

      {selected && draft ? (
        <>
          {draft.error && (
            <div className="set-banner" role="alert">
              <span>
                Could not parse <span className="mono">snipa.md</span> ({draft.error}). Captures treat this folder as unconfigured and Snipa will not overwrite it.
              </span>
              <Button size="sm" onClick={() => checkDisk(selected)}><RefreshCw size={14} />Reload</Button>
              <Button size="sm" variant="ghost" onClick={() => void api.openFolder(selected)}>Open in Explorer</Button>
            </div>
          )}

          {!draft.exists && !draft.error && (
            <div className="set-banner set-banner--quiet" role="status">
              <span>This folder has no <span className="mono">snipa.md</span> yet — captures save legacy Window PNGs and run AI as usual.</span>
              <Button size="sm" variant="primary" disabled={busy} onClick={() => void createConfig()}>Create snipa.md</Button>
            </div>
          )}

          <Group title="Actions">
            <Row label="Capture steps" hint="Select what each Window capture produces in this folder." stack>
              <div className="set-checks" role="group" aria-label="Capture actions">
                <label className="set-check">
                  <input
                    type="checkbox"
                    checked={draft.config.actions.snip}
                    disabled={busy || controlsLocked}
                    onChange={(e) => toggleAction('snip', e.target.checked)}
                  />
                  <span>Snip</span>
                </label>
                <label className="set-check">
                  <input
                    type="checkbox"
                    checked={draft.config.actions.text}
                    disabled={busy || controlsLocked}
                    onChange={(e) => toggleAction('text', e.target.checked)}
                  />
                  <span>Text</span>
                </label>
                <label className="set-check">
                  <input
                    type="checkbox"
                    checked={draft.config.actions.redact}
                    disabled={busy || controlsLocked}
                    onChange={(e) => toggleAction('redact', e.target.checked)}
                  />
                  <span>Redact</span>
                </label>
              </div>
              <p className="meta set-folder-summary">{describeFolderOutput(draft.config)}</p>
            </Row>
            <Row label="AI" hint="Run the Window's model on each capture and append its answer under ## Answer.">
              <Switch
                label="AI"
                checked={draft.config.ai}
                disabled={busy || controlsLocked}
                onChange={toggleAi}
              />
            </Row>
          </Group>

          <Group title="Folder context" note="Sent to the model after the Window's protocol whenever AI is on for this folder. Saved in the body of snipa.md.">
            <div className="set-folder-editor">
              {draft.conflict?.kind === 'changed' && (
                <div className="set-banner" role="alert">
                  <span><span className="mono">snipa.md</span> changed on disk while you had unsaved edits.</span>
                  <Button size="sm" onClick={() => patchDraft(selected, toDraft(draft.conflict!.kind === 'changed' ? draft.conflict!.incoming : { path: selected, exists: true, config: draft.config, body: draft.body, error: null, modifiedAt: draft.modifiedAt }))}>Load the new version</Button>
                  <Button size="sm" variant="ghost" onClick={() => patchDraft(selected, { baseBody: draft.conflict!.kind === 'changed' ? draft.conflict!.incoming.body : draft.baseBody, modifiedAt: draft.conflict!.kind === 'changed' ? draft.conflict!.incoming.modifiedAt : draft.modifiedAt, conflict: null })}>Keep my edits</Button>
                </div>
              )}
              {draft.conflict?.kind === 'deleted' && (
                <div className="set-banner" role="alert">
                  <span><span className="mono">snipa.md</span> was deleted on disk. Save to restore it with your context.</span>
                  <Button size="sm" variant="ghost" onClick={() => checkDisk(selected)}>Discard my edits</Button>
                </div>
              )}
              <textarea
                className="field mono set-folder-text"
                aria-label="Folder context"
                spellCheck={false}
                placeholder="Optional Markdown notes or instructions for AI captures in this folder…"
                disabled={Boolean(draft.error)}
                value={draft.body}
                onChange={(e) => patchDraft(selected, { body: e.target.value })}
                onKeyDown={(e) => {
                  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
                    e.preventDefault();
                    if (!busy && !overLimit && !draft.error) void saveContext();
                  }
                }}
              />
              <div className="set-folder-actions">
                <Button
                  size="sm"
                  variant={isDirty || draft.conflict ? 'primary' : 'plain'}
                  disabled={busy || overLimit || Boolean(draft.error) || (!isDirty && !draft.conflict)}
                  onClick={() => void saveContext()}
                >
                  Save
                </Button>
                {isDirty && <span className="set-dot" role="img" aria-label="Unsaved changes" />}
                <span className={overLimit ? 'meta set-error' : 'meta faint'}>
                  {charCount.toLocaleString()} / {MAX_FOLDER_CONTEXT_CHARS.toLocaleString()}
                </span>
                <span className="grow" />
                {overLimit ? (
                  <Result ok={false}>Context exceeds {MAX_FOLDER_CONTEXT_CHARS.toLocaleString()} characters.</Result>
                ) : (
                  result && <Result ok={result.ok}>{result.text}</Result>
                )}
              </div>
            </div>
          </Group>
        </>
      ) : (
        <Group>
          <p className="set-empty muted">
            {loaded ? 'No folders yet. Choose a folder in a Window chat panel or click Add folder… above.' : 'Loading folders…'}
          </p>
        </Group>
      )}
    </Page>
  );
}

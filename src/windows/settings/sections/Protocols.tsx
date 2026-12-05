import { type FormEvent, useEffect, useRef, useState } from 'react';
import { FolderOpen, Plus } from 'lucide-react';
import { api, errorMessage } from '../../../lib/ipc';
import type { ProtocolInfo } from '../../../lib/types';
import { Button } from '../../../ui/kit';
import { ConfirmButton, Group, Page, Result, Row } from '../parts';
import { useStore } from '../store';

/** One protocol open in the editor: what the user has typed against what is on disk. */
interface Draft {
  text: string;
  /** The file's text when it was last read or saved. */
  base: string;
  /** The file's `modifiedAt` that `base` belongs to. */
  at: number;
  /** Set when the file changed (or vanished) on disk under unsaved text. */
  conflict: null | { kind: 'changed'; incoming: string } | { kind: 'deleted' };
}

/** File stem for a typed name: lower case words joined the way the built in files are. */
export function protocolSlug(name: string): string {
  return name.trim().toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '');
}

export function Protocols() {
  const { settings: s, protocols, setProtocols, update } = useStore();
  const [selected, setSelected] = useState<string | null>(null);
  const [drafts, setDrafts] = useState<Record<string, Draft>>({});
  const [creating, setCreating] = useState(false);
  const [newName, setNewName] = useState('');
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<{ ok: boolean; text: string } | null>(null);
  const draftsRef = useRef(drafts);
  draftsRef.current = drafts;

  const patchDraft = (name: string, patch: Partial<Draft>) => setDrafts((d) => (d[name] ? { ...d, [name]: { ...d[name], ...patch } } : d));

  useEffect(() => {
    api.listProtocols().then(setProtocols, (e) => setResult({ ok: false, text: errorMessage(e) }));
  }, [setProtocols]);

  const current: ProtocolInfo | undefined = protocols.find((p) => p.name === selected);
  const draft = selected ? drafts[selected] : undefined;
  const dirty = (name: string) => drafts[name] !== undefined && drafts[name].text !== drafts[name].base;

  // Keep a valid selection as the list changes.
  useEffect(() => {
    // A protocol with unsaved text stays open even after its file is gone.
    const open = selected ? drafts[selected] : undefined;
    if (selected && (protocols.some((p) => p.name === selected) || (open && open.text !== open.base))) return;
    setSelected(protocols.find((p) => p.name === s.defaultProtocol)?.name ?? protocols[0]?.name ?? null);
  }, [protocols, selected, drafts, s.defaultProtocol]);

  // Read a protocol the first time it is opened.
  useEffect(() => {
    if (!selected || drafts[selected] || !current) return;
    let live = true;
    const at = current.modifiedAt;
    api.readProtocol(selected).then(
      (text) => live && setDrafts((d) => (d[selected] ? d : { ...d, [selected]: { text, base: text, at, conflict: null } })),
      (e) => live && setResult({ ok: false, text: errorMessage(e) }),
    );
    return () => {
      live = false;
    };
  }, [selected, current, drafts]);

  // The list changed (here or in another editor): reconcile every open draft with the disk.
  useEffect(() => {
    let live = true;
    for (const [name, d] of Object.entries(draftsRef.current)) {
      const info = protocols.find((p) => p.name === name);
      const changed = d.text !== d.base;
      if (!info) {
        // Unsaved text outlives its file; a clean draft just goes away with it.
        if (changed) patchDraft(name, { conflict: { kind: 'deleted' } });
        else setDrafts(({ [name]: _gone, ...rest }) => rest);
        continue;
      }
      if (info.modifiedAt === d.at && d.conflict?.kind !== 'deleted') continue;
      void api.readProtocol(name).then((disk) => {
        if (!live) return;
        setDrafts((all) => {
          const now = all[name];
          if (!now) return all;
          const unsaved = now.text !== now.base;
          // Same text as on disk, or nothing unsaved: just follow the file.
          if (!unsaved || disk === now.text || disk === now.base) return { ...all, [name]: { text: unsaved && disk !== now.text ? now.text : disk, base: disk, at: info.modifiedAt, conflict: null } };
          return { ...all, [name]: { ...now, at: info.modifiedAt, conflict: { kind: 'changed', incoming: disk } } };
        });
      }, () => undefined);
    }
    return () => {
      live = false;
    };
  }, [protocols]);

  const act = async (work: () => Promise<string>) => {
    setBusy(true);
    setResult(null);
    try {
      setResult({ ok: true, text: await work() });
    } catch (e) {
      setResult({ ok: false, text: errorMessage(e) });
    } finally {
      setBusy(false);
    }
  };

  const save = () => act(async () => {
    if (!selected || !draft) return '';
    const text = draft.text;
    await api.writeProtocol(selected, text);
    patchDraft(selected, { base: text, conflict: null });
    return 'Saved';
  });
  const reset = () => act(async () => {
    if (!selected) return '';
    await api.resetProtocol(selected);
    const text = await api.readProtocol(selected);
    patchDraft(selected, { text, base: text, conflict: null });
    return 'Reset to the original text';
  });
  const remove = () => act(async () => {
    if (!selected) return '';
    const name = selected;
    await api.deleteProtocol(name);
    setDrafts(({ [name]: _gone, ...rest }) => rest);
    setProtocols(await api.listProtocols());
    setSelected(null);
    return 'Deleted';
  });
  const create = (e: FormEvent) => {
    e.preventDefault();
    const slug = protocolSlug(newName);
    if (!slug) return setResult({ ok: false, text: 'Give the protocol a name with at least one letter or number.' });
    if (protocols.some((p) => p.name === slug)) return setResult({ ok: false, text: `A protocol named ${slug} already exists.` });
    const title = newName.trim();
    void act(async () => {
      await api.writeProtocol(slug, `# ${title}\n\nSay how Snipa should answer a capture. Put the answer first and keep it short.\n`);
      setProtocols(await api.listProtocols());
      setSelected(slug);
      setCreating(false);
      setNewName('');
      return `Created ${slug}.md`;
    });
  };

  return (
    <Page lead="A protocol is the short Markdown instruction sent with every capture. They are plain files you can also edit in any editor.">
      <Group>
        <Row label="Default protocol" hint="Used by every Window that has no protocol of its own.">
          <select className="field set-select" aria-label="Default protocol" value={s.defaultProtocol} onChange={(e) => update((d) => { d.defaultProtocol = e.target.value; })}>
            {protocols.map((p) => <option key={p.name} value={p.name}>{p.title}</option>)}
          </select>
        </Row>
      </Group>

      <div className="set-proto">
        <div className="set-proto-list">
          <ul role="listbox" aria-label="Protocols">
            {protocols.map((p) => (
              <li key={p.name} role="option" aria-selected={p.name === selected}>
                <button type="button" aria-current={p.name === selected} onClick={() => { setSelected(p.name); setResult(null); }}>
                  <span className="truncate">{p.title}</span>
                  {dirty(p.name) && <span className="set-dot" role="img" aria-label="Unsaved changes" />}
                  {!p.builtin && <span className="meta">Custom</span>}
                </button>
              </li>
            ))}
          </ul>
          {creating ? (
            <form className="set-proto-new" onSubmit={create}>
              <input className="field" autoFocus aria-label="New protocol name" placeholder="Name, such as Meeting notes" value={newName} onChange={(e) => setNewName(e.target.value)} onKeyDown={(e) => e.key === 'Escape' && setCreating(false)} />
              <div className="row">
                <Button type="submit" size="sm" disabled={busy || !newName.trim()}>Create</Button>
                <Button size="sm" variant="ghost" onClick={() => setCreating(false)}>Cancel</Button>
              </div>
            </form>
          ) : (
            <div className="set-proto-list-actions">
              <Button size="sm" onClick={() => { setCreating(true); setResult(null); }}><Plus size={14} />New protocol</Button>
              <Button size="sm" variant="ghost" onClick={() => void api.openProtocolsFolder()}><FolderOpen size={14} />Open folder</Button>
            </div>
          )}
        </div>

        <div className="set-proto-editor">
          {selected && draft ? (
            <>
              {draft.conflict?.kind === 'changed' && (
                <div className="set-banner" role="alert">
                  <span>This file changed on disk while you were editing it.</span>
                  <Button size="sm" onClick={() => patchDraft(selected, { text: draft.conflict?.kind === 'changed' ? draft.conflict.incoming : draft.text, base: draft.conflict?.kind === 'changed' ? draft.conflict.incoming : draft.base, conflict: null })}>Load the new version</Button>
                  <Button size="sm" variant="ghost" onClick={() => patchDraft(selected, { base: draft.conflict?.kind === 'changed' ? draft.conflict.incoming : draft.base, conflict: null })}>Keep my text</Button>
                </div>
              )}
              {draft.conflict?.kind === 'deleted' && (
                <div className="set-banner" role="alert">
                  <span>This file was deleted on disk. Save to bring it back with your text.</span>
                  <Button size="sm" variant="ghost" onClick={() => { setDrafts(({ [selected]: _gone, ...rest }) => rest); setSelected(null); }}>Discard my text</Button>
                </div>
              )}
              <textarea
                className="field mono set-proto-text"
                aria-label={`${current?.title ?? selected} protocol text`}
                spellCheck={false}
                value={draft.text}
                onChange={(e) => patchDraft(selected, { text: e.target.value })}
                onKeyDown={(e) => {
                  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
                    e.preventDefault();
                    if (!busy) void save();
                  }
                }}
              />
              <div className="set-proto-actions">
                <Button size="sm" variant={dirty(selected) || draft.conflict ? 'primary' : 'plain'} disabled={busy || (!dirty(selected) && !draft.conflict)} onClick={() => void save()}>Save</Button>
                {current?.builtin && <ConfirmButton label="Reset" confirmLabel="Reset to the original text" disabled={busy} onConfirm={() => void reset()} />}
                {current && !current.builtin && <ConfirmButton label="Delete" confirmLabel="Delete this protocol" disabled={busy} onConfirm={() => void remove()} />}
                <span className="meta mono faint">{selected}.md</span>
                <span className="grow" />
                {result && <Result ok={result.ok}>{result.text}</Result>}
              </div>
            </>
          ) : (
            <p className="set-empty muted">{protocols.length === 0 ? 'No protocols yet. Create one to get started.' : result && !result.ok ? result.text : 'Opening protocol'}</p>
          )}
        </div>
      </div>
    </Page>
  );
}

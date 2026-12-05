import { api } from '../../../lib/ipc';
import { Segmented, Switch } from '../../../ui/kit';
import { CLASSIC_MODES } from '../constants';
import { Group, Page, PathPicker, Row } from '../parts';
import { useStore } from '../store';

const DELAYS = [{ value: 0, label: 'None' }, { value: 3, label: '3 s' }, { value: 5, label: '5 s' }, { value: 10, label: '10 s' }] as const;

export function Classic() {
  const { settings: s, update } = useStore();
  const c = s.classic;
  return (
    <Page lead="A plain screenshot with no AI in between.">
      <Group title="Capture">
        <Row label="Default mode">
          <Segmented label="Default mode" value={c.mode} options={CLASSIC_MODES} onChange={(mode) => update((d) => { d.classic.mode = mode; })} />
        </Row>
        <Row label="Delay" hint="Time to open a menu before the screen freezes.">
          <Segmented label="Delay" value={c.delayS} options={DELAYS} onChange={(delay) => update((d) => { d.classic.delayS = delay; })} />
        </Row>
      </Group>
      <Group title="After a snip">
        <Row label="Copy to clipboard">
          <Switch label="Copy to clipboard" checked={c.autoCopy} onChange={(on) => update((d) => { d.classic.autoCopy = on; })} />
        </Row>
        <Row label="Save every snip">
          <Switch label="Save every snip" checked={c.autoSave} onChange={(on) => update((d) => { d.classic.autoSave = on; })} />
        </Row>
        <Row label="Save folder" stack>
          <PathPicker
            path={c.saveDir}
            emptyLabel={'Pictures\\Screenshots'}
            pickLabel="Choose folder"
            onPick={async () => {
              const dir = await api.pickFolder('Choose where snips are saved');
              if (dir) update((d) => { d.classic.saveDir = dir; });
              return dir;
            }}
            onClear={() => update((d) => { d.classic.saveDir = ''; })}
          />
        </Row>
        <Row label="Show the snip toast" hint="A small preview with Edit, Copy text, Pin and Ask AI.">
          <Switch label="Show the snip toast" checked={c.showToast} onChange={(on) => update((d) => { d.classic.showToast = on; })} />
        </Row>
      </Group>
    </Page>
  );
}

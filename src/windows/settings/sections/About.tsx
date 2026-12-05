import { api } from '../../../lib/ipc';
import { PROJECT_URL } from '../constants';
import { Group, Page, Row } from '../parts';
import { useStore } from '../store';

export function About() {
  const { version } = useStore();
  return (
    <Page lead="Snipa is a snipping tool for Windows 11 with live AI Windows.">
      <Group>
        <Row label="Version"><span className="mono selectable">{version}</span></Row>
        <Row label="Author"><span>Chase Cowan</span></Row>
        <Row label="License" hint="Copyleft open-source. Forks and derivative works must remain open-source under GPL-3.0 and preserve copyright and attribution notices."><span>GPL-3.0</span></Row>
        {PROJECT_URL && (
          <Row label="Project" hint="Source code, issues and build instructions.">
            <a href={PROJECT_URL} onClick={(e) => { e.preventDefault(); void api.openUrl(PROJECT_URL); }}>Open on GitHub</a>
          </Row>
        )}
      </Group>
    </Page>
  );
}

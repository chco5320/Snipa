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
        <Row label="License" hint="Source-available for noncommercial use. Sharing and modifying are allowed; commercial use needs a written license from the author."><span>PolyForm Noncommercial 1.0.0</span></Row>
        {PROJECT_URL && (
          <Row label="Project" hint="Source code, issues and build instructions.">
            <a href={PROJECT_URL} onClick={(e) => { e.preventDefault(); void api.openUrl(PROJECT_URL); }}>Open on GitHub</a>
          </Row>
        )}
      </Group>
    </Page>
  );
}

// The one Node call the WS-5 suites make (reading a stylesheet as text); the project does not
// install the Node type package.
declare module 'node:fs' {
  export function readFileSync(path: string, encoding: 'utf8'): string;
}

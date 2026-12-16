import { readFileSync } from 'node:fs';
import { expect, test } from 'vitest';

import { sourceHoverInfoForWord, staticHoverInfoForWord } from '../completion.js';
import { collectSymbolsFromSource } from '../symbols.js';

test('scheduler aliases respect local declarations and import origins', () => {
  const source = `import timeout as limit from standard.async
import cancel_operation from ./other
entry main = async f(): void =>
    let a = limit(work(), 1)
    let limit = helper
    let b = limit(work(), 2)
    return void`;
  const filePath = 'src/main.op';
  const symbols = collectSymbolsFromSource(source, filePath);
  const hover = (word: string, line: number) => sourceHoverInfoForWord(word, symbols, { character: 13, filePath, line, source });
  expect(hover('limit', 3)?.documentation).toContain('sets a deadline');
  expect(hover('limit', 5)).toBeUndefined();
  expect(hover('cancel_operation', 1)).toBeUndefined();
});

const proposal = readFileSync('../docs/design/language-proposals/structured-async/proposal.md', 'utf8');

for (const [word, prefix] of [
  ['timeout', 'timeout(operation, milliseconds)'],
  ['cancel_operation', 'await cancel_operation(operation)']
]) {
  test(`${word} includes the full inline cancellation contract`, () => {
    const required = proposal.split('\n').find(line => line.startsWith(`> **\`${prefix}\``));
    expect(required).toBeDefined();
    expect(staticHoverInfoForWord(word)?.documentation).toContain(required?.slice(2));
  });
}

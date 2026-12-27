import { readFileSync } from 'node:fs';
import { expect, test } from 'vitest';

import { documentHoverInfoForWord, sourceHoverInfoForWord, staticHoverInfoForWord } from '../completion.js';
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

test('the imported deadline contract wins over unrelated project documentation at both call forms', () => {
  const filePath = 'src/main.op';
  const source = `import timeout from standard.async
entry main = async f(): void =>
    propagate await timeout(work(), 5000)
    let pending = timeout(work(), 5000)
    propagate await pending
    let timeout = helper
    timeout()
    return void`;
  const unrelated = `##
  Description: Unrelated timeout documentation.
##
public let timeout = f(): void =>
    return void`;
  const symbols = [...collectSymbolsFromSource(unrelated, 'src/unrelated.op'), ...collectSymbolsFromSource(source, filePath)];
  const hover = (line: number) => documentHoverInfoForWord('timeout', symbols, {
    character: source.split('\n')[line].indexOf('timeout') + 1, filePath, line, source
  })?.documentation;
  expect(hover(2)).toBe(staticHoverInfoForWord('timeout')?.documentation);
  expect(hover(3)).toBe(staticHoverInfoForWord('timeout')?.documentation);
  expect(hover(6)).toBeUndefined();
  expect(documentHoverInfoForWord('timeout', symbols, {
    character: 12, filePath: 'src/unrelated.op', line: 3, source: unrelated
  })?.documentation).toBe('Unrelated timeout documentation.');
});

const proposal = readFileSync('../docs/design/language-proposals/structured-async/proposal.md', 'utf8');

test('threaded shows the worker contract only as a contextual prefix', () => {
  const required = proposal.split('\n').find(line => line.startsWith('> **`threaded`**'));
  expect(required).toBeDefined();
  const filePath = 'src/main.op';
  const source = `entry main = async f(): void =>
    let a = start threaded checksum(data)
    let b = await threaded(1)
    # start threaded checksum(data)
    let c = 'threaded checksum(data)'
    return void`;
  const symbols = collectSymbolsFromSource(source, filePath);
  const hover = (line: number) => documentHoverInfoForWord('threaded', symbols, {
    character: source.split('\n')[line].indexOf('threaded') + 2, filePath, line, source
  })?.documentation;
  expect(hover(1)).toBe(required?.slice(2));
  for (const line of [2, 3, 4]) {
    expect(hover(line)).not.toBe(required?.slice(2));
  }
});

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

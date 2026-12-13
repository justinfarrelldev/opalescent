import fs from 'node:fs';
import { expect, test } from 'vitest';

import { checkArgsForContext, runArgsForContext } from '../cli.js';
import { completionItemsForSymbols, staticHoverInfoForWord } from '../completion.js';
import { parseTestDiagnosticReport } from '../diagnostics.js';
import { collectLocalLintDiagnostics } from '../lint.js';
import { findProjectRoot } from '../project.js';
import { collectSymbolsFromSource, definitionReferenceSymbolsForWordInSources, definitionSymbolsForWord, importTargetAtPosition, referenceTargetsForSymbol, wordAtPosition } from '../symbols.js';

const filePath = '/app/tests/nested/sample.test.op';
const source = `world Store:
    setup: f(): int64 =>
        return 1
    cleanup: f(ref state: int64): void =>
        return void
scenario don't let BadName # distract the editor:
    worlds: Store
    it should 'start: here': f(ref store: Store): void =>
        let result = store.state
        expect result to be 1
        return void
    it should continue:
        f(ref BadParam: Store): void =>
            return void`;

test('native discovery uses the tests directory even without a manifest', () => {
  const projectRoot = findProjectRoot(filePath, () => false);
  expect(projectRoot).toBe('/app');
  expect(checkArgsForContext({ filePath, projectRoot })).toEqual(['test', '--list', '--reporter', 'json', '--allow-empty']);
  expect(runArgsForContext({ filePath, projectRoot })).toEqual(['test']);
});

test('test compilation errors retain the failing path and convert byte offsets to editor positions', () => {
  const message = `test compilation failed in "${filePath}": [SymbolNotFound { span: SourceSpan { offset: SourceOffset(5), length: 3 } }]`;
  const report = parseTestDiagnosticReport(JSON.stringify({ error: { kind: 'compilation', message } }), filePath, 'é\n  bad');
  expect(report.diagnostics[0]).toMatchObject({ message, range: { start: { character: 2, line: 1 } }, source_path: filePath });
  expect(parseTestDiagnosticReport('{"cases":[],"list_only":true}', filePath, source).diagnostics).toEqual([]);
});

test('callbacks own their parameters and locals, not sibling callbacks or title prose', () => {
  const symbols = collectSymbolsFromSource(source, filePath);
  const lookup = (name: string, line: number) => definitionSymbolsForWord(symbols, name, { character: 16, filePath, line });
  expect(lookup('Store', 6)[0]).toMatchObject({ kind: 'world', line: 0 });
  expect(lookup('store', 8)[0]).toMatchObject({ kind: 'parameter', line: 7 });
  expect(lookup('result', 9)[0]).toMatchObject({ line: 8 });
  expect(lookup('result', 13)).toEqual([]);
  expect(lookup('state', 8)).toEqual([]);
  expect(collectLocalLintDiagnostics(source, filePath).map(d => d.range.start.line)).toEqual([12]);
  const items = completionItemsForSymbols({ currentFilePath: filePath, line: 13, source, symbols });
  expect(items.some(item => item.name === 'result')).toBe(false);
});

test('fixture references ignore prose and both double paths navigate', () => {
  const text = `double Write replaces save from ../src/io\n    as used by ../src/app\nscenario Write tests:\n    it should Write: f(): void =>\n        let writer = new Write`;
  const [symbol] = collectSymbolsFromSource(text, filePath);
  expect(symbol?.kind).toBe('double');
  expect(referenceTargetsForSymbol(text, symbol!).map(ref => ref.line)).toEqual([4]);
  expect(importTargetAtPosition(text, 1, 19)?.moduleSpecifier).toBe('../src/app');
});

test('test-only snippets, hovers and imports do not leak to application modules', () => {
  const symbols = collectSymbolsFromSource('world Shared:\ndouble Write replaces save from ../src/io', '/app/tests/fixtures.op');
  const items = (currentFilePath: string) => completionItemsForSymbols({ currentFilePath, source: '', symbols });
  const tests = items(filePath);
  for (const name of ['scenario', 'it should', 'expect eventually', 'world', 'stub', 'before each test', 'examples of']) {
    expect(tests.find(item => item.name === name && item.isSnippet)?.insertText).toContain('$');
  }
  expect(staticHoverInfoForWord('expect', filePath)?.documentation).toBeTruthy();
  expect(staticHoverInfoForWord('attach_text', filePath)?.detail).toContain('TestContext');
  expect(staticHoverInfoForWord('expect', '/app/src/main.op')).toBeUndefined();
  const edits = tests.map(item => item.autoImportEdit?.text?.trim());
  expect(edits).toEqual(expect.arrayContaining(['import world Shared from ../fixtures', 'import double Write from ../fixtures', 'import attach_text from standard.testing', 'import type TemporaryDirectory from standard.testing']));
  expect(definitionSymbolsForWord(symbols, 'Shared', { character: 0, filePath: '/app/src/main.op', line: 1 })).toEqual([]);
  expect(items('/app/src/main.op').some(item => ['Shared', 'Write', 'attach_text', 'expect'].includes(item.name))).toBe(false);
});

test('typed imports resolve aliases to their own fixture and preserve reference names', () => {
  const fixture = '/app/tests/fixtures.op';
  const support = 'world Store:';
  const text = 'import world Store as Shared from ../fixtures\nscenario Store:\n    worlds: Shared';
  const symbols = [...collectSymbolsFromSource(support, fixture), ...collectSymbolsFromSource(support, '/app/tests/another.op')];
  const position = { character: 13, filePath, line: 2, source: text };
  expect(definitionSymbolsForWord(symbols, 'Shared', position)[0]?.filePath).toBe(fixture);
  const references = definitionReferenceSymbolsForWordInSources(new Map([[filePath, text]]), symbols, 'Store', { character: 7, filePath: fixture, line: 0 });
  expect(references.some(ref => ref.line === 2 && ref.name === 'Shared')).toBe(true);
  const items = completionItemsForSymbols({ currentFilePath: filePath, source: text, symbols });
  expect(items.find(item => item.name === 'Shared')).toMatchObject({ autoImportEdit: undefined, kind: 'world' });
  expect(wordAtPosition(text, 1, 11, filePath)).toBeUndefined();
});

test('matcher completions and hover cover typed comparisons and doubles', () => {
  const items = completionItemsForSymbols({ currentFilePath: filePath, source: '', symbols: [] });
  for (const name of ['to contain exactly', 'to be greater than', 'to have been called with', 'to be the variant', 'not to be']) {
    expect(items.find(item => item.name === name)?.insertText).toContain('$');
  }
  expect(staticHoverInfoForWord('within', filePath)?.documentation).toContain('deadline');
  expect(staticHoverInfoForWord('returns', filePath)?.documentation).toBeTruthy();
});

test('grammar handles multiline stub failures and parenthesized expectations', () => {
  const grammar = JSON.parse(fs.readFileSync('syntaxes/opalescent.tmLanguage.json', 'utf8'));
  const rules = grammar.repository.testing.patterns;
  for (const text of ['    fails with FilesystemFullError', '    expect (number + 1) to be 2']) {
    expect(rules.some((rule: { begin?: string; match?: string }) => new RegExp(rule.match ?? rule.begin!).test(text))).toBe(true);
  }
});

test('grammar consumes prose including apostrophes and quoted colons before ordinary strings', () => {
  const grammar = JSON.parse(fs.readFileSync('syntaxes/opalescent.tmLanguage.json', 'utf8'));
  const title = new RegExp(grammar.repository.testing.patterns[0].match);
  expect(title.exec("    it should 'a: b': f(): void =>")?.[0].trim()).toBe("it should 'a: b':");
  expect(title.exec("scenario don't # panic:")?.[0]).toBe("scenario don't # panic:");
  expect(title.test('    example.field = 1')).toBe(false);
});

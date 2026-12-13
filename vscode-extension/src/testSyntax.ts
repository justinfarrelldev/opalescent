import type { OpalescentSymbol } from './symbols.js';

import { moduleSpecifierForLocalImport } from './project.js';

interface FixtureImport {
  kind: string;
  local: string;
  module: string;
  original: string;
}

/**
 * Collect typed fixture imports, including comma-separated aliases.
 * @param source Importing module.
 * @returns Local names and their original module bindings.
 */
export function fixtureImports(source: string): FixtureImport[] {
  const imports: FixtureImport[] = [];
  for (const [, kind, names, module] of source.matchAll(/^import\s+(world|double)\s+(.+?)\s+from\s+([^\s#]+)/gm)) {
    if (!kind || !names || !module) {
      continue;
    }
    for (const entry of names.split(',')) {
      const [original, local] = entry.trim().split(/\s+as\s+/);
      if (original) {
        imports.push({ kind, local: local ?? original, module, original });
      }
    }
  }
  return imports;
}

/**
 * Resolve the local spellings of a World or double by module, not just by name.
 * @param imports Parsed imports in the requesting file.
 * @param filePath Requesting file.
 * @param symbol Candidate declaration.
 * @returns Each binding for this exact declaration.
 */
export function fixtureBindings(imports: FixtureImport[], filePath: string, symbol: OpalescentSymbol): FixtureImport[] {
  return imports.filter(item => item.kind === symbol.kind && item.original === symbol.name &&
    item.module === moduleSpecifierForLocalImport(filePath, symbol.filePath));
}

// Keep this prefix in sync with the first TextMate testing rule. Bare titles
// are prose: neither apostrophes nor hashes begin a string or comment here.
const titlePrefix = /^\s*(scenario|it\s+should|example)(?:\s+('(?:\\.|[^'\\])*'|[^:]*))?\s*:/;

/**
 * Find case filters without interpreting prose as expressions or shell syntax.
 * @param source Test module.
 * @returns Declaration line and optional runner substring filter.
 */
export function testRunTargets(source: string): { filter?: string; line: number }[] {
  const targets: { filter?: string; line: number }[] = [];
  let inDoc = false;
  for (const [line, text] of source.split('\n').entries()) {
    if (text.trim() === '##') {
      inDoc = !inDoc;
    }
    const match = !inDoc && titlePrefix.exec(text);
    if (!match) {
      continue;
    }
    if (!targets.length) {
      targets.push({ line });
    }
    if (match[1]?.startsWith('it') && match[2]) {
      const filter = match[2].trim().replace(/^'(.*)'$/, '$1').replace(/\\(['\\])/g, '$1');
      targets.push({ filter, line });
    }
  }
  return targets;
}
export const testDeclaration = /^(?:scenario\b|world\s+|double\s+|(?:before|after)\s+each\s+test\s*:|it\s+should\b)/;
export const testCallback = /^\s*(?:(?:setup|cleanup|(?:before|after)\s+each\s+test)\s*:\s*)?f\s*\(/;

/**
 * Exclude title prose from navigation, but keep declaration keyword hovers.
 * @param line A test source line.
 * @param character Cursor offset.
 * @returns Whether the cursor is inside a title.
 */
export function inTestTitle(line: string, character: number): boolean {
  const match = titlePrefix.exec(line);
  return Boolean(match?.[1] && character >= line.search(/\S/) + match[1].length && character < match[0].length);
}

/**
 * Blank prose without shifting offsets of inline callbacks or hiding block boundaries.
 * @param line A native test source line.
 * @returns Code with title text replaced by spaces.
 */
export function maskTestTitle(line: string): string {
  return line.replace(titlePrefix, title => ' '.repeat(title.length));
}

"""Check tracked Markdown links and optionally type-check standalone examples."""

import argparse
from pathlib import Path
import re
import subprocess
from tempfile import TemporaryDirectory
from urllib.parse import unquote, urlsplit


ROOT = Path(__file__).resolve().parents[1]
GUIDES = {'README.md', 'OPALESCENT_CRASH_COURSE.md', 'STDLIB.md', 'docs/arrays.md'}


def check_examples(compiler, page, text):
    with TemporaryDirectory() as directory:
        source = Path(directory) / 'example.op'
        for block in re.finditer(r'^```opal\n(.*?)^```', text, re.M | re.S):
            if 'entry main =' not in block[1]:
                continue
            source.write_text(block[1], encoding='utf-8')
            result = subprocess.run([compiler, 'check', source], cwd=ROOT)
            if result.returncode:
                line = text.count('\n', 0, block.start()) + 1
                yield f'{page}:{line}: standalone example failed'


def heading_ids(target):
    """Simple GitHub-style IDs for the ATX headings used in these guides."""
    headings = re.findall(r'^#+ (.+)$', target.read_text(encoding='utf-8'), re.M)
    return {re.sub(r'[^\w -]', '', title.lower().strip()).replace(' ', '-') for title in headings}


def check_links(page, text, paths):
    fenced = False
    for number, line in enumerate(text.splitlines(), 1):
        if line.lstrip().startswith('```'):
            fenced = not fenced
        if fenced:
            continue
        for link in re.findall(r'\[[^\]]*\]\(([^)\s]+)\)', line):
            url = urlsplit(link)
            if url.scheme in ('https', 'http', 'mailto'):
                continue
            target = ROOT / page
            if url.path:
                target = (target.parent / unquote(url.path)).resolve()
            if target not in paths or not target.exists():
                yield f'{page}:{number}: {link}'
            elif url.fragment and target.suffix == '.md' and unquote(url.fragment) not in heading_ids(target):
                yield f'{page}:{number}: {link}'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--compiler', type=Path, help='path to the opalescent binary')
    args = parser.parse_args()
    files = subprocess.check_output(['git', 'ls-files', '-z'], cwd=ROOT).decode().split('\0')
    tracked = {ROOT / name for name in files if name}
    paths = tracked | {ROOT}
    for file in tracked:
        paths.update(ROOT / parent for parent in file.relative_to(ROOT).parents)
    errors = []
    for page in files:
        if not page.endswith('.md'):
            continue
        text = (ROOT / page).read_text(encoding='utf-8')
        errors.extend(check_links(page, text, paths))
        if args.compiler and page in GUIDES:
            errors.extend(check_examples(args.compiler.resolve(), page, text))
    if errors:
        raise SystemExit('\n'.join(errors))
    print('Documentation checks passed')


if __name__ == '__main__':
    main()

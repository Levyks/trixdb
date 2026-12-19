"""Collect class and method shard TRX files into a versioned per-case ledger."""
import argparse
import collections
import gzip
import hashlib
import json
from pathlib import Path
import xml.etree.ElementTree as ET

parser = argparse.ArgumentParser()
parser.add_argument('--shards', required=True, type=Path)
parser.add_argument('--methods', type=Path, action='append', default=[], help='Method-run directory, repeat for retries')
parser.add_argument('--inventory', required=True, type=Path)
parser.add_argument('--assembly', required=True, type=Path)
parser.add_argument('--dialect', required=True, choices=['MySql', 'Oracle'])
parser.add_argument('--output', required=True, type=Path)
args = parser.parse_args()
ns = {'t': 'http://microsoft.com/schemas/VisualStudio/TeamTest/2010'}
inventory = json.loads(args.inventory.read_text(encoding='utf-8'))
expected = {b['type'] for b in inventory['bindings'] if b['testMethods']}
paths = []
statuses = {}
for suite in sorted(expected):
    stem = args.shards / args.dialect / suite
    record = stem.with_suffix(stem.suffix + '.json')
    if record.exists():
        status = json.loads(record.read_text(encoding='utf-8')).get('status')
        statuses[suite] = status
        trx = Path(str(stem) + '.trx')
        if status == 'completed' and trx.exists():
            paths.append((suite, trx))
    else:
        statuses[suite] = 'missing'
method_expected, method_done = set(), set()
for method_dir in args.methods:
    manifest = json.loads((method_dir / 'manifest.json').read_text(encoding='utf-8'))
    suites = {m.rsplit('.', 1)[0] for m in manifest['methods']}
    for suite in suites:
        if statuses.get(suite) not in ('missing', 'method-run', 'incomplete-method-run'):
            raise RuntimeError('Class and method results overlap: ' + suite)
        statuses[suite] = 'method-run'
    method_expected.update(manifest['methods'])
    for record in sorted(method_dir.glob('*/result.json')):
        item = json.loads(record.read_text(encoding='utf-8'))
        # A timed-out parent is superseded by its two child groups.
        if item['status'] == 'timeout' and (record.parent.parent / (record.parent.name + 'a')).exists():
            continue
        if item['status'] != 'completed':
            continue
        if method_done.intersection(item['methods']):
            raise RuntimeError('Overlapping completed method groups')
        method_done.update(item['methods'])
        trx = record.parent / 'result.trx'
        if trx.exists():
            paths.append(('method-group/' + method_dir.name + '/' + record.parent.name, trx))
for method in method_expected - method_done:
    statuses[method.rsplit('.', 1)[0]] = 'incomplete-method-run'

rows = []
for suite, path in paths:
    root = ET.parse(path)
    classes = {x.get('id'): x.find('t:TestMethod', ns).get('className')
               for x in root.findall('.//t:UnitTest', ns) if x.find('t:TestMethod', ns) is not None}
    for result in root.findall('.//t:UnitTestResult', ns):
        row = dict(id=result.get('testId'), name=result.get('testName'),
                   className=classes.get(result.get('testId')), outcome=result.get('outcome'), shard=suite)
        if row['outcome'] != 'Passed':
            message = result.findtext('.//t:Message', '', ns)
            stack = result.findtext('.//t:StackTrace', '', ns)
            if message:
                row['message'] = message[:1000]
            if stack:
                row['stack'] = '\n'.join(stack.splitlines()[:5])
        rows.append(row)
rows.sort(key=lambda r: (r['shard'], r['name'] or '', r['id'] or ''))
args.output.parent.mkdir(parents=True, exist_ok=True)
with args.output.open('xb') as raw, gzip.GzipFile(fileobj=raw, mode='wb', mtime=0) as stream:
    for row in rows:
        stream.write((json.dumps(row, ensure_ascii=False, separators=(',', ':')) + '\n').encode('utf-8'))
summary = dict(dialect=args.dialect, assemblySha256=hashlib.sha256(args.assembly.read_bytes()).hexdigest(),
    nativeSha256=hashlib.sha256((args.assembly.parent / 'trixdb_ffi.dll').read_bytes()).hexdigest(),
    outcomes=dict(collections.Counter(r['outcome'] for r in rows)), suiteStatuses=statuses,
    incompleteMethods=sorted(method_expected - method_done),
    ledgerSha256=hashlib.sha256(args.output.read_bytes()).hexdigest())
args.output.with_suffix(args.output.suffix + '.summary.json').write_text(json.dumps(summary, indent=2), encoding='utf-8')
print(summary['outcomes'], dict(collections.Counter(statuses.values())))

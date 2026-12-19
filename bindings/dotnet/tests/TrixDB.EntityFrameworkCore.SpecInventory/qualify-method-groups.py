"""Run expensive suites by exact discovered method, splitting timed-out groups."""
import argparse
import concurrent.futures
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import time
import uuid
import xml.etree.ElementTree as ET

parser = argparse.ArgumentParser()
parser.add_argument('--test-assembly', required=True, type=Path)
parser.add_argument('--output', required=True, type=Path)
parser.add_argument('--suite', action='append', required=True)
parser.add_argument('--dialect', choices=['MySql', 'Oracle'], required=True)
parser.add_argument('--group-size', type=int, default=24)
parser.add_argument('--timeout', type=int, default=90)
parser.add_argument('--workers', type=int, default=2)
parser.add_argument('--remaining-from', type=Path, help='Prior run directory; retry only methods without completed results')
args = parser.parse_args()
assembly = args.test_assembly.resolve(strict=True)
out = args.output.resolve() / ('methods-' + uuid.uuid4().hex)
out.mkdir(parents=True)
native = assembly.parent / 'trixdb_ffi.dll'
methods = []
for suite in args.suite:
    discovery = subprocess.run(['dotnet', 'vstest', str(assembly), '/ListTests',
        '/TestCaseFilter:FullyQualifiedName~' + suite + '.'], capture_output=True,
        text=True, encoding='utf-8', errors='replace', check=True)
    found = sorted(set(re.findall(re.escape(suite) + r'\.\w+', discovery.stdout)))
    if not found:
        raise RuntimeError('No discovered methods for ' + suite)
    methods.extend(found)
if args.remaining_from:
    completed = set()
    for record in args.remaining_from.glob('*/result.json'):
        item = json.loads(record.read_text(encoding='utf-8'))
        if item['status'] == 'completed':
            completed.update(item['methods'])
    methods = [method for method in methods if method not in completed]
manifest = dict(assembly=str(assembly), assemblySha256=hashlib.sha256(assembly.read_bytes()).hexdigest(),
    nativeSha256=hashlib.sha256(native.read_bytes()).hexdigest(), dialect=args.dialect,
    methods=methods, timeout=args.timeout, groupSize=args.group_size)
(out / 'manifest.json').write_text(json.dumps(manifest, indent=2), encoding='utf-8')
ns = {'t': 'http://microsoft.com/schemas/VisualStudio/TeamTest/2010'}

def run_group(item):
    label, group = item
    directory = out / label
    directory.mkdir()
    trx = directory / 'result.trx'
    expr = '|'.join('FullyQualifiedName=' + method for method in group)
    env = dict(os.environ, TRIXDB_SPEC_DIALECT=args.dialect)
    start = time.monotonic()
    with (directory / 'run.log').open('w', encoding='utf-8') as log:
        proc = subprocess.Popen(['dotnet', 'vstest', str(assembly), '/TestCaseFilter:' + expr,
            '/Logger:trx;LogFileName=result.trx', '/ResultsDirectory:' + str(directory)],
            env=env, stdout=log, stderr=subprocess.STDOUT,
            creationflags=subprocess.CREATE_NEW_PROCESS_GROUP if os.name == 'nt' else 0)
        try:
            code = proc.wait(timeout=args.timeout)
            status = 'completed' if trx.exists() else 'no-results'
        except subprocess.TimeoutExpired:
            if os.name == 'nt':
                subprocess.run(['taskkill', '/PID', str(proc.pid), '/T', '/F'],
                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            else:
                proc.kill()
            proc.wait()
            code, status = None, 'timeout'
    cases = []
    if trx.exists():
        for result in ET.parse(trx).findall('.//t:UnitTestResult', ns):
            cases.append(dict(id=result.get('testId'), name=result.get('testName'), outcome=result.get('outcome')))
    if status == 'completed' and not cases:
        status = 'no-results'
    record = dict(methods=group, status=status, exitCode=code, cases=cases,
                  seconds=round(time.monotonic() - start, 2))
    (directory / 'result.json').write_text(json.dumps(record), encoding='utf-8')
    if status == 'timeout' and len(group) > 1:
        mid = len(group) // 2
        return run_group((label + 'a', group[:mid])) + run_group((label + 'b', group[mid:]))
    return [record]

groups = [(str(i // args.group_size), methods[i:i + args.group_size])
          for i in range(0, len(methods), args.group_size)]
with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as pool:
    records = [record for batch in pool.map(run_group, groups) for record in batch]
counts = {}
for record in records:
    for case in record['cases']:
        counts[case['outcome']] = counts.get(case['outcome'], 0) + 1
summary = dict(manifest=manifest, counts=counts, records=records)
(out / 'summary.json').write_text(json.dumps(summary), encoding='utf-8')
print(out, counts, 'incomplete groups', sum(r['status'] != 'completed' for r in records), flush=True)
raise SystemExit(1 if any(r['status'] != 'completed' for r in records) or counts.get('Failed', 0) else 0)

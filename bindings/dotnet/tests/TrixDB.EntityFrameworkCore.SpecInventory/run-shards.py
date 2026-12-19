import argparse
import concurrent.futures
import json
import os
import subprocess
import sys
import time
import xml.etree.ElementTree as ET
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument('--inventory', required=True, type=Path)
parser.add_argument('--output', required=True, type=Path)
parser.add_argument('--dialect', required=True, choices=['MySql', 'Oracle'])
parser.add_argument('--timeout', type=int, default=300)
parser.add_argument('--workers', type=int, default=1)
parser.add_argument('--test-assembly', type=Path)
parser.add_argument('--only', help='Run suites whose fully qualified name contains this text')
parser.add_argument('--exclude', action='append', default=[], help='Exclude suite names containing this text')
parser.add_argument('--resume', action='store_true')
args = parser.parse_args()
project = Path(__file__).resolve().parent.parent / 'TrixDB.EntityFrameworkCore.SpecificationTests'
data = json.loads(args.inventory.read_text(encoding='utf-8'))
names = sorted({s['type'] for s in data['bindings'] if s['testMethods']})
if args.only:
    names = [name for name in names if args.only in name]
names = [name for name in names if not any(pattern in name for pattern in args.exclude)]
if not names:
    parser.error('No matching specification suites')
out = args.output / args.dialect
out.mkdir(parents=True, exist_ok=True)
ns = {'t': 'http://microsoft.com/schemas/VisualStudio/TeamTest/2010'}


def run(name):
    stem = out / name
    result = Path(str(stem) + '.json')
    trx = Path(str(stem) + '.trx')
    if args.resume and result.exists():
        old = json.loads(result.read_text(encoding='utf-8'))
        if old.get('status') == 'completed':
            return old
    # Only remove this runner's previous artifact for this exact shard.
    trx.unlink(missing_ok=True)
    env = dict(os.environ, TRIXDB_SPEC_DIALECT=args.dialect)
    cmd = ['dotnet', 'test', str(project), '--no-build', '--no-restore', '--nologo',
           '--filter', 'FullyQualifiedName~' + name + '.', '--logger', 'trx;LogFileName=' + trx.name,
           '--results-directory', str(out.resolve())]
    if args.test_assembly:
        cmd = ['dotnet', 'vstest', str(args.test_assembly.resolve()),
               '/TestCaseFilter:FullyQualifiedName~' + name + '.',
               '/Logger:trx;LogFileName=' + trx.name, '/ResultsDirectory:' + str(out.resolve())]
    start = time.monotonic()
    with Path(str(stem) + '.log').open('w', encoding='utf-8') as log:
        proc = subprocess.Popen(cmd, env=env, stdout=log, stderr=subprocess.STDOUT,
            creationflags=subprocess.CREATE_NEW_PROCESS_GROUP if os.name == 'nt' else 0)
        try:
            code = proc.wait(timeout=args.timeout)
            status = 'completed' if trx.exists() else 'no-results'
        except subprocess.TimeoutExpired:
            if os.name == 'nt':
                subprocess.run(['taskkill', '/PID', str(proc.pid), '/T', '/F'], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            else:
                proc.kill()
            proc.wait()
            code, status = None, 'timeout'
    counts, failures = {}, []
    if trx.exists():
        root = ET.parse(trx)
        for item in root.findall('.//t:UnitTestResult', ns):
            outcome = item.get('outcome', 'Unknown')
            counts[outcome] = counts.get(outcome, 0) + 1
            if outcome != 'Passed':
                failures.append(dict(name=item.get('testName'), id=item.get('testId'),
                                     executionId=item.get('executionId'), outcome=outcome))
    if status == 'completed' and not counts:
        status = 'no-results'
    record = dict(suite=name, status=status, exitCode=code, seconds=round(time.monotonic()-start, 2),
                  counts=counts, nonPassing=failures)
    result.write_text(json.dumps(record, indent=2), encoding='utf-8')
    return record


with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as pool:
    records = list(pool.map(run, names))
totals = {}
for record in records:
    for key, count in record['counts'].items():
        totals[key] = totals.get(key, 0) + count
summary = dict(dialect=args.dialect, suites=len(records), statuses={s: sum(r['status'] == s for r in records)
    for s in sorted({r['status'] for r in records})}, outcomes=totals, shards=records)
(out / 'summary.json').write_text(json.dumps(summary, indent=2), encoding='utf-8')
print(json.dumps({k: v for k, v in summary.items() if k != 'shards'}, indent=2))
if any(r['status'] != 'completed' or r['counts'].get('Failed', 0) for r in records):
    sys.exit(1)

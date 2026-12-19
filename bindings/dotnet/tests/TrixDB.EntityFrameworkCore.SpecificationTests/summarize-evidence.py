"""Count the selected qualification runs once per case, preserving failures and skips."""
import collections
import gzip
import json
from pathlib import Path

directory = Path(__file__).parent / 'evidence'

def read(name):
    with gzip.open(directory / (name + '.jsonl.gz'), 'rt', encoding='utf-8') as stream:
        return [json.loads(line) for line in stream]

for dialect in ('MySql', 'Oracle'):
    groups = {}
    for group in ('clean-json-tooling', 'query', 'additional-clean', 'proxy', 'nonquery-clean', 'find', 'model', 'remaining', 'more-model-interception', 'more-association', 'more-compliance', 'more-mapping', 'more-bad-json', 'more-relational', 'more-compiled', 'more-logging'):
        groups[group] = read(group + '-' + dialect)
    # The historical extra run also contains model-builder cases, superseded
    # by the corrected model ledger. Keep only the graph and field cases.
    groups['graph-and-field'] = [r for r in read('extra-' + dialect)
        if not (r.get('class') or '').startswith('Microsoft.EntityFrameworkCore.ModelBuilding.')]
    northwind = [r for r in read('northwind-update') if r['dialect'] == dialect]
    groups['northwind-bulk-update'] = [c for r in northwind if r['status'] == 'completed' for c in r['cases']]
    seen = {}
    total = collections.Counter()
    print(dialect)
    for group, cases in groups.items():
        counts = collections.Counter()
        duplicates = 0
        for case in cases:
            key = case.get('name'), case.get('id')
            if key in seen:
                if seen[key] != case['outcome']:
                    raise ValueError('Conflicting outcomes for ' + str(key))
                duplicates += 1
                continue
            seen[key] = case['outcome']
            counts[case['outcome']] += 1
        total.update(counts)
        print(' ', group, dict(counts), 'duplicate IDs excluded', duplicates)
    print('  total', dict(total))
    print('  Northwind bulk timed-out methods', [r['method'] for r in northwind if r['status'] != 'completed'])
    query = json.loads((directory / ('query-' + dialect + '.jsonl.gz.summary.json')).read_text(encoding='utf-8'))
    print('  query incomplete methods', query['incompleteMethods'])

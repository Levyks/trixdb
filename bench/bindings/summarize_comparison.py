"""Summarize paired binding trials. Rates and latency quantiles are per process."""
import argparse
from collections import defaultdict
import json
from pathlib import Path
from statistics import median

from run import COUNTS


def rate(row):
    return row['iterations'] * 1e9 / row['total_ns']


def metric(rows):
    rates = [rate(row) for row in rows]
    quantiles = [median(row[f'p{p}_ns'] / 1000 for row in rows) for p in (50, 95, 99)]
    return f'{median(rates):.0f} [{min(rates):.0f}–{max(rates):.0f}]; ' + '/'.join(f'{q:.1f}' for q in quantiles)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('files', nargs='+', type=Path)
    parser.add_argument('--trials', type=int, default=3)
    parser.add_argument('--new-version', default='new')
    args = parser.parse_args()
    if args.trials < 1:
        parser.error('trials must be positive')
    trials = range(1, args.trials + 1)
    for file in args.files:
        if file != args.files[0]:
            print()
        groups = defaultdict(dict)
        for line in file.read_text(encoding='utf-8').splitlines():
            row = json.loads(line)
            key = row['language'], row['mode'], row['workload'], row['version']
            if row['trial'] in groups[key]:
                raise ValueError(f'duplicate trial {key}')
            groups[key][row['trial']] = row
        expected = {(lang, mode, work, version) for lang in ('java', 'csharp')
                    for mode in ('memory', 'file') for work in COUNTS
                    for version in ('old', args.new_version, 'sqlite')}
        if set(groups) != expected or any(set(rows) != set(trials) for rows in groups.values()):
            raise ValueError(f'incomplete trials in {file}')
        print(f'## {file.stem}\n')
        print('Each cell shows median ops/s [minimum–maximum], then median process p50/p95/p99 in µs. A batch is one operation. Speedup is the median of paired trial rates.\n')
        print('| Binding | Mode | Workload | Original | Optimized | SQLite | Optimized/original |')
        print('|---|---|---|---|---|---|---:|')
        for lang in ('java', 'csharp'):
            for mode in ('memory', 'file'):
                for work in COUNTS:
                    versions = [groups[lang, mode, work, v] for v in ('old', args.new_version, 'sqlite')]
                    if len({row['checksum'] for rows in versions for row in rows.values()}) != 1:
                        raise ValueError(f'checksum mismatch {lang} {mode} {work}')
                    ratios = [rate(versions[1][i]) / rate(versions[0][i]) for i in trials]
                    print(f'| {lang} | {mode} | {work} | ' + ' | '.join(metric(list(v.values())) for v in versions)
                          + f' | {median(ratios):.2f}× [{min(ratios):.2f}–{max(ratios):.2f}] |')
        print('\nSame-mode optimized TrixDB versus SQLite uses paired trial rates.\n')
        print('| Binding | Mode | Workload | TrixDB ops/s | SQLite ops/s | Paired ratio |')
        print('|---|---|---|---:|---:|---:|')
        for lang in ('java', 'csharp'):
            for mode in ('memory', 'file'):
                for work in COUNTS:
                    trix = groups[lang, mode, work, args.new_version]
                    sqlite = groups[lang, mode, work, 'sqlite']
                    ratios = [rate(trix[i]) / rate(sqlite[i]) for i in trials]
                    print(f'| {lang} | {mode} | {work} | {median(map(rate, trix.values())):.0f} | '
                          f'{median(map(rate, sqlite.values())):.0f} | {median(ratios):.2f}× '
                          f'[{min(ratios):.2f}–{max(ratios):.2f}] |')
        print('\nOptimized TrixDB memory versus SQLite file uses paired trial rates.\n')
        print('| Binding | Workload | TrixDB memory ops/s | SQLite file ops/s | Paired ratio |')
        print('|---|---|---:|---:|---:|')
        for lang in ('java', 'csharp'):
            for work in COUNTS:
                trix = groups[lang, 'memory', work, args.new_version]
                sqlite = groups[lang, 'file', work, 'sqlite']
                ratios = [rate(trix[i]) / rate(sqlite[i]) for i in trials]
                print(f'| {lang} | {work} | {median(map(rate, trix.values())):.0f} | '
                      f'{median(map(rate, sqlite.values())):.0f} | '
                      f'{median(ratios):.2f}× [{min(ratios):.2f}–{max(ratios):.2f}] |')


if __name__ == '__main__':
    main()

#!/usr/bin/env python3
"""Compare complete VM benchmark samples from matching test environments."""
import argparse
import json
import math
from pathlib import Path
import statistics
import sys

ENV_KEYS = ('kernel_sha256', 'arch', 'accel', 'cpus', 'memory_mib', 'host', 'qemu_version')
METRICS = ('boot_ms', 'prompt_after_launch_ms', 'rss_kib', 'status_roundtrip_ms',
           'idle_cpu_ticks_approx_1s', 'poweroff_ms')


def load_run(directory):
    env = json.loads((directory / 'environment.json').read_text())
    records = json.loads((directory / 'results.json').read_text())
    if not isinstance(env, dict) or any(key not in env for key in (*ENV_KEYS, 'binaries')):
        raise ValueError('incomplete environment metadata')
    if not isinstance(env['binaries'], dict) or not env['binaries']:
        raise ValueError('missing binary hashes')
    if not isinstance(records, list):
        raise ValueError('invalid results')
    rows = [r for r in records if r['case'] == 'bench']
    if not rows or any(r['result'] != 'PASS' or r['arch'] != env['arch'] for r in rows):
        raise ValueError('benchmark samples missing, failed, skipped or wrong architecture')
    if sorted(r['run'] for r in rows) != list(range(1, len(rows) + 1)):
        raise ValueError('missing or duplicate benchmark run identifiers')
    if 'repeat' in env and env['repeat'] != len(rows):
        raise ValueError('incomplete benchmark run count')
    samples = {}
    for key in METRICS:
        values = [r[key] for r in rows]
        if any(type(v) not in (int, float) or not math.isfinite(v) or v < 0 for v in values):
            raise ValueError(f'invalid metric: {key}')
        values.sort()
        samples[key] = dict(n=len(values), min=values[0], median=statistics.median(values),
                            p95=values[math.ceil(.95 * len(values)) - 1], max=values[-1])
    # The runner writes results.json after every case, but summary.json only
    # after the complete suite. Verify the summary against the raw samples.
    summary = json.loads((directory / 'summary.json').read_text())['bench']
    if any(summary.get(key) != stats for key, stats in samples.items()):
        raise ValueError('benchmark summary does not match raw samples')
    return env, samples


def compare(base, candidate):
    a, before = load_run(base)
    b, after = load_run(candidate)
    differences = [key for key in ENV_KEYS if a[key] != b[key]]
    if differences:
        raise ValueError('different benchmark environments: ' + ', '.join(differences))
    metrics = {}
    for key in METRICS:
        old, new = before[key], after[key]
        delta = new['median'] - old['median']
        metrics[key] = dict(baseline=old, candidate=new, median_delta=delta,
                            median_percent=100 * delta / old['median'] if old['median'] else None)
    return dict(environment={key: a[key] for key in ENV_KEYS},
                baseline_binaries=a['binaries'], candidate_binaries=b['binaries'], metrics=metrics)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('baseline', type=Path)
    parser.add_argument('candidate', type=Path)
    args = parser.parse_args()
    try:
        print(json.dumps(compare(args.baseline, args.candidate), indent=2, allow_nan=False))
    except (OSError, ValueError, TypeError, KeyError) as exc:
        print(f'benchmark comparison: {exc}', file=sys.stderr)
        return 2
    return 0


if __name__ == '__main__':
    sys.exit(main())

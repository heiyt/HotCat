"""Long running Linux test. Disposable data, loopback model only, no microphone.
Usage: python3 -B tests/soak.py /path/to/hotcat --hours 24 --interval 60
"""
import argparse
import json
import sqlite3
import time
from pathlib import Path

from coordination import batch, run, f
from companion import ask


def measure(pid):
    root = Path('/proc') / str(pid)
    stats = dict(line.split(':', 1) for line in (root / 'status').read_text().splitlines())
    return dict(rss_kib=int(stats['VmRSS'].split()[0]), threads=int(stats['Threads']),
                descriptors=len(list((root / 'fd').iterdir())))


def exercise(model):
    def respond(q):
        msg = q['messages'][-1]
        if msg['role'] == 'user' and msg['content'] == '查询':
            return batch(('read', 'system_info', {}))
        return {'content': '正常'}

    model.respond = respond
    pid = f.proc.pid
    first = f.api()
    assert first['settings']['voice'] is False
    print(json.dumps(dict(version=first['version'], hours=args.hours, pid=pid,
                          interval=args.interval, started=int(time.time()))), flush=True)
    start = time.monotonic()
    n = 0
    baseline = None
    while True:
        n += 1
        model.queries.clear()
        t = time.monotonic()
        if n % 10 == 1:
            f.api('create_plan', kind='后台任务', text='后台检查')
        assert ask('查询' if n % 3 == 1 else '在线检查') == '正常'
        f.wait(lambda: all(j['status'] == '完成' for j in f.api()['jobs']), 15)
        f.wait(lambda: not f.api('status')['live']['flow']['jobs'])
        elapsed = time.monotonic() - start
        state = f.api('status')['live']
        assert not state['busy'] and state['flow']['last_turn'] == '完成'
        assert not state['model_health']['failures'] and not state['model_health']['pending']
        assert f.proc.poll() is None
        row = measure(pid)
        if n == 10:
            baseline = row
        print(json.dumps(dict(cycle=n, seconds=round(elapsed, 1), **row,
                              health=state['model_health'], latency_ms=round((time.monotonic()-t)*1000))),
              flush=True)
        if baseline and n > 20:
            for metric, allowance in [('threads', 15), ('descriptors', 32), ('rss_kib', 131072)]:
                assert row[metric] < baseline[metric] + allowance, (metric, row, baseline)
        if elapsed >= args.hours * 3600:
            break
        time.sleep(min(args.interval, args.hours * 3600 - elapsed))
    with sqlite3.connect((f.root / 'hotcat.db').as_uri() + '?mode=ro', uri=True) as db:
        assert db.execute('PRAGMA integrity_check').fetchall() == [('ok',)]
        assert not db.execute('PRAGMA foreign_key_check').fetchall()
    print('PASS soak, continuous process, tools, background jobs, database', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('binary')
    parser.add_argument('--hours', type=float, default=24)
    parser.add_argument('--interval', type=float, default=60)
    args = parser.parse_args()
    if not (0 < args.hours <= 168 and .1 <= args.interval <= 3600):
        parser.error('hours up to 168, interval 0.1 to 3600 seconds')
    run(exercise)

"""Loopback-only stress, process, SSE and fault tests. No credentials or hardware."""
import json
import os
import pathlib
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from http.server import ThreadingHTTPServer

import host_retry as f


def stream():
    req = urllib.request.Request(f.addr + '/api', b'{"op":"events"}',
                                 {'Authorization': 'Bearer ' + f.token})
    result = urllib.request.urlopen(req, timeout=7)
    assert result.headers.get_content_type() == 'text/event-stream'
    return result


def change(reader):
    for _ in range(8):
        line = reader.readline()
        if line.startswith(b'id: '):
            assert reader.readline() == b'data: sync\n'
            assert reader.readline() == b'\n'
            return int(line[4:])
    raise AssertionError("missing sync")


def events():
    with stream() as reader:
        first = change(reader)
        f.api('remember', text='临时测试', kind='work', importance=5, topics='验证')
        assert change(reader) > first
    with stream() as reader:
        assert change(reader) > first
        m = f.api()['memories'][0]
        assert m['text'] == '临时测试' and m['kind'] == 'work'
        assert m['importance'] == 5 and m['expires'] - m['created'] == 86400
        f.api('remember', id=m['id'], previous=m['text'], text='新内容')
        assert 'error' in f.request_json('forget', id=m['id'], previous=m['text'])
        assert f.api()['memories'][0]['text'] == '新内容'
        f.api('forget', id=m['id'], previous='新内容')
        assert f.api()['memories'] == []
    print('PASS authenticated events, change, reconnect and snapshot', flush=True)


def fifo():
    durations = []
    for repeat in range(3):
        started = time.monotonic()
        first = f.api('chat', text='延迟')['turn']
        turns = [f.api('chat', text=str(i))['turn'] for i in range(8)]
        assert 'error' in f.request_json('chat', text='too many')
        f.api('edit_queued', turn=turns[1], previous='1', text='edit')
        f.api('cancel_queued', turn=turns[2], previous='2')
        for mode in ['seeduplex', 'classic'] * 5:
            f.api('settings', value={'name': 'fixture', 'engine': mode, 'seed_key': 'fixture'})
        assert f.api()['live']['turn'] == first
        f.wait(lambda: not f.api()['live']['busy'], 20)
        state = f.api()
        sent = [line['content'] for line in state['messages'] if line['role'] == 'user']
        assert sent[-8:] == ['延迟', '0', 'edit', '3', '4', '5', '6', '7']
        assert 'error' in f.request_json('chat_result', turn=turns[2])
        assert 'error' in f.request_json('chat_result',turn=first)
        assert f.api('chat_result', turn=turns[-1])['text'] == '模拟回复。完成'
        durations.append(round(time.monotonic() - started, 2))
    print('PASS FIFO 27 submissions, 3 edits, 3 cancellations, 30 mode changes', durations, flush=True)


def null_audio():
    for _ in range(5):
        audio_cycle()
    print('PASS 5 independent audio starts, ALSA null, 50 PCM frames, 5 graceful releases', flush=True)


def audio_cycle():
    # Never open ALSA with the default host configuration.
    cfg = f.root / 'null.conf'
    cfg.write_text('pcm.!default { type null }\n')
    a, b = socket.socketpair()
    a.settimeout(12)
    env = dict(f.env, ALSA_CONFIG_PATH=str(cfg))
    for key in ('HOTCAT_INPUT', 'HOTCAT_OUTPUT'):
        env.pop(key, None)
    with a, b, subprocess.Popen([f.exe, '--audio-worker'], stdin=b, env=env) as p:
        b.close()
        try:
            a.sendall(bytes([7]))
            header = a.recv(2, socket.MSG_WAITALL)
            assert header == b'\0\0', header
            for _ in range(10):
                a.sendall(bytes([1]))
                frame = a.recv(642, socket.MSG_WAITALL)
                assert len(frame) == 642
            a.shutdown(socket.SHUT_WR)
            assert p.wait(6) == 0, "audio worker failed to release both streams"
            assert a.recv(1) == b''
        finally:
            if p.poll() is None:
                p.kill()


def profile():
    pid = f.proc.pid
    def stats():
        return dict(line.split(':', 1) for line in pathlib.Path(f'/proc/{pid}/status').read_text().splitlines())
    def ticks():
        return sum(map(int, pathlib.Path(f'/proc/{pid}/stat').read_text().split()[13:15]))
    f.api('status')
    time.sleep(1)
    start = ticks()
    time.sleep(5)
    cpu = (ticks() - start) * 100 / os.sysconf('SC_CLK_TCK') / 5
    resident = stats()['VmRSS'].strip()
    times = []
    for _ in range(100):
        t = time.perf_counter()
        f.api('status')
        times.append(1000 * (time.perf_counter() - t))
    print('PROFILE idle CPU %.1f%% RSS %s status median %.2f ms p95 %.2f ms' %
          (cpu, resident, statistics.median(times), sorted(times)[94]), flush=True)


def quick_restarts():
    token = f.token
    for _ in range(10):
        f.halt()
        f.launch()
        assert f.token == token
    print('PASS 10 consecutive same-port restarts', flush=True)


def single_writer():
    second = subprocess.run([f.exe, 'serve'], timeout=10, capture_output=True,
                            env=dict(f.env, HOTCAT_PORT=str(f.port())))
    assert second.returncode != 0 and '无法独占数据目录'.encode() in second.stderr
    assert 'live' in f.api('status')
    print('PASS second port rejected for active data directory', flush=True)


def slow_client():
    with socket.create_connection(('127.0.0.1', f.p), timeout=4) as s:
        data = (f'POST /api HTTP/1.1\r\nHost: 127.0.0.1:{f.p}\r\n'
                f'Authorization: Bearer {f.token}\r\nContent-Length: 20000\r\n\r\n{{')
        s.sendall(data.encode())
        time.sleep(.2)
        assert 'live' in f.api('status')
    print('PASS stalled upload does not stop status requests', flush=True)


if __name__ == '__main__':
    urllib.request.install_opener(urllib.request.build_opener(urllib.request.ProxyHandler({})))
    with tempfile.TemporaryDirectory(prefix='cat-reliability-') as d, \
            ThreadingHTTPServer(('127.0.0.1', 0), f.Model) as model:
        f.exe = str(pathlib.Path(sys.argv[1]).resolve())
        f.root = pathlib.Path(d)
        f.p = f.port()
        f.addr = f'http://127.0.0.1:{f.p}'
        f.env = dict(os.environ, HOTCAT_HOME=d, HOME=d, HOTCAT_PORT=str(f.p), NO_PROXY='127.0.0.1')
        threading.Thread(target=model.serve_forever, daemon=True).start()
        try:
            f.launch()
            if '--profile' in sys.argv:
                profile()
            else:
                f.api('settings', value=dict(chat_url=f'http://127.0.0.1:{model.server_port}/chat',
                                              chat_key='fixture', tools=False))
                quick_restarts()
                single_writer()
                events()
                fifo()
                null_audio()
                slow_client()
        finally:
            if hasattr(f, 'proc'):
                f.halt()
            model.shutdown()

"""Native Linux only. Run via bash tests/board_audio.sh ./hotcat [--usb CARD | --card CARD].
The default uses ALSA null. Both physical modes require idle duplex PCM endpoints.
No recorded samples, credentials or model output are written to the report.
"""
import os
import pathlib
import signal
import socket
import statistics
import sys
import tempfile
import threading
import time
import urllib.request
from http.server import ThreadingHTTPServer

import host_retry as f

Path = pathlib.Path


def workers():
    ids = set()
    # /proc/TID/children depends on CONFIG_CHECKPOINT_RESTORE. In this
    # private PID namespace the status of each process is always available.
    for proc in Path('/proc').glob('[0-9]*'):
        try:
            if (proc / 'exe').resolve() != Path(f.exe):
                continue
            parent = next(row.split()[1] for row in (proc / 'status').read_text().splitlines()
                          if row.startswith('PPid:'))
            if (int(parent) == f.proc.pid
                    and (proc / 'cmdline').read_bytes().split(b'\0')[1:2] == [b'--audio-worker']):
                ids.add(int(proc.name))
        except (ProcessLookupError, FileNotFoundError, PermissionError):
            continue
    return ids


def ready():
    return f.api('status')['live']['ready'] and len(workers()) == 1


def check_pcm(pid, index):
    if index is None:
        return
    paths = set()
    for p in Path(f'/proc/{pid}/fd').iterdir():
        try:
            paths.add(os.readlink(p))
        except FileNotFoundError:
            pass
    for side in 'cp':
        assert f'/dev/snd/pcmC{index}D0{side}' in paths, 'Unexpected audio route'


def rss(pid):
    return next(int(row.split()[1]) for row in Path(f'/proc/{pid}/status').read_text().splitlines()
                if row.startswith('VmRSS:'))


def ticks(pid):
    return sum(int(v) for v in Path(f'/proc/{pid}/stat').read_text().split()[13:15])


def recovery(pid):
    # Stop only the test worker on ALSA null. It cannot consume the next request.
    assert workers() == {pid}
    start = time.monotonic()
    os.kill(pid, signal.SIGSTOP)
    f.wait(lambda: '\nState:\tT' in Path(f'/proc/{pid}/status').read_text(), 1)
    f.api('remind', text='本地测试', due=int(time.time()) + 2)
    f.turn('模拟')
    elapsed = time.monotonic() - start
    assert workers() == {pid}
    f.wait(lambda: f.api()['jobs'][0]['status'] == '已到时', 5)
    reminder = time.monotonic() - start
    f.wait(lambda: not f.api('status')['live']['ready'], 6)
    f.wait(lambda: ready() and pid not in workers(), 16)
    flow = f.api('status')['live']['flow']
    assert flow['audio_faults'] == flow['audio_recoveries'] == 1
    assert flow['audio_last_recovery_ms'] is not None and flow['audio_retry_ms'] is None
    print('PASS worker stall: text %.2fs, reminder %.2fs, new worker %.2fs' %
          (elapsed, reminder, time.monotonic() - start), flush=True)


def disable_during_stall():
    # Deliberately freeze only our virtual, isolated PCM worker, never a real card.
    assert ready()
    pid, = workers()
    before = f.api('status')['live']['flow']
    os.kill(pid, signal.SIGSTOP)
    f.wait(lambda: '\nState:\tT' in Path(f'/proc/{pid}/status').read_text(), 1)
    time.sleep(.25)  # let capture enter a read that cannot finish
    start = time.monotonic()
    f.api('settings', value={'voice': False})
    f.wait(lambda: not Path(f'/proc/{pid}').exists(), 10)
    elapsed = time.monotonic() - start
    live = f.api('status')['live']
    print('Stopped while blocked: %.2fs, stale error=%s, faults %d -> %d' %
          (elapsed, bool(live['audio_error']), before['audio_faults'], live['flow']['audio_faults']),
          flush=True)
    assert not live['ready'] and not live['audio_error'] and not workers()
    assert elapsed < 4, 'Disable should not wait for the 4s IPC timeout'
    assert live['flow']['audio_faults'] == before['audio_faults']
    f.api('settings', value={'voice': True})
    f.wait(ready, 12)
    assert f.api('status')['live']['flow']['audio_recoveries'] == before['audio_recoveries']
    print('PASS late driver failures cannot overwrite a disabled microphone', flush=True)


def reconnect(cfg):
    # Use an invalid default PCM in the isolated test directory to represent
    # removal. Restore only the null device, then request an early retry.
    f.api('settings', value={'voice': False})
    f.wait(lambda: not workers())
    cfg.write_text('pcm.!default { type hotcat_missing_pcm }\n')
    f.api('settings', value={'voice': True})
    f.wait(lambda: (f.api('status')['live']['flow']['audio_retry_ms'] or 0) >= 4000, 12)
    before = f.api('status')['live']['flow']
    assert not before['audio_driver_wait']
    assert 'error' in f.request_json('call')
    cfg.write_text('pcm.!default { type null }\n')
    f.api('retry_audio')
    f.wait(ready, 10)
    after = f.api('status')['live']['flow']
    assert after['audio_faults'] == before['audio_faults']
    assert after['audio_recoveries'] == before['audio_recoveries'] + 1
    assert after['audio_retry_ms'] is None
    assert 'error' in f.request_json('retry_audio')
    assert not f.api('status')['live']['active']
    print('PASS missing device, backoff, manual retry, no extra reopen', flush=True)


def exercise(card, model, usb_only=False):
    index = None
    cfg = f.root / 'asound.conf'
    if card:
        assert card.isascii() and card.replace('_', '').isalnum()
        ids = [p.parent.name[4:] for p in Path('/proc/asound').glob('card[0-9]*/id')
               if p.read_text().strip() == card]
        assert len(ids) == 1
        index = ids[0]
        if usb_only:
            assert any(Path(f'/proc/asound/card{index}/{name}').is_file()
                       for name in ('usbid', 'stream0')), 'Expected a USB sound card'
        cfg.write_text('</usr/share/alsa/alsa.conf>\npcm.!default { type plug slave.pcm "hw:CARD='
                       + card + ',DEV=0" }\n')
    else:
        cfg.write_text('pcm.!default { type null }\n')
    f.env['ALSA_CONFIG_PATH'] = str(cfg)
    f.launch()
    try:
        start = time.monotonic()
        f.api('settings', value=dict(voice=True, asr='file', tools=False, notify=False,
                                     chat_url=f'http://127.0.0.1:{model.server_port}/chat',
                                     chat_key='fixture', seed_key='fixture'))
        previous = None

        def opening():
            nonlocal previous
            live = f.api('status')['live']
            children = workers()
            snapshot = live['ready'], live['audio_error'][:120], sorted(children)
            if snapshot != previous:
                print('Audio opening', snapshot, flush=True)
                previous = snapshot
            return live['ready'] and len(children) == 1

        f.wait(opening, 16)
        opened = time.monotonic() - start
        worker, = workers()
        check_pcm(worker, index)
        print('PASS open', card or 'null', 'worker', worker, 'ready %.2fs' % opened, flush=True)
        times = []
        for mode in ['seeduplex', 'classic'] * 5:
            start = time.monotonic()
            f.api('settings', value={'engine': mode})
            f.wait(ready, 12)
            assert workers() == {worker}, 'Worker replaced on mode switch'
            state = f.api('status')
            assert state['settings']['engine'] == mode and not state['live']['audio_error']
            check_pcm(worker, index)
            times.append(time.monotonic() - start)
        print('PASS 10 mode switches, same worker, median %.2fs, max %.2fs' %
              (statistics.median(times), max(times)), flush=True)
        if index is None:
            recovery(worker)
            disable_during_stall()
            reconnect(cfg)
        else:
            start = time.monotonic()
            ids = [f.proc.pid, worker]
            counts = [ticks(p) for p in ids]
            for _ in range(20):
                time.sleep(.5)
                assert ready() and workers() == {worker}
            gap = time.monotonic() - start
            cpu = [(ticks(p)-n) * 100 / os.sysconf('SC_CLK_TCK') / gap for p,n in zip(ids, counts)]
            print('PASS PCM standby %.1fs CPU main/worker %.1f%%/%.1f%% RSS %d/%d KiB' %
                  (gap, *cpu, *map(rss,ids)), flush=True)
            f.turn('本地模拟测试')
            check_pcm(worker, index)
            print('PASS mock chat while physical duplex is open', flush=True)
        active = workers()
        f.api('settings', value={'voice': False})
        f.wait(lambda: not f.api('status')['live']['ready'], 6)
        try:
            f.wait(lambda: all(not Path(f'/proc/{p}').exists() for p in active), 10)
        except AssertionError:
            # Verify user-facing services before reporting the failed release.
            # Do not try to open the physical device again or hide the failure.
            for pid in active:
                for task in Path(f'/proc/{pid}/task').glob('*/wchan'):
                    try:
                        print('Audio wait point', task.parent.name, task.read_text(), flush=True)
                    except FileNotFoundError:
                        continue
            f.api('remind', text='本地提醒', due=int(time.time()) + 2)
            f.turn('模拟')
            f.wait(lambda: f.api()['jobs'][0]['status'] == '已到时', 5)
            print('PASS status, mock chat and reminder with unreaped audio worker', flush=True)
            raise
        assert not f.api('status')['live']['audio_error']
        print('PASS audio off, all child processes reaped', flush=True)
    finally:
        live = f.api('status')['live']
        print('Audio final ready=%s error=%s' % (live['ready'], live['audio_error'][:120]), flush=True)


if __name__ == '__main__':
    if {name for _, name in socket.if_nameindex()} != {'lo'}:
        raise SystemExit('This test requires an isolated network namespace with loopback only.')
    if len(sys.argv) != 2 and not (len(sys.argv) == 4 and sys.argv[2] in ('--usb', '--card')):
        raise SystemExit('Usage: python3 tests/board_audio.py ./hotcat [--usb CARD | --card CARD]')
    urllib.request.install_opener(urllib.request.build_opener(urllib.request.ProxyHandler({})))
    with tempfile.TemporaryDirectory(prefix='hotcat-audio-') as d, \
            ThreadingHTTPServer(('127.0.0.1', 0), f.Model) as model:
        f.root = Path(d)
        f.exe = str(Path(sys.argv[1]).resolve())
        f.p = f.port()
        f.addr = f'http://127.0.0.1:{f.p}'
        f.env = dict(os.environ, HOTCAT_HOME=d, HOME=d, HOTCAT_PORT=str(f.p), NO_PROXY='127.0.0.1')
        for k in ('HOTCAT_INPUT', 'HOTCAT_OUTPUT', 'HOTCAT_SPEAKER_WAV', 'HOTCAT_HTTPS_HOST'):
            f.env.pop(k, None)
        threading.Thread(target=model.serve_forever, daemon=True).start()
        try:
            exercise(sys.argv[3] if len(sys.argv) == 4 else None, model, '--usb' in sys.argv)
        finally:
            if hasattr(f, 'proc'):
                f.halt()
            model.shutdown()

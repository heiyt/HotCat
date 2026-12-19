"""Upgrade a disposable installation. Usage: python3 tests/upgrade.py OLD NEW."""
import http.client
import json
import os
import pathlib
import sqlite3
import sys
import tempfile
import threading
import time
import urllib.request
from http.server import ThreadingHTTPServer

import host_retry as f


def mobile(op, cookie='', **args):
    connection = http.client.HTTPConnection('127.0.0.1', f.p, timeout=5)
    try:
        connection.request('POST', '/api', json.dumps(dict(op=op, **args)), {
            'Host': 'cat.example', 'X-Forwarded-Proto': 'https', 'Origin': 'https://cat.example',
            'Content-Type': 'application/json', 'Cookie': cookie})
        result = connection.getresponse()
        assert result.status == 200 and 'error' not in json.loads(result.read())
        return result.getheader('Set-Cookie', '').split(';')[0]
    finally:
        connection.close()


def upgrade(old, new):
    f.exe = old
    f.launch()
    f.api('settings', value=dict(name='迁移测试', chat_key='fixture', files=True,
                                 chat_url=f'http://127.0.0.1:{model.server_port}/chat'))
    f.turn('工具save_file')
    f.api('remember', text='喜欢绿色', topics='偏好资料')
    when = int(time.time()) + 3600
    f.api('remind', text='旧版提醒', due=when)
    job = f.api('create_plan', kind='定时执行', title='旧版任务', text='旧版任务', due=when)['id']
    session = mobile('pair', code=f.api('pair-code')['code'])
    assert session
    before = f.api()
    memory = before['memories'][0]
    source = memory.get('source', 'legacy') if isinstance(memory, dict) else 'legacy'
    token = f.token
    f.halt()
    path = f.root / 'hotcat.db'
    with sqlite3.connect(path) as db:
        # Simulate a legacy process dying during an execution whose effect is unknown.
        assert db.execute("UPDATE jobs SET status='执行中' WHERE kind='定时执行'").rowcount == 1
    db.close()
    f.exe = new
    for attempt in range(2):
        f.launch()
        assert f.token == token
        mobile('status', session)
        state = f.api()
        for key in ('chats', 'messages', 'active'):
            assert state[key] == before[key], key
        assert state['settings']['name'] == '迁移测试' and state['settings']['chat_key']
        assert (f.root / 'files' / 'cat.txt').read_text() == '测试文件'
        assert state['messages'][-1]['files'][0]['name'] == 'cat.txt'
        assert state['memories'][0]['source'] == source
        assert state['settings']['mcp'] is False and state['settings']['proactive'] is False
        assert not state['goals']
        if source != 'legacy':
            assert state['memories'][0]['topics'] == '偏好资料'
        assert state['memories'][0]['text'] == '喜欢绿色'
        assert len(state['jobs']) == 2
        if attempt==0:
            assert [m['kind'] for m in state['inbox']]==['待核实']
            f.api('ack_notice',token=state['inbox'][0]['token'])
        else:
            assert not state['inbox']
        assert next(j for j in state['jobs'] if j['id'] == job)['status'] == '待核实'
        assert next(j for j in state['jobs'] if j['id'] != job)['due'] == when
        f.halt()
        with sqlite3.connect(path) as db:
            assert db.execute('PRAGMA integrity_check').fetchone() == ('ok',)
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
            if source != 'legacy':
                assert db.execute("SELECT count(*) FROM memory_topics WHERE topic='偏好资料'").fetchone() == (1,)
            assert db.execute("SELECT count(*) FROM memory_terms WHERE term='绿色'").fetchone() == (1,)
        db.close()
    print('PASS upgrade twice: chat, files, memory, future reminder, uncertain job, settings, pairing, database integrity')


if __name__ == '__main__':
    urllib.request.install_opener(urllib.request.build_opener(urllib.request.ProxyHandler({})))
    with tempfile.TemporaryDirectory(prefix='hotcat-upgrade-') as tmp, \
            ThreadingHTTPServer(('127.0.0.1', 0), f.Model) as model:
        f.root = pathlib.Path(tmp)
        f.p = f.port()
        f.addr = f'http://127.0.0.1:{f.p}'
        f.env = dict(os.environ, HOTCAT_HOME=tmp, HOME=tmp, HOTCAT_PORT=str(f.p),
                     HOTCAT_HTTPS_HOST='cat.example', NO_PROXY='127.0.0.1')
        threading.Thread(target=model.serve_forever, daemon=True).start()
        try:
            upgrade(*(str(pathlib.Path(p).resolve()) for p in sys.argv[1:]))
        finally:
            if hasattr(f, 'proc'):
                f.halt()
            model.shutdown()

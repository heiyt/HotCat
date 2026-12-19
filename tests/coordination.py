"""Run against a real binary with a loopback model and a fresh data directory."""
import json
import os
import sys
import tempfile
import threading
import time
import urllib.request
from http.server import ThreadingHTTPServer
from pathlib import Path

import host_retry as f
from workspace_batch import batch


class Gate(f.Model):
    def do_POST(self):
        q = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.server.queries.append(q)
        delta = self.server.respond(q)
        event = json.dumps({'choices': [{'delta': delta}]})
        try:
            self.send_response(200)
            self.send_header('Content-Type', 'text/event-stream')
            self.end_headers()
            self.wfile.write(f'data: {event}\n\ndata: [DONE]\n\n'.encode())
        except (BrokenPipeError, ConnectionResetError):
            pass


def run(test, **env):
    urllib.request.install_opener(urllib.request.build_opener(urllib.request.ProxyHandler({})))
    with tempfile.TemporaryDirectory(prefix='hotcat-isolated-') as tmp, \
            ThreadingHTTPServer(('127.0.0.1', 0), Gate) as model:
        model.queries = []
        f.exe = str(Path(sys.argv[1]).resolve())
        f.root = Path(tmp)
        port = f.port()
        f.addr = f'http://127.0.0.1:{port}'
        f.env = dict(os.environ, HOTCAT_HOME=tmp, HOME=tmp, HOTCAT_PORT=str(port),
                     NO_PROXY='127.0.0.1', HOTCAT_MCP_CONFIG='')
        f.env.update(env)
        threading.Thread(target=model.serve_forever, daemon=True).start()
        try:
            f.launch()
            f.api('settings', value=dict(chat_url=f'http://127.0.0.1:{model.server_port}/chat',
                                         chat_key='fixture', tools=True, files=True))
            test(model)
        finally:
            if hasattr(f, 'proc'):
                f.halt()
            model.shutdown()


def flow():
    return f.api('status')['live']['flow']


def exercise(model):
    resume = threading.Event()
    def respond(q):
        message = q['messages'][-1]
        if message['content'] == '前台测试':
            return batch(('one', 'system_info', {}), ('two', 'system_info', {}))
        if message['content'] != '新的对话':
            resume.wait(24)
        return {'content': '新回复' if message['content'] == '新的对话' else '迟到的回复'}

    model.respond = respond
    try:
        for i in range(3):
            f.api('create_plan', kind='后台任务', text=f'等待{i}')
        f.wait(lambda: len(flow()['jobs']) == 2, 12)
        time.sleep(1.25)
        assert len(model.queries) == 2
        assert sum(j['status'] == '等待中' for j in f.api()['jobs']) == 1
        f.api('chat', text='前台测试')
        f.wait(lambda: (flow()['foreground'] or {}).get('round') == 2)
        current = flow()
        assert current['foreground']['reused'] == 1 and current['foreground']['calls'] == 2
        assert len(current['jobs']) == 2 and '前台测试' not in str(current)
        f.api('stop')
        stopped = flow()
        assert stopped['last_turn'] == '已取消' and not stopped['foreground']
        assert len(stopped['jobs']) == 2
        ticket = f.api('chat', text='新的对话')['turn']
        f.wait(lambda: f.api('chat_result', turn=ticket)['done'])
        assert f.api('chat_result', turn=ticket)['text'] == '新回复'
    finally:
        resume.set()
    f.wait(lambda: all(j['status'] == '完成' for j in f.api()['jobs']), 12)
    f.wait(lambda: not flow()['jobs'])
    assert flow()['last_turn'] == flow()['last_job'] == '完成'
    assert f.api('chat_result', turn=ticket)['text'] == '新回复'
    print('PASS coordination: 2 workers + waiting job, live tool receipt, stop, stale result and next turn')


if __name__ == '__main__':
    run(exercise)

"""Two independent loopback providers, real service and temporary database."""
import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from coordination import f, run, batch
from companion import ask
from resilience import failed, status


class Endpoint(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        q = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        slot = self.server.slot
        requests.append((slot, q, self.headers.get('Authorization')))
        result = self.server.reply(q)
        if isinstance(result, tuple):
            code, reason = result
            self.send_response(code)
            self.end_headers()
            self.wfile.write(json.dumps({'error': {'code': reason}}).encode())
            return
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        for delta in result if isinstance(result, list) else [result]:
            event = delta if 'error' in delta else {'choices': [{'delta': delta}]}
            self.wfile.write(('data: ' + json.dumps(event) + '\n\n').encode())
        self.wfile.write(b'data: [DONE]\n\n')


requests = []


def trace(expected):
    assert [r[0] for r in requests] == list(expected), [r[0] for r in requests]
    for slot, q, key in requests:
        assert key == ('Bearer daily-private' if slot == 'Q' else 'Bearer fixture')
        if slot == 'Q':
            assert q['enable_thinking'] is False and q['model'] == 'qwen3.7-flash'
        else:
            assert 'enable_thinking' not in q and q['model'] == 'gpt-6.3-astra'
        assert 'daily-private' not in json.dumps(q)
    requests.clear()


def configure(**changes):
    f.api('settings', value=changes)


def check(deep):
    with ThreadingHTTPServer(('127.0.0.1', 0), Endpoint) as daily:
        threading.Thread(target=daily.serve_forever, daemon=True).start()
        try:
            exercise(deep, daily)
        finally:
            daily.shutdown()


def exercise(deep, daily):
    daily.slot, deep.slot = 'Q', 'D'
    deep.RequestHandlerClass = Endpoint
    good = lambda q: {'content': '在线'}
    daily.reply = deep.reply = good
    configure(model='gpt-6.3-astra')
    assert ask('你好') == '在线'
    trace('D')
    url = f'http://127.0.0.1:{daily.server_port}/chat'
    configure(daily_key='daily-private', daily_url=url)
    assert f.api()['settings']['daily_key'] is True
    assert 'daily-private' not in json.dumps(f.api())
    for question in ['早安', '七加八', '帮我设计一套电路方案', '排查 Linux 内核报错', '用日常模型分析代码', '用 Astra 聊聊']:
        assert ask(question) == '在线'
    assert all(requests[i][1]['reasoning_effort']=='high' for i in [2,3,5])
    trace('QQDDQD')
    for model in ['gpt-6.2-sol','doubao-seed-2-0-mini-260428','custom-org/my-own-model']:
        configure(daily_model=model)
        assert ask('早安')=='在线'
        (slot,body,key),=requests
        assert slot=='Q' and key=='Bearer daily-private' and body['model']==model
        assert 'enable_thinking' not in body and 'reasoning_effort' not in body
        if model.startswith('doubao-'):
            assert body['thinking']['type']=='disabled'
        else:
            assert 'thinking' not in body
        requests.clear()
    configure(daily_model='qwen3.7-flash',model='another-model')
    assert ask('设计硬件方案')=='在线'
    (_,body,key),=requests
    assert body['model']=='another-model' and key=='Bearer fixture'
    assert not {'reasoning_effort','thinking','enable_thinking'}.intersection(body)
    requests.clear()
    configure(model='gpt-6.3-astra')
    print('PASS free-form models, separate keys, Sol, Doubao, Astra high')
    f.halt()
    f.launch()
    assert ask('普通聊天') == '在线'
    trace('Q')
    print('PASS route selection, overrides, no thinking, separate keys, restart')

    deep.reply = lambda q: (402, 'payment_required')
    assert ask('详细分析电路') == '在线'
    assert ask('详细分析电路') == '在线'
    trace('DQQ')
    health = status()['model_health']['routing']
    assert health['complex_low'] and health['switches'] == 1 and health['last_slot'] == '日常'
    configure(model_fallback=False)
    failed('排查代码')
    trace('D')
    configure(model_fallback=True)
    deep.reply = good
    daily.reply = lambda q: (403, 'Arrearage')
    assert ask('唤醒后聊聊') == '在线'
    assert ask('第二次问好') == '在线'
    trace('QDD')
    print('PASS 402, Arrearage, both directions, cooldown and opt-out')

    def refresh():
        configure(model_fallback=False)
        configure(model_fallback=True)

    refresh()
    for response in [(401, 'Auth'), (403, 'AccessDenied'), (429, 'Throttling.RateQuota'),
                     [{'content': '半句'}, {'error': {'code': 'Arrearage'}}]]:
        daily.reply = lambda q: response
        failed('普通错误')
        trace('Q')
    daily.reply = lambda q: (429, 'insufficient_quota')
    deep.reply = lambda q: (402, 'payment_required')
    failed('额度用完')
    trace('QD')
    print('PASS no failover on authentication, rate limit or partial stream, both empty bounded')

    refresh()
    def write(q):
        if q['messages'][-1]['role'] == 'tool':
            return 402, 'payment_required'
        return batch(('save', 'save_file', {'name': 'one.txt', 'content': 'once'}))

    daily.reply = write
    deep.reply = lambda q: batch(('again', 'save_file', {'name': 'two.txt', 'content': 'again'}))
    assert 'one.txt' in ask('保存成文件')
    assert 'tools' not in requests[-1][1]
    assert requests[-1][1]['messages'][-1]['role'] == 'tool'
    trace('QQD')
    assert (f.root/'files/one.txt').read_text() == 'once' and not (f.root/'files/two.txt').exists()
    assert len([r for r in f.api()['recentTools'] if r['tool'] == 'save_file']) == 1
    print('PASS summary failover cannot repeat or start a second write')

    refresh()
    daily.reply = lambda q: {'error': {'code': 'Arrearage'}}
    deep.reply = lambda q: good(q) if q['messages'][-1]['role'] == 'tool' else batch(('info','system_info',{}))
    assert ask('查一下状态') == '在线'
    trace('QDD')
    configure(chat_key='')
    daily.reply = good
    assert ask('排查一下这个程序') == '在线'
    f.api('create_plan', kind='后台任务', text='排查问题')
    f.wait(lambda: f.api()['jobs'][0]['status'] == '完成', 12)
    trace('QQ')
    configure(daily_url=url+'/moved')
    assert f.api()['settings']['daily_key'] is False
    assert 'error' in f.request_json('chat', text='试试')
    assert not requests
    print('PASS streaming billing code, same provider through tool loop, Qwen-only jobs and URL key clearing')


if __name__ == '__main__':
    run(check)

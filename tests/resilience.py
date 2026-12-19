"""Fault injection against an isolated service. No real keys or external APIs."""
import json
import time
from collections import Counter
from coordination import f, batch, run
from companion import ask


class Flaky(f.Model):
    def do_POST(self):
        q = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        last = q['messages'][-1]
        case = next(m['content'] for m in reversed(q['messages']) if m['role'] == 'user')
        self.server.seen[case] += 1
        attempt = self.server.seen[case]
        if last['role'] == 'tool' or case == 'stop' or (case == 'gateway' and attempt == 1):
            self.send_error(503)
            return
        if case == 'stall':
            time.sleep(51)
            return
        if case == 'limited':
            self.send_error(429)
            return
        delta = {'content': '回复正常'}
        if case in ('partial', 'after_write'):
            delta = batch(('write', 'save_file', {'name': case + '.txt', 'content': 'once'}))
        event = json.dumps({'choices': [{'delta': delta}]})
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        self.wfile.write(f'data: {event}\n\n'.encode())
        if case != 'partial':
            self.wfile.write(b'data: [DONE]\n\n')


def status():
    return f.api('status')['live']


def failed(text):
    ticket = f.api('chat', text=text)['turn']
    f.wait(lambda: not status()['busy'])
    result = f.request_json('chat_result', turn=ticket)
    assert 'error' in result, result


def check(model):
    model.RequestHandlerClass = Flaky
    model.seen = Counter()
    assert ask('gateway') == '回复正常' and model.seen['gateway'] == 2
    failed('limited')
    assert model.seen['limited'] == 1
    failed('partial')
    assert model.seen['partial'] == 1 and not (f.root/'files/partial.txt').exists()
    assert 'after_write.txt' in ask('after_write')
    assert model.seen['after_write'] == 2 and (f.root/'files/after_write.txt').read_text() == 'once'
    assert len([r for r in f.api()['recentTools'] if r['tool'] == 'save_file']) == 1
    f.api('chat', text='stop')
    f.wait(lambda: model.seen['stop'] == 1)
    f.api('stop')
    time.sleep(.45)
    assert model.seen['stop'] == 1
    # A refused local connection, then an immediate return to a healthy endpoint.
    f.api('settings', value=dict(chat_url=f'http://127.0.0.1:{f.port()}/offline', chat_key='fixture'))
    failed('offline')
    f.api('settings', value=dict(chat_url=f'http://127.0.0.1:{model.server_port}/chat', chat_key='fixture'))
    assert ask('recover') == '回复正常'
    f.wait(lambda: status()['model_health']['pending'] == 0)
    health = status()['model_health']
    assert health['failures'] >= 4 and 1 <= health['retries'] <= 2, health
    print('PASS transient 503, 429, truncated tool, lost summary, cancelled retry, offline recovery', health)


    # The actual 45-second model deadline must also release the foreground turn.
    start = time.monotonic()
    turn = f.api('chat', text='stall')['turn']
    f.wait(lambda: model.seen['stall'] == 1)
    assert status()['busy'] and status()['model_health']['pending'] == 1
    f.wait(lambda: not status()['busy'], 50)
    elapsed = time.monotonic() - start
    assert 40 <= elapsed < 51 and model.seen['stall'] == 1, elapsed
    assert 'error' in f.request_json('chat_result', turn=turn)
    assert ask('after_timeout') == '回复正常'
    f.wait(lambda: status()['model_health']['pending'] == 0)
    print('PASS stalled model, responsive status, deadline and next turn', round(elapsed, 1))


if __name__ == '__main__':
    run(check)

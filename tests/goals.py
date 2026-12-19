"""Run the scheduler with short deadlines, no external model or hardware."""
import threading
import time

from companion import ask
from coordination import run, f


def check(model):
    hold = threading.Event()

    def respond(q):
        if q['messages'][-1]['content'] == '暂时等待':
            hold.wait(18)
        return {'content': '知道了'}

    def goal():
        return f.api()['goals'][0]

    model.respond = respond
    f.api('add_goal', text='热猫外壳', next='检查间隙', delay=1)
    time.sleep(4.3)
    assert goal()['state'] == '进行中' and not model.queries
    h = time.localtime().tm_hour
    f.api('settings', value=dict(proactive=True, quiet_start=h, quiet_end=(h+2) % 24))
    time.sleep(3.5)
    assert goal()['state'] == '进行中'
    try:
        ticket = f.api('chat', text='暂时等待')['turn']
        f.wait(lambda: model.queries)
        f.api('settings', value=dict(quiet_start=0, quiet_end=0))
        time.sleep(3.5)
        assert goal()['state'] == '进行中'
        assert '检查间隙' not in model.queries[0]['messages'][0]['content']
    finally:
        hold.set()
    f.wait(lambda: f.api('chat_result', turn=ticket)['done'])
    f.wait(lambda: goal()['state'] == '待跟进', 8)
    row = goal()
    notice = f.api()['live']['notice']
    assert '目标' in notice and '热猫外壳' not in notice
    assert len(model.queries) == 1
    f.halt()
    f.launch()
    assert goal() == row and '目标' not in f.api()['live']['notice']
    ask('外壳进度')
    assert '检查间隙' in model.queries[-1]['messages'][0]['content']
    key = dict(id=row['id'], rev=row['rev'])
    f.api('goal_action', **key, action='day')
    assert 'error' in f.request_json('goal_action', **key, action='delete')
    f.api('goal_action', id=row['id'], rev=goal()['rev'], action='done')
    ask('我的目标')
    assert '检查间隙' not in model.queries[-1]['messages'][0]['content']
    f.api('goal_action', id=row['id'], rev=goal()['rev'], action='delete')
    assert not f.api()['goals']
    print('PASS goals: opt-in, quiet hours, busy deferral, generic notice, restart, context, snooze, stale write, done, delete')


if __name__ == '__main__':
    run(check)

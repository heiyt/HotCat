"""ARM64 service integration. No cloud access, no hardware, fresh SQLite."""
from coordination import run, batch, f, flow
from companion import ask


def check(model):
    f.api('remember', text='我喜欢简短回答')
    f.api('remember', text='我住在杭州')
    f.api('remember', text='我现在住在成都')
    f.api('remember', text='主话筒放在书桌上')
    assert f.api('recall_preview', text='麦克风')[0]['concept']
    assert len(f.api('review_memories')) == 2
    model.respond = lambda q: {'content': '[happy:70]核对一下'}
    ask('我住在哪')
    prompt = model.queries[-1]['messages'][0]['content']
    assert '杭州' not in prompt and '成都' not in prompt and '冲突' in prompt, prompt
    ask('还是不行')
    prompt = model.queries[-1]['messages'][0]['content']
    assert '表达倾向为' not in prompt and '平实' in prompt
    f.halt()
    f.launch()
    ask('新的一天')
    assert '平常偏好简短回答' in model.queries[-1]['messages'][0]['content']
    f.api('settings', value={'reply_style': 'gentle'})
    ask('现在呢')
    prompt = model.queries[-1]['messages'][0]['content']
    assert '语气温和' in prompt and '平常偏好简短回答' not in prompt
    stale = next(r for r in f.api('review_memories') if '杭州' in r['text'])
    f.api('forget', id=stale['id'], rev=stale['rev'], previous=stale['text'])
    assert not f.api('review_memories')
    print('PASS concept recall, competing facts, resolution, owner preference, explicit override and tone reset')

    def respond(q):
        msg = q['messages'][-1]
        tools = [v['function']['name'] for v in q.get('tools', [])]
        if msg['role'] == 'user':
            assert 'plan_steps' in tools
            return batch(('p', 'plan_steps', {'steps': ['system_info', 'save_file']}))
        if msg['tool_call_id'] == 'p':
            assert tools == ['system_info'], tools
            assert flow()['foreground']['plan'] == [0, 2]
            if case == 'bypass':
                return {'content': '已经全部完成'}
            if case == 'query_denied':
                f.api('settings', value={'tools': False})
            return batch(('read', 'system_info', {}))
        if msg['tool_call_id'] == 'read':
            if case == 'query_denied':
                assert not tools
                return {'content': '全部完成'}
            assert tools == ['save_file'] and flow()['foreground']['plan'] == [1, 2]
            if case == 'revoke':
                f.api('settings', value={'files': False})
            return batch(('write', 'save_file', {'name': case+'.txt', 'content': '结果'}))
        assert not tools, tools
        return {'content': '全部完成'}

    model.respond = respond
    for case in ['success', 'bypass', 'query_denied', 'revoke']:
        f.api('settings', value={'tools': True, 'files': True})
        answer = ask(case)
        f.wait(lambda: not flow()['foreground'])
        exists = (f.root/'files'/(case+'.txt')).exists()
        if case == 'success':
            assert exists and flow()['last_turn'] == '完成', answer
        else:
            assert not exists and '全部完成' not in answer and '未' in answer, answer
            assert flow()['last_turn'] == ('部分完成' if case == 'revoke' else '失败'), flow()
    print('PASS verified two-step plan, early false success, failed first step, permission revoked before final step')

    f.api('add_goal', text='装配', next='绘图\n打印\n试装', delay=3600)
    goal = f.api()['goals'][0]
    assert 'error' in f.request_json('goal_action', id=goal['id'], rev=0, action='done')
    f.api('goal_action', id=goal['id'], rev=0, action='advance')
    f.halt()
    f.launch()
    current = f.api()['goals'][0]
    assert current['progress'] == 1 and current['next'] == '打印'
    assert 'error' in f.request_json('goal_action', id=goal['id'], rev=0, action='advance')
    print('PASS multi-step goals, restart, no skipping steps or double advancing')


if __name__ == '__main__':
    run(check)

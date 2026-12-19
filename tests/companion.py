"""Owner context and short-lived expression on an isolated live service."""
from coordination import run, f


def ask(text):
    turn = f.api('chat', text=text)['turn']
    f.wait(lambda: f.api('chat_result', turn=turn)['done'])
    return f.api('chat_result', turn=turn)['text']


def check(model):
    f.api('settings', value={'reply_style': 'brief'})
    f.api('remember', text='控制器先打样', topics='热猫')
    f.api('remember', text='PCB 正在生产', topics='热猫')
    recall = f.api('recall_preview', text='PCB')
    assert len(recall) == 2 and recall[1]['related'], recall
    model.respond = lambda q: {'content': '[happy:80]没问题'}
    assert ask('PCB') == '没问题'
    prompt = model.queries[-1]['messages'][0]['content']
    assert '控制器先打样' in prompt and '简短直接' in prompt
    assert f.api('status')['live']['tone'][0] == 'happy'
    ask('再聊一下')
    assert '表达倾向为 happy' in model.queries[-1]['messages'][0]['content']
    f.api('select', id=0)
    assert not f.api('status')['live']['tone']
    ask('新话题')
    assert '表达倾向为' not in model.queries[-1]['messages'][0]['content']
    f.api('settings', value={'tone_continuity': False})
    ask('重新开始')
    assert not f.api('status')['live']['tone']
    print('PASS recall preview, related memory, persistent style, tone continuity, chat reset and opt-out')


if __name__ == '__main__':
    run(check)

'use strict';
let seedVoices=[];
const groups=[
 ['对话方式',{engine:'语音引擎',voice:'开启麦克风',wake:'唤醒词',idle:'空闲挂断（秒）',save_guest_voice:'保存访客语音'}],
 ['豆包实时语音 · Seeduplex',{seed_key:'实时语音 API Key',seed_voice:'通话音色'},'seeduplex'],
 ['语音识别',{asr:'识别服务',asr_key:'API Key',asr_url:'识别接口',asr_model:'识别模型',pause:'停顿断句（毫秒）'},'classic'],
 ['语音合成',{tts_url:'合成接口',tts_model:'合成模型',speaker:'音色 ID',tts_key:'API Key'},'classic'],
 ['声纹与身份',{identity:'身份判断'},'classic'],
 ['对话模型',{daily_url:'日常模型 · 接口地址',daily_model:'日常模型 · 模型名',daily_key:'日常模型 · API Key',chat_url:'复杂模型 · 接口地址',model:'复杂模型 · 模型名',chat_key:'复杂模型 · API Key',astra_high:'Astra 高强度推理',model_fallback:'余额不足时自动切换',turn_steps:'每轮模型步数上限'}],
 ['角色与记忆',{name:'机器人名称',persona:'性格和语气',reply_style:'主人对话风格',tone_continuity:'延续本次聊天的表达情绪',auto_memory:'允许自动记忆'}],
 ['系统与通知',{tools:'启用工具调用',volume:'允许音量、静音和亮度控制',notify:'待唤醒时语音通知',proactive:'空闲时主动跟进目标',quiet_start:'免打扰开始（设备本地时间 0–23 时）',quiet_end:'免打扰结束（同一时刻为关闭）',serial:'串口（留空模拟）'}],
 ['终端工具',{execution:'执行权限',host_review:'允许申请主机命令',mcp:'本机 MCP 只读查询'}],
 ['文件与联网',{files:'启用工作区和文字读写',voice_create:'允许主人语音新建文件',voice_read:'允许主人语音读取已有文件',edit:'允许修改与移入回收区',web:'联网搜索和读取公开网页',guest_search:'允许访客语音搜索公开资料',search_url:'自定义搜索地址（留空使用必应）'}]
];
// The first field of each group is also its stable navigation key.
const prefIcons={
 engine:'M9 5a3 3 0 1 1 6 0v7a3 3 0 1 1-6 0zM5 10v2a7 7 0 0 0 14 0v-2M12 19v3',
 seed_key:'M3 12h2m2-4v8m4-13v18m4-15v12m4-9v6m2-3h1',
 asr:'M3 10v4m4-8v12m5-15v18m5-14v10m4-7v4',
 tts_url:'M3 9h4l5-4v14l-5-4H3zM16 8q4 4 0 8m3-11q7 7 0 14',
 identity:'M4 10a8 8 0 0 1 16 0m-16 4v3m4-2v-5a4 4 0 0 1 8 0v4q0 5-2 7M12 10q0 8-2 10m10-6v3',
 daily_url:'M7 18l-4 3V6a3 3 0 0 1 3-3h12a3 3 0 0 1 3 3v9a3 3 0 0 1-3 3zM8 9h8m-8 4h5',
 name:'M16 8a4 4 0 1 1-8 0 4 4 0 1 1 8 0M4 21a8 7 0 0 1 16 0',
 tools:'M4 6h8m4 0h4M4 12h3m4 0h9M4 18h10m4 0h2M12 4v4M8 10v4m7 2v4',
 execution:'M4 4h16a1 1 0 0 1 1 1v14a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1zM7 9l3 3-3 3m6 0h4',
 files:'M3 7V5a1 1 0 0 1 1-1h6l2 3h8a1 1 0 0 1 1 1v10a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2zM3 10h18'
};
function prefSummary(key,title){
 const summary=elem('summary','');
 const svg=document.createElementNS('http://www.w3.org/2000/svg','svg');
 svg.setAttribute('viewBox','0 0 24 24');svg.setAttribute('aria-hidden','true');
 const path=document.createElementNS(svg.namespaceURI,'path');
 path.setAttribute('d',prefIcons[key]);svg.append(path);
 summary.append(svg,elem('strong',title),elem('small',''));
 return summary;
}
function refreshSummaries(form){
 const f=form.elements;
 const selected=el=>el.selectedOptions[0]?.text||'未选择';
 const choices=[
  [f.engine,selected(f.engine)],
  [f.seed_key,selected(f.seed_voice)],
  [f.asr,selected(f.asr)],
  [f.tts_url,f.tts_key.value||prefs.initial.tts_key?'已配置':'待配置'],
  [f.identity,selected(f.identity)],
  [f.daily_url,[f.daily_key.value||prefs.initial.daily_key?f.daily_model.value:'',f.chat_key.value||prefs.initial.chat_key?f.model.value:''].filter(Boolean).join(' + ')||'待配置'],
  [f.namedItem('name'),f.namedItem('name').value],
  [f.tools,f.tools.checked?'工具已开启':'工具已关闭'],
  [f.execution,!f.tools.checked?'工具已关闭':selected(f.execution)],
  [f.files,[f.files.checked?'工作区':'',f.web.checked?'联网':''].filter(Boolean).join(' · ')||'已关闭']
 ];
 for(const [control,text] of choices)control.closest('details').querySelector('summary small').textContent=text;
}
const hints={
 proactive:'按任务中心设置的时间跟进，避开免打扰和对话，每 15 分钟最多提示一次。不会自行执行任务。',
 mcp:'需在服务端配置本机白名单。仅主人文字聊天可用，查询结果会提交给对话模型。',
 tone_continuity:'仅限主人当前聊天。强度会在十分钟内衰减，切换聊天、访客接入或重启后清空。',
 turn_steps:'2 到 12，默认 6。最后一步用于回答，每步可能产生模型费用。格式异常时最多额外重试一次。',
 execution:'需开启工具调用和工作区。自动模式允许已登录文字和授权主人语音读取工作区快照、生成文件并运行离线 Python，输出将发给模型。确认模式可在聊天中审核源码。',
 host_review:'仅在确认或自动模式生效。每条命令需网页确认或主人声纹加六位码确认。声纹可能误识别。它将以服务账号在真实系统执行，可能读取私人文件、联网或删改资料。输出会发给模型。',
 voice:'进入语音页会开启主机麦克风，切换页面后仍可唤醒。',
 save_guest_voice:'仅保存访客问答文字，关闭后仅在本次通话中可见。',
 volume:'允许登录后的文字聊天和经典模式主人语音直接控制，也可按时间或条件执行。执行前重新检查权限。',
 voice_create:'需要开启工作区和声纹识别。不能覆盖或删除已有文件。纯豆包通话没有工具权限。',
 voice_read:'需先允许主人语音新建文件。开启后可列出、读取已有文件，自动脚本可使用工作区快照。文件内容可能发送给对话模型。',
 seed_key:'使用火山引擎豆包实时语音交互的密钥，与经典模式识别密钥分别保存。连接固定到豆包服务，模型 1.2.6.1，使用可能计费。',
 daily_url:'两路分别填写兼容 OpenAI 流式对话的完整地址，例如 https://example.com/v1/chat/completions。只配置一路时，所有问题由它回答。',
 daily_model:'唤醒和普通对话优先用这里的模型。Qwen3.7-Flash 默认关闭思考。',
 model:'复杂任务优先用这里的模型。以“用日常模型”或“用复杂模型”开头可以指定优先顺序。',
 model_fallback:'两家均配置时，明确欠费后可将本轮对话、相关记忆与已有回执提交给另一家，最多切换一次，5 分钟内优先避开欠费方。'
};
function refreshMode(form){
 const seed=form.elements.engine.value==='seeduplex';
 for(const group of form.querySelectorAll('[data-engine]')){
  group.hidden=group.dataset.engine!==form.elements.engine.value;
  const panel=group.closest('details');panel.hidden=group.hidden;
  if(panel.hidden)panel.open=false;
 }
 refreshSummaries(form);
 const high=form.elements.astra_high.closest('label');
 high.hidden=form.elements.model.value.trim()!=='gpt-6.3-astra';
 for(const key of ['asr_model','asr_url'])form.elements[key].closest('label').hidden=form.elements.asr.value!=='file';
 for(const key of ['voice_create','voice_read','guest_search','notify']){
  const label=form.elements[key].closest('label');
  label.hidden=seed;
  if(hints[key])label.nextElementSibling.hidden=seed;
 }
 $('identityPanel').hidden=seed;
 $('engineHint').textContent=seed?'纯豆包 · 唤醒后实时发送通话音频，识别、对话和声音都由豆包完成。所有人按访客处理，不使用声纹、私人记忆、工具或语音通知。':'经典模式 · 分别选择识别、对话和语音合成服务。识别为主人后可以使用授权的工具。';
}
function makePrefs(c){
 const raw=c;
 c={...c,execution:c.scripts?c.script_mode:c.terminal?'read':'off'};
 prefs={initial:c,dirty:false,raw};
 const f=$('prefs'),identity=$('identityPanel');
 const expanded=f.querySelector('details[open]')?.dataset.key;
 f.replaceChildren();
 const choices={
  reply_style:[['natural','按角色设定'],['brief','简洁直接'],['gentle','温和耐心'],['lively','活泼俏皮']],
  execution:[['off','关闭'],['read','只读查询'],['review','隔离运行 · 逐次确认'],['auto','隔离运行 · 自动执行']],
  engine:[['classic','经典模式'],['seeduplex','纯豆包 · 实时语音']],
  seed_voice:seedVoices,
  asr:[['doubao','豆包 · 流式识别'],['file','HTTP · 文件识别']],
  identity:[['open','开放 · 访客'],['identify','区分主人和访客'],['owner','主人专属']]
 };
 for(const [title,opts,mode] of groups){
  const key=Object.keys(opts)[0];
  const panel=elem('details','');
  panel.setAttribute('name','preferences');
  panel.dataset.key=key;
  const g=elem('fieldset','');g.setAttribute('aria-label',title);
  panel.append(prefSummary(key,title),g);
  panel.open=expanded===key;
  if(mode)g.dataset.engine=mode;
  for(const [k,label] of Object.entries(opts)){
   const l=elem('label',''),name=elem('span',label);
   const input=document.createElement(choices[k]?'select':k==='persona'?'textarea':'input');input.name=k;
   if(choices[k]){
    for(const [value,text] of choices[k])input.add(new Option(text,value));
    input.value=c[k]??choices[k][0]?.[0]??'';
   }else if(k==='persona'){input.rows=3;input.value=c[k]??''}
   else if(k.endsWith('_key')){
    input.type='password';input.autocomplete='off';input.placeholder=c[k]?'已保存 · 留空不变':'尚未配置';
    if(c[k])name.append(btn('移除',async()=>{
     if(prefs.dirty){note('请先保存已修改的设置');return}
     if(k==='seed_key'&&c.engine==='seeduplex'){note('请先切回经典模式并保存');return}
     if(confirm('确认删除这项已保存的密钥？')){const ok=await act('settings',{value:{[k]:''}});if(ok)makePrefs(data.settings)}
    }));
   }else if(typeof c[k]==='boolean'){input.type='checkbox';input.checked=c[k]}
   else{input.type=typeof c[k]==='number'?'number':'text';input.value=c[k]??''}
   l.append(name,input);g.append(l);
   if(k==='engine'){const tip=elem('small','','prefHint');tip.id='engineHint';g.append(tip)}
   if(hints[k])g.append(elem('small',hints[k],'prefHint'));
  }
  if(key==='identity')g.append(identity);
  f.append(panel);
 }
 const bar=elem('footer',''),hint=elem('small','更改语音引擎会结束通话，更改接口需重填密钥。');
 bar.append(hint,elem('button','保存设置','accent'));f.append(bar);
 refreshMode(f);
 $('collapsePrefs').disabled=!f.querySelector('details[open]');
}
function initSettings(){
 const f=$('prefs');
 const collapse=$('collapsePrefs');
 collapse.onclick=()=>{
  for(const p of f.querySelectorAll('details[open]'))p.open=false;
  $('settings').scrollTop=0;
 };
 f.addEventListener('toggle',e=>{
  const panel=e.target;
  if(!panel.matches('details'))return;
  if(panel.open){
   for(const p of f.querySelectorAll('details[open]'))if(p!==panel)p.open=false;
   const top=panel.getBoundingClientRect().top,bar=collapse.parentElement.getBoundingClientRect();
   if(top<bar.bottom||top>bar.bottom+130)$('settings').scrollTop+=top-bar.bottom-6;
  }
  collapse.disabled=!f.querySelector('details[open]');
 },true);
 f.oninput=e=>{prefs.dirty=true;if(e.target.name==='model')refreshMode(f);else refreshSummaries(f)};
 f.onchange=()=>{prefs.dirty=true;refreshMode(f)};
 f.onsubmit=async e=>{
  e.preventDefault();
  const value={};
  for(const el of f.elements){
   if(!el.name||el.closest('label[hidden],fieldset[hidden]'))continue;
   const v=el.type==='number'?Number(el.value):el.type==='checkbox'?el.checked:el.value.trim();
   if(el.type==='password'&&!v)continue;
   if(v!==prefs.initial[el.name])value[el.name]=v;
  }
  if(value.execution){
   const mode=value.execution;
   if(mode==='auto'&&!confirm('允许模型自动读取工作区文件快照、运行隔离脚本并将输出发给模型？主机命令仍需逐次确认。'))return;
   value.terminal=mode!=='off';value.scripts=['review','auto'].includes(mode);
   value.script_mode=mode==='auto'?'auto':'review';delete value.execution;
   if(!value.scripts){value.host_review=false;f.elements.host_review.checked=false}
  }
  if((value.scripts||value.host_review)&&(!f.elements.tools.checked||!f.elements.files.checked)){
   note('请先启用工具调用和工作区');return;
  }
  if(f.elements.host_review.checked&&!['review','auto'].includes(f.elements.execution.value)){note('申请主机命令需要选择确认或自动模式');return}
  if(f.elements.engine.value==='seeduplex'&&!prefs.initial.seed_key&&!value.seed_key){
   note('请先填写豆包实时语音 API Key');f.elements.seed_key.closest('details').open=true;f.elements.seed_key.focus();return;
  }
  if(Object.keys(value).length===0){note('设置未变化');return;}
  if(await act('settings',{value})){prefs=false;note('设置已保存');void sync()}
 };
}

'use strict';
const $=id=>document.getElementById(id);
const phone=location.protocol==='https:';
let locked=false;
if(phone){
 $('logout').hidden=false;
 $('login').classList.add('pair');
 $('login').querySelector('h2').textContent='连接热猫';
 const mark=document.querySelector('.brand svg').cloneNode(true);
 $('login').prepend(mark);
 $('logout').onclick=async()=>{try{await request('logout');location.reload()}catch(e){note(e.message)}};
 $('loginHint').textContent='在电脑上打开「获取手机配对码」，或在泰山派执行 hotcat pair-code。配对后，这台设备会保持登录 30 天。';
 $('unlock').querySelector('input').setAttribute('aria-label','一次性配对码');
 $('unlock').querySelector('input').placeholder='16 位配对码';
 $('unlock').querySelector('input').autocapitalize='none';
 $('unlock').querySelector('button').textContent='配对并登录';
 $('login').oncancel=e=>e.preventDefault();
}
let key=phone?'':location.hash.slice(1)||sessionStorage.getItem('cat')||'';
if(location.hash) history.replaceState(null,'',location.pathname);
let page='chat', data, last='', prefs=false, message='', until=0, polling=false, refresh=false;
const elem=(tag,txt,cls)=>{let el=document.createElement(tag);if(cls)el.className=cls;el.textContent=txt;return el};
const btn=(txt,run)=>{let b=elem('button',txt,'flat');b.type='button';b.onclick=run;return b};
for(const [id,title] of Object.entries({chat:'聊天',voice:'语音',memory:'记忆',tasks:'任务',devices:'设备',settings:'设置'})){
 const b=btn(title,()=>{
  const entering=id==='voice'&&page!==id;
  if(page==='chat'&&id!==page)$('messages').replaceChildren();
  page=id;
  for(const s of document.querySelectorAll('main section'))s.hidden=s.id!==id;
  for(const n of $('nav').children)n.classList.toggle('on',n===b);
  last='';
  if(entering)enterVoice();else sync();
 });
 $('nav').append(b);b.classList.toggle('on',page===id);
}
function note(s){message=s;until=Date.now()+4000;$('banner').hidden=false;$('banner').textContent=s}
async function request(op,more={}){
 const response=await fetch('/api',{method:'POST',headers:{...(!phone?{Authorization:'Bearer '+key}:{}),'Content-Type':'application/json'},body:JSON.stringify({op,...more}),signal:AbortSignal.timeout(7000)});
 if(response.status===403){if(phone){locked=true;if(data){location.reload();throw Error('登录已过期')}if(!$('login').open)$('login').showModal();throw Error(op==='pair'?'配对码无效或已过期，请重新获取':'请先配对')}key='';sessionStorage.removeItem('cat');if(!$('login').open)$('login').showModal();throw Error('请使用本机访问令牌')}
 const v=await response.json();if(v.error)throw Error(v.error);return v;
}
async function act(op,more={}){
 try{let v=await request(op,more);last='';await sync();return v}catch(e){note(e.message)}
}
$('unlock').onsubmit=async e=>{
 e.preventDefault();
 const input=e.target.querySelector('input');
 if(phone){
  if(!/^[0-9a-f]{16}$/i.test(input.value.trim())){$('loginError').textContent='请输入完整的 16 位配对码';return}
  try{await request('pair',{code:input.value.trim()});locked=false;$('loginError').textContent=''}
  catch(e){$('loginError').textContent=e.message;return}
 }else key=input.value.trim();
 input.value='';$('login').close();sync()
};
function bubble(line){
 const box=elem('div','','bubble '+line.role);
 if(line.voice){
  const label=line.role==='user'?line.voice+'语音':line.voice==='访客'?'访客回复':'语音回复';
  box.append(elem('small',label+(line.temporary?' · 临时，挂断后清空':''),'voiceLabel'));
 }
 if(line.role!=='assistant'){box.append(line.content);return box}
 const content=line.content.replace(/^- (?=\S)/gm,'• ');
 // Keep all model output as text, including HTML. Only render paired bold markers.
 let end=0;
 for(const match of content.matchAll(/\*\*([^*\n]+)\*\*/g)){
  box.append(content.slice(end,match.index),elem('strong',match[1]));
  end=match.index+match[0].length;
 }
 box.append(content.slice(end));
 replyActions(box,line);
 const info=line.web;
 if(!info)return box;
 const rows=[];
 for(const source of info.links){
  let url;
  try{url=new URL(source.url)}catch{continue}
  if(!['https:','http:'].includes(url.protocol)||url.username||url.password)continue;
  const link=elem('a',source.title);
  link.href=url.href;link.target='_blank';link.rel='noopener noreferrer nofollow';
  link.append(elem('small',(source.read?'已读取网页':'搜索结果')+' · '+url.hostname));
  rows.push(link);
 }
 const label=[];
 if(info.searches)label.push('搜索摘要');
 if(info.pages)label.push('已读取 '+info.pages+' 个网页');
 if(!label.length)label.push(info.failures?'联网未取得资料':'本轮未联网');
 if(info.failures && (info.pages||info.searches))label.push('部分请求失败');
 const footer=elem(rows.length?'details':'div','','sources');
 const caption=elem(rows.length?'summary':'small',label.join(' · ')+(rows.length?'  ·  查看 '+rows.length+' 条来源':''));
 footer.append(caption,...rows);
 box.append(footer);
 return box;
}
let openingVoice=false;
async function enterVoice(){
 if(openingVoice)return;
 openingVoice=true;
 $('talk').disabled=true;
 if(!data?.settings.voice){$('phase').textContent='正在开启语音…';$('who').textContent=''}
 try{await request('voice_enter')}catch(e){note(e.message)}
 finally{openingVoice=false;await sync()}
}
const voiceLabels={connecting:'连接中',listening:'聆听中',recognizing:'正在识别',thinking:'思考中',speaking:'说话中'};
function display(){
 const {live:l,settings:c}=data;
 $('name').textContent=c.name;$('status').textContent=!c.voice?'文字模式':l.ready?l.active?'对话中':'等待唤醒':'音频未就绪';
 const error=Date.now()<until?message:l.error||l.audio_error||l.notice;
 $('banner').textContent=error;$('banner').hidden=!error;
 $('talk').textContent=!c.voice&&!openingVoice?'重新开启':l.active?'挂断':'直接对话';
 $('talk').disabled=openingVoice||(c.voice&&!l.ready);
 const inCall=c.voice&&l.ready&&l.active;
 const phase=inCall?(voiceLabels[l.phase]||'聆听中'):c.voice?$('status').textContent:openingVoice?'正在开启语音…':'语音已关闭';
 if($('phase').textContent!==phase)$('phase').textContent=phase;
 const hint=l.phase==='speaking'?'可以随时打断我':l.phase==='connecting'?'正在连接豆包':l.phase==='listening'?'请直接说话':'可以继续说';
 $('who').textContent=!c.voice||!l.ready?'':inCall?(c.engine==='seeduplex'?'豆包访客 · ':'')+hint:'说「'+c.wake+'」唤醒我';
 if($('cat').getAttribute('class')!==(l.emotion||'neutral'))$('cat').setAttribute('class',l.emotion||'neutral');
 $('mouth').setAttribute('ry',l.speaking?Math.min(10,l.mouth/7):0);
 $('send').textContent=l.busy?'停止':'发送 ↑';
 $('finger').textContent=l.enrolling?'正在录音，请连续说话 4 秒':c.print?'已在本机保存声纹特征。短句可能无法判断身份。':'暂未录入。开放模式下语音按访客权限处理。';
 if(data.seedVoices)seedVoices=data.seedVoices;
 if(!prefs||(!prefs.dirty&&JSON.stringify(prefs.initial)!==JSON.stringify(c)))makePrefs(c);
 if(page==='devices'){
 const t=l.telemetry;const fresh=t&&Date.now()/1000-t.at<6;
 $('hardware').textContent='控制板 · '+l.board+'　麦克风 · '+(l.ready?'就绪':'未连接')+'　整机 · '+(fresh?(t.amps??'—')+' A / '+(t.watts??'—')+' W':'暂无读数');
 }
 if(!data.chats)return;
 const sig=JSON.stringify([page,data.active,data.chats,data.messages,data.memories,data.jobs,c.files,l.draft,l.busy]);
 if(last===sig)return;last=sig;
 if(page==='chat'){
 renderHistory(data.chats,data.active);
 const m=$('messages');const near=m.scrollHeight-m.scrollTop-m.clientHeight<120;const change=m.dataset.chat!=data.active;m.dataset.chat=data.active;
 m.replaceChildren();
 if(!data.messages.length&&!l.busy){let empty=elem('div','','empty');empty.append(document.querySelector('.brand svg').cloneNode(true),elem('h1','想聊点什么？'),elem('p','输入文字，或切换到语音唤醒我。'));m.append(empty)}
 for(const line of data.messages)m.append(bubble(line));
 if(l.busy)m.append(bubble({role:'assistant',content:l.draft||'正在思考…'}));
 if(near||change)m.scrollTop=m.scrollHeight;
 }
 if(page==='memory'){
 $('memories').replaceChildren();
 for(const {id,text} of data.memories){
 const box=elem('div',text,'box'),r=elem('div','','row');r.append(btn('修改',()=>edit(id,text)),btn('忘记',()=>confirm('删除这条记忆？')&&act('forget',{id})));box.append(r);$('memories').append(box)}
 if(!data.memories.length)$('memories').textContent='还没有长期记忆。';
 }
 if(page==='tasks')renderJobs(data.jobs);
}
async function sync(){
 if(locked)return;
 if(!phone&&!key){if(!$('login').open)$('login').showModal();return}
 if(polling){refresh=true;return}
 polling=true;
 try{
 const full=page!=='voice'||!data;
 const s=await request(full?'state':'status');
 if(!full&&page!=='voice'){refresh=true;return}
 if(!phone)sessionStorage.setItem('cat',key);
 data=s;display();
 }catch(e){if(locked){$('status').textContent='等待配对';return}note(e.message);$('status').textContent='连接中断'}finally{polling=false;if(refresh){refresh=false;void sync()}}
}
$('compose').onsubmit=async e=>{e.preventDefault();if(!data)return;if(data.live.busy){act('stop');return}
 const area=e.target.querySelector('textarea'),text=area.value.trim();if(!text)return;
 $('send').disabled=true;
 const ok=await act('chat',{text,active:Number($('messages').dataset.chat)});
 if(ok&&area.value.trim()===text)area.value='';
 $('send').disabled=false;
};
$('compose').querySelector('textarea').onkeydown=e=>{if(e.key==='Enter'&&!e.shiftKey&&!e.isComposing){e.preventDefault();$('compose').requestSubmit()}};
$('new').onclick=$('mobileNew').onclick=()=>act('select',{id:0});
const listDialog=$('chatList'),editor=$('chatEditor');
$('browse').onclick=()=>{
 listDialog.append($('library'));
 listDialog.showModal();
};
$('closeList').onclick=()=>listDialog.close();
listDialog.onclose=()=>$('side').append($('library'));
let historyKey='';
function renderHistory(chats,active){
 const sig=JSON.stringify([active,chats]);
 if(sig===historyKey)return;
 historyKey=sig;
 const current=chats.find(c=>c.id===active);
 const title=$('current');
 title.disabled=!current;
 title.querySelector('span').textContent=current?.title||'新对话';
 title.onclick=()=>current&&editTitle(current);
 const list=$('history');
 list.replaceChildren();
 if(!chats.length)list.append(elem('p','还没有历史聊天'));
 for(const chat of chats){
  const row=elem('div','',chat.id===active?'on':'');
  const select=btn(chat.title,()=>{
   if(listDialog.open)listDialog.close();
   if(active!==chat.id)act('select',{id:chat.id});
  });
  select.title=chat.title;
  if(chat.id===active)select.setAttribute('aria-current','true');
  const edit=btn('',()=>editTitle(chat));
  edit.append(title.querySelector('svg').cloneNode(true));
  edit.setAttribute('aria-label','修改标题 · '+chat.title);
  edit.title='修改标题或删除';
  row.append(select,edit);
  list.append(row);
 }
}
function editTitle(chat){
 const input=$('chatTitle'),error=$('titleError');
 input.value=chat.title;error.textContent='';
 let saving=false;
 const submit=async remove=>{
  if(saving)return;
  const text=input.value.trim();
  if(!remove&&!text){error.textContent='标题不能为空';return}
  if(remove&&!confirm('删除「'+chat.title+'」及聊天内容？已保存的记忆和任务会保留。'))return;
  saving=true;
  for(const b of editor.querySelectorAll('button'))b.disabled=true;
  try{
   const id=chat.id;
   await request(remove?'delete_chat':'rename',remove?{id}:{id,text});
   editor.close();last='';await sync();
  }catch(e){error.textContent=e.message}
  finally{saving=false;for(const b of editor.querySelectorAll('button'))b.disabled=false}
 };
 editor.oncancel=e=>{if(saving)e.preventDefault()};
 $('renameChat').onsubmit=e=>{e.preventDefault();submit(false)};
 $('deleteChat').onclick=()=>submit(true);
 $('cancelTitle').onclick=()=>editor.close();
 editor.showModal();input.select();
}
$('talk').onclick=()=>data?.settings.voice?act(data.live.active?'hang':'call'):enterVoice();
function edit(id,old){let text=prompt('保存什么？',old);if(text)act('remember',{id,text})}
$('add').onclick=()=>edit(0,'');
initTasks();
initFiles();
$('refresh').onclick=async()=>{let v=await act('system');if(v)$('stats').textContent=JSON.stringify(v,null,2)};
$('clear').onclick=()=>{if(confirm('删除声纹并恢复开放模式？')){prefs=false;act('clear_print')}};
$('enroll').onclick=()=>{if(confirm('开始采集 4 秒本机麦克风声音？仅保存声纹特征，当前语音将暂停。')){prefs=false;act('enroll',{consent:true})}};
initSettings();
async function poll(){await sync();setTimeout(poll,document.hidden?2400:page==='voice'?85:data?.live.busy?350:1200)}
poll();

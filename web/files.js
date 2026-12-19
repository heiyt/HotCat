'use strict';
// Visible image attachments load lazily. Other files open on demand. No preview HTML.
function fileSize(bytes){
 return bytes<1024?bytes+' B':(bytes/1024).toFixed(1)+' KB';
}
function fileLinks(node,files){
 for(const file of files||[]){
  const link=btn('',()=>previewFile(file));
  link.classList.add('fileLink');
  link.append(elem('span',file.name),elem('small',fileSize(file.bytes)+' · 查看'));
  const row=elem('div','','assetRow');
  row.append(link,btn('下载',async()=>{try{downloadFile(await request('file_preview',{name:file.name,sha256:file.sha256}))}catch(e){note(e.message)}}));
  node.append(row);
  if(/\.(png|jpe?g|webp)$/i.test(file.name)){
   const slot=elem('div','');slot.asset=file;
   slot.append(elem('small','正在加载图片…'));
   node.append(slot);watchImage.observe(slot);
  }
 }
}
function replyActions(box,line){
 if(!line.id||!data.settings.files)return;
 fileLinks(box,line.files);
 if(!line.files?.length){
  const save=btn('保存到工作区',()=>saveReply(line,data.active));
  save.classList.add('replySave');
  box.append(save);
 }
}

let fileRequest=0;
function fileScreen(title){
 const d=$('fileBrowser');
 if(!d.open)d.showModal();
 $('fileHeading').textContent=title;
 $('fileError').textContent='';
 $('filePanel').replaceChildren();
 $('fileActions').replaceChildren();
 $('fileHint').textContent='';
 return ++fileRequest;
}
function initFiles(){
 $('openFiles').onclick=listFiles;
 $('taskFiles').onclick=listFiles;
 $('closeFiles').onclick=()=>$('fileBrowser').close();
 $('fileBrowser').onclose=()=>{
  if($('fileBrowser').open)return;
  ++fileRequest;
  $('filePanel').replaceChildren();
  $('fileActions').replaceChildren();
 };
}

async function listFiles(){
 const key=fileScreen('热猫工作区');
 if(!data?.settings.files){
  $('fileHint').textContent='请在设置的「文件与联网」中启用工作区。';return;
 }
 $('fileHint').textContent='正在读取文件…';
 try{
  const files=await request('file_catalog');
  if(key!==fileRequest)return;
  $('fileHint').textContent=files.length?'保存在热猫主机 · '+files.length+' 个文件':'这里还没有文件。可以保存一条聊天回复，或让热猫整理资料并保存。';
  for(const file of files){
   const item=btn('',()=>previewFile(file));
   item.classList.add('fileRow');
   const meta=elem('span','');
   meta.append(elem('strong',file.name),elem('small',new Date(file.modified*1000).toLocaleString()+' · '+fileSize(file.bytes)));
   item.append(meta,elem('span','查看 ›'));
   $('filePanel').append(item);
  }
 }catch(e){if(key===fileRequest){$('fileHint').textContent='';$('fileError').textContent=e.message}}
}
// Warn before downloading programs. Ignore trailing dots/spaces when checking
// Windows extensions and strip direction controls that can disguise the suffix.
const runnableFile=/\.(exe|com|scr|msi|msp|msix|appx|bat|cmd|ps1|psm1|vbs|vbe|js|jse|mjs|cjs|wsf|wsh|hta|lnk|url|reg|cpl|jar|py|pyw|sh|bash|zsh|command|desktop|appimage|apk|dmg|pkg|deb|rpm)$/i;
function downloadFile(file){
 const name=file.name.replace(/[\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g,'');
 if(!name){note('文件名无效，请先在工作区重命名。');return}
 const warning=[];
 if(name!==file.name)warning.push('文件名包含可能掩盖后缀的方向控制符，下载时已移除。');
 if(runnableFile.test(name.replace(/[. ]+$/,'')))warning.push('该文件可能运行程序或命令。请只打开来源可信的文件。');
 if(warning.length&&!confirm(warning.join('\n')+'\n\n确认下载「'+name+'」？'))return;
 const binary=typeof file.base64==='string';
 const bytes=binary?Uint8Array.from(atob(file.base64),c=>c.charCodeAt(0)):file.content;
 // Never render a generated page as HTML in the authenticated management origin.
 const blob=new Blob([bytes],{type:'application/octet-stream'});
 const a=document.createElement('a');
 a.download=name;
 a.href=URL.createObjectURL(blob);
 document.body.append(a);
 a.click();a.remove();
 setTimeout(()=>URL.revokeObjectURL(a.href),30000);
}
async function previewFile(file,saved=false){
 const key=fileScreen(file.name);
 $('fileHint').textContent='正在读取…';
 $('fileActions').append(btn('全部文件',listFiles));
 try{
  const result=await request('file_preview',{name:file.name,sha256:file.sha256});
  if(key!==fileRequest)return;
  $('fileHint').textContent=(saved?'已保存到热猫主机':'热猫工作区')+' · '+fileSize(result.bytes);
  const download=btn('下载到本机',()=>downloadFile(result));
  download.className='accent';$('fileActions').append(download);
  if(result.mime?.startsWith('image/')){
   const image=await decodedImage(result.name,imageUrl(result));
   if(key===fileRequest)$('filePanel').append(image);
  }else $('filePanel').append(elem('pre',result.base64?'二进制文件，请下载后打开。':result.content,'fileContent'));
 }catch(e){
  if(key!==fileRequest)return;
  $('fileHint').textContent='';$('fileError').textContent=e.message;
  $('fileActions').append(btn('重试',()=>previewFile(file,saved)));
 }
}
function saveReply(line,active){
 const key=fileScreen('保存这条回复');
 $('fileHint').textContent='保存回复原文，文件名和后缀均可修改。同名文件不会被覆盖。';
 const form=elem('form','');
 const name=elem('input','');
 name.placeholder='文件名';name.required=true;name.maxLength=120;
 name.setAttribute('aria-label','工作区文件名');
 const subject=(line.content.split('\n').find(s=>s.trim())||'回复').replace(/[\\/:*?"<>|#\u0000-\u001f]/g,'').trim().replace(/^\.+/,'');
 name.value=(Array.from(subject).slice(0,24).join('')||'回复')+'.md';
 const format=elem('select','');
 format.setAttribute('aria-label','保存格式');
 format.append(new Option('Markdown (.md)','.md'),new Option('纯文本 (.txt)','.txt'),new Option('自定义',''));
 name.oninput=()=>{format.value=name.value.trim().match(/\.(md|txt)$/i)?.[0].toLowerCase()||''};
 format.onchange=()=>{
  name.value=name.value.trim().replace(/\.(md|txt)$/i,'')+format.value;
  if(!format.value)name.focus();
 };
 const submit=elem('button','保存','accent');
 form.append(name,format,submit);
 $('filePanel').append(form);
 const d=$('fileBrowser');
 const busy=s=>{submit.disabled=s;$('closeFiles').disabled=s;d.oncancel=s?e=>e.preventDefault():null};
 form.onsubmit=async e=>{
  e.preventDefault();if(submit.disabled||key!==fileRequest)return;
  busy(true);
  try{
   const receipt=await request('file_save_reply',{active,message:line.id,name:name.value.trim()});
   if(key===fileRequest){previewFile(receipt,true);last='';void sync()}
  }catch(err){if(key===fileRequest)$('fileError').textContent=err.message}
  finally{busy(false)}
 };
 name.focus();name.select();
}

function imageUrl(f){
 if(!f.mime?.startsWith('image/')||!f.base64)throw Error('无法预览这张图片');
 return 'data:'+f.mime+';base64,'+f.base64;
}
async function decodedImage(name,url){
 const image=elem('img','','chatImage');
 image.alt=name;image.src=url;
 try{await image.decode()}catch{throw Error('图片解码失败，请重试或下载原文件')}
 return image;
}
function showImageSlot(slot,child){
 if(!slot.isConnected)return;
 // Measure just before the layout change. The reader may have scrolled away
 // while the network request or image decoding was in progress.
 const chat=slot.closest('#messages');
 const follow=chat&&chat.scrollHeight-chat.clientHeight-chat.scrollTop<=2;
 slot.replaceChildren(child);
 if(follow)chat.scrollTop=chat.scrollHeight;
}
const imageCache=new Map();
async function loadChatImage(slot){
 const {name,sha256}=slot.asset;
 const key=JSON.stringify([name,sha256]);
 let pending=imageCache.get(key);
 if(!pending){
  if(imageCache.size>=6)imageCache.delete(imageCache.keys().next().value);
  pending=request('file_preview',{name,sha256}).then(imageUrl);
  imageCache.set(key,pending);
 }
 try{
  const url=await pending;
  if(!slot.isConnected)return;
  const image=await decodedImage(name,url);
  image.onclick=()=>previewFile(slot.asset);
  showImageSlot(slot,image);
 }catch{
  if(imageCache.get(key)===pending)imageCache.delete(key);
  showImageSlot(slot,btn('图片加载失败 · 点击重试',()=>{
   showImageSlot(slot,elem('small','正在加载图片…'));
   void loadChatImage(slot);
  }));
 }
}
const watchImage=new IntersectionObserver(entries=>{
 for(const {target,isIntersecting} of entries){
  if(!isIntersecting)continue;
  watchImage.unobserve(target);
  if(target.isConnected)void loadChatImage(target);
 }
});
function showApprovals(node){
 const host=data.hostRequest,script=data.review;
 if(!host&&!script)return;
 const card=elem('div','','box approval');
 const row=elem('div','','row');
 if(host){
  card.append(elem('strong',host.correction?'修正后的主机命令 · 请重新确认':'主机命令 · 等待你的批准'));
  if(host.correction)card.append(elem('p',host.correction));
  card.append(elem('p',host.who+' 发起 · UID '+host.uid+' · '+host.dir),elem('pre',host.command,'fileContent'),elem('p','将在真实系统运行，可能读写文件或联网。输出将发送给对话模型。仅批准你理解的命令。'));
  if(host.code)card.append(elem('p','主人也可以说「确认执行 '+host.code+'」或「取消执行」'));
  const decide=allow=>act('host_decide' ,{ticket:host.ticket,command:host.command,allow});
  row.append(btn('拒绝',()=>decide(false)),btn('仅执行这一次',()=>confirm('确认在主机执行以下命令？\n'+host.command)&&decide(true)));
 }else{
  card.append(elem('strong',script.name+(script.running?' · 隔离执行中':' · 等待确认')));
  if(!script.running)row.append(btn('查看代码并决定',async()=>{
   const p=await act('review_source');
   if(!p||p.ticket!==script.ticket)return note('申请已变更，请刷新');
   fileScreen('确认离线执行 · '+p.name);
   $('fileHint').textContent='核对下方源码。输出和附件将保存到当前聊天，后续可进入模型上下文。';
   $('filePanel').append(elem('pre',p.source.replace(/[\u202a-\u202e\u2066-\u2069]/g,c=>'\\u'+c.charCodeAt(0).toString(16)),'fileContent'));
   const decide=async op=>{if(await act(op,{ticket:p.ticket,digest:p.digest}))$('fileBrowser').close()};
   $('fileActions').append(btn('拒绝',()=>decide('review_deny')),btn('确认运行一次',()=>decide('review_run')));
  }));
 }
 card.append(row);node.append(card);
}

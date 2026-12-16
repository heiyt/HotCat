'use strict';
// Open file contents only after the paired user selects a file. No preview HTML.
function fileSize(bytes){
 return bytes<1024?bytes+' B':(bytes/1024).toFixed(1)+' KB';
}
function fileLinks(node,files){
 for(const file of files||[]){
  const link=btn('',()=>previewFile(file));
  link.classList.add('fileLink');
  link.append(elem('span',file.name),elem('small',fileSize(file.bytes)+' · 查看'));
  node.append(link);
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
function downloadFile(file){
 // Serve script drafts as plain text, never execute or render them.
 const blob=new Blob([file.content],{type:'text/plain;charset=utf-8'});
 const a=document.createElement('a');
 a.download=/\.(md|txt|json|log|csv|rst|yaml|toml|py|rs|c|cpp|h)$/i.test(file.name)?file.name:file.name+'.txt';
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
  $('filePanel').append(elem('pre',result.content,'fileContent'));
  const download=btn('下载到本机',()=>downloadFile(result));
  download.className='accent';$('fileActions').append(download);
 }catch(e){if(key===fileRequest){$('fileHint').textContent='';$('fileError').textContent=e.message}}
}
function saveReply(line,active){
 const key=fileScreen('保存这条回复');
 $('fileHint').textContent='保存原文到热猫主机。同名文件不会被覆盖。';
 const form=elem('form','');
 const name=elem('input','');
 name.placeholder='文件名';name.required=true;name.maxLength=120;
 name.setAttribute('aria-label','工作区文件名');
 const subject=(line.content.split('\n').find(s=>s.trim())||'回复').replace(/[\\/:*?"<>|#\u0000-\u001f]/g,'').trim().replace(/^\.+/,'');
 name.value=(Array.from(subject).slice(0,24).join('')||'回复')+'.md';
 const submit=elem('button','保存','accent');
 form.append(name,submit);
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

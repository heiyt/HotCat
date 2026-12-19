// Run with node --test tests/download.test.js. No browser profile or service needed.
const {test}=require('node:test');
const assert=require('node:assert/strict');
const vm=require('node:vm');
const fs=require('node:fs');
const path=require('node:path');
const source=fs.readFileSync(path.join(__dirname,'../web/files.js'),'utf8');

function download(file,approve){
 let blob,clicked,revoked,warning;
 const ctx={
  Blob,atob,IntersectionObserver:class {},
  confirm(message){assert.notEqual(approve,undefined,'unexpected warning');warning=message;return approve},
  document:{
   createElement(tag){
    assert.equal(tag,'a');
    return {click(){clicked=this.download},remove(){}};
   },
   body:{append(){}}
  },
  URL:{createObjectURL(b){blob=b;return 'blob:local'},revokeObjectURL(url){revoked=url}},
  setTimeout(fn){fn()}
 };
 vm.runInNewContext(source,ctx);
 ctx.downloadFile(file);
 assert.equal(revoked,clicked?'blob:local':undefined);
 return {name:clicked,blob,warning};
}

test('HTML keeps its name and bytes, with no active HTML blob',async()=>{
 const content='\ufeff<!doctype html>\r\n<title>热猫</title><script>throw 1</script>';
 for(const name of ['作品.html','my.page.HTM','page.HTML']){
  const f=download({name,content});
  assert.equal(f.name,name);
  assert.equal(f.blob.type,'application/octet-stream');
  assert.deepEqual(Buffer.from(await f.blob.arrayBuffer()),Buffer.from(content));
 }
});

test('keep names and bytes regardless of extension or encoding',async()=>{
 for(const name of ['配置.ini','底座.STEP','零件.stl','原文.txt','固件.bin','图层.v1.dxf','备份.tar.gz','README','a.json5']){
  const content='热猫\r\n';
  const text=download({name,content});
  assert.equal(text.name,name);
  assert.equal(await text.blob.text(),content);
  const binary=download({name,base64:'AP8='});
  assert.equal(binary.name,name);
  assert.deepEqual([...new Uint8Array(await binary.blob.arrayBuffer())],[0,255]);
 }
});

test('ask before downloading programs, including disguised names; cancel creates no blob',()=>{
 for(const name of ['page.html.EXE','安装.bat','更新.Ps1','脚本.py','运行.cmd. ','打开.lnk']){
  const cancel=download({name,content:'test'},false);
  assert.ok(cancel.warning.includes(name));
  assert.equal(cancel.name,undefined);
  assert.equal(cancel.blob,undefined);
  assert.equal(download({name,base64:'AAA='},true).name,name);
 }
 const disguised=download({name:'报告\u202egnp.exe',content:''},true);
 assert.equal(disguised.name,'报告gnp.exe');
 assert.ok(disguised.warning.includes('方向控制符')&&disguised.warning.includes('命令'));
});

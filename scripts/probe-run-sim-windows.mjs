// Windows integration test. Requires a debug build, WebView2 and a free Vite port.
import {createServer} from 'vite';
import {createRequire} from 'node:module';
import {spawn} from 'node:child_process';
import {createHash,randomInt} from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import assert from 'node:assert/strict';
import {setTimeout as wait} from 'node:timers/promises';
const target=path.resolve('src-tauri/target');
const {chromium}=createRequire(path.resolve(process.env.VIBE_PROBE_TOOLS,'package.json'))('playwright-core');
const profile=fs.mkdtempSync(path.join(target,'run-sim-'));
const project=path.join(profile,'SW2 LED');
const empty=path.join(profile,'No simulation');
const hash=value=>createHash('sha256').update(value).digest('hex');
const firmware={'CMakeLists.txt':'cmake_minimum_required(VERSION 3.16)\n','main/main.c':'void app_main(void) {}\n'};
for(const dir of [project,empty]){
  fs.mkdirSync(path.join(dir,'main'),{recursive:true});
  for(const [name,src] of Object.entries(firmware))fs.writeFileSync(path.join(dir,name),src);
}
fs.mkdirSync(path.join(project,'simulation'));
function sample(columns){
  // Paired test fixture. The application still reads and validates this file on disk.
  const bytes=[0,0,...columns,0,0,0];
  assert.equal(bytes.length,16);
  const bitmap=bytes.map(x=>'\\x'+x.toString(16).padStart(2,'0')).join('');
  const src='while (1) { if (button12.sw2_get()) { ht16k33.show("'+bitmap+'"); } vTaskDelay(30); }\n';
  const manifest={version:1,runtime:'kidbright-local-v1',source_sha256:hash(src),
    firmware:Object.fromEntries(Object.entries(firmware).map(([k,v])=>[k,hash(v)]))};
  fs.writeFileSync(path.join(project,'simulation/main.sim.js'),'// @kidbright-simulation '+JSON.stringify(manifest)+'\n'+src);
  return bytes.flatMap(b=>Array.from({length:8},(_,y)=>(b>>y)&1)).join(',');
}
const server=await createServer({server:{host:'localhost',port:1420,strictPort:true}});
const port=randomInt(32000,49000);
let app,ide,player,browser;
const shot=(p,name)=>p.screenshot({path:path.join(target,'run-sim-'+name+'.png'),timeout:8000});
try{
  await server.listen();
  app=spawn(path.join(target,'debug/vibe-kidbright.exe'),[],{cwd:profile,windowsHide:true,stdio:'ignore',env:{
    ...process.env,APPDATA:profile,LOCALAPPDATA:profile,WEBVIEW2_USER_DATA_FOLDER:path.join(profile,'WebView'),
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS:'--remote-debugging-address=127.0.0.1 --remote-debugging-port='+port
  }});
  const url='http://127.0.0.1:'+port;
  for(let i=0;i<120;i++){
    if(app.exitCode!==null)throw Error('IDE exited '+app.exitCode);
    try{if((await(await fetch(url+'/json')).json()).length)break;}catch{}
    await wait(250);
  }
  browser=await chromium.connectOverCDP(url);
  const ctx=browser.contexts()[0];
  ctx.setDefaultTimeout(20000);
  const watch=p=>{
    p.on('pageerror',e=>console.error('page error',e.message));
    p.on('console',e=>{if(e.type()==='error')console.error('webview',e.text().slice(0,280));});
  };
  ctx.on('page',watch);
  ide=ctx.pages()[0];watch(ide);
  console.log('IDE',ide.url());
  const run=ide.getByRole('button',{name:'Run Sim',exact:true});
  async function open(dir){
    await ide.waitForFunction(()=>!!window.__TAURI_INTERNALS__ && location.origin === 'http://localhost:1420');
    await ide.evaluate(dir=>localStorage.setItem('vibe-project-dir',dir),dir);
    await ide.reload();
    await run.waitFor({timeout:90000});
    await ide.getByText('CMakeLists.txt',{exact:true}).first().waitFor();
    await wait(1400);
    const defer=ide.getByRole('button',{name:'ใช้ Simulator ก่อน'});
    if(await defer.isVisible())await defer.click();
  }
  async function ready(){
    await player.locator('iframe').waitFor();
    await player.getByRole('status').waitFor({state:'hidden',timeout:120000});
    assert.equal(await player.getByRole('alert').count(),0,await player.locator('body').innerText());
    assert.equal(await player.locator('textarea').count(),0);
    await wait(650);
  }
  async function press(expected,name){
    const canvas=await player.frameLocator('iframe').locator('canvas').first().boundingBox();
    console.log('SW2',canvas);
    await player.mouse.move(canvas.x+canvas.width*.518,canvas.y+canvas.height*.55);
    await player.mouse.down();
    try {
      await player.waitForFunction(expected=>window.trace.some(e=>e.type==='OUTPUT'&&e.payload.matrix===expected),expected,{timeout:9000});
    } finally {await player.mouse.up();}
    await wait(400);await shot(player,name);console.log(name,'verified');
  }
  const hi=sample([127,8,8,8,127,0,65,65,127,65,65]);
  await open(project);
  await shot(ide,'ide');
  const next=ctx.waitForEvent('page',{timeout:30000});
  await run.click();
  player=await next;
  await player.getByText('กำลังเปิดตัวจำลอง…',{exact:true}).waitFor();
  await shot(player,'loading');
  await player.evaluate(()=>{window.trace=[];window.addEventListener('message',e=>{if(e.data?.protocolVersion===1)window.trace.push(e.data);});});
  await player.waitForFunction(()=>window.trace?.some(e=>e.type==='RUN_STARTED'),null,{timeout:90000});
  await ready();
  await shot(player,'board');
  await press(hi,'hi');
  const ok=sample([62,65,65,65,62,0,127,8,20,34,65]);
  await ide.bringToFront();
  await ide.getByRole('button',{name:'Run Sim จาก Vibe Coder'}).click();
  await player.waitForFunction(()=>window.trace.filter(e=>e.type==='RUN_STARTED').length>=2);
  await ready();
  const order=await player.evaluate(()=>window.trace.map(e=>e.type));
  console.log(order.join(' '));
  assert(order.indexOf('RUN_ENDED')>0 && order.indexOf('RUN_ENDED')<order.lastIndexOf('PROGRAM_LOADED'));
  assert.equal(ctx.pages().length,2);
  await press(ok,'ok');
  const hostUrl=await player.locator('iframe').getAttribute('src');
  const closed=player.waitForEvent('close');
  await player.evaluate(()=>window.__TAURI_INTERNALS__.invoke('plugin:window|close',{label:'simulator'})).catch(()=>{});
  await closed;
  await wait(750);
  const reachable=await fetch(hostUrl,{signal:AbortSignal.timeout(2000)}).then(()=>true,()=>false);
  assert.equal(reachable,false,'loopback host must shut down with its player');
  assert(await run.isEnabled());
  console.log('closed while running, host stopped, IDE usable');
  await ide.bringToFront();
  await open(empty);
  const reopened=ctx.waitForEvent('page');
  await run.click();
  player=await reopened;
  await player.getByRole('alert').filter({hasText:'ไม่มีไฟล์จำลอง'}).waitFor();
  await shot(player,'missing');
  await player.getByRole('button',{name:'กลับไปที่ IDE'}).click();
  await wait(1000);
  assert(player.isClosed());assert(await run.isEnabled());
  console.log('missing and return to IDE verified');
}catch(e){
  for(const p of [ide,player])if(p&&!p.isClosed()){
    console.error(p.url(),(await p.locator('body').innerText({timeout:2000}).catch(()=>'' )).slice(0,400));
    await shot(p,p===ide?'ide-debug':'player-debug').catch(()=>{});
  }
  throw e;
}finally{
  if(app&&app.exitCode===null)app.kill();
  await server.close();
  await browser?.close().catch(()=>{});
}

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const { spawn } = require('node:child_process');


const root = path.resolve(__dirname,'../target');
const samples=Number(process.env.CNODES_SAMPLES||8);
assert(Number.isInteger(samples)&&samples>1&&samples<=1000);
const fixture = path.join(root, 'fixture-core.exe');
const oldExe = process.env.CNODES_BASELINE;
const newExe = path.join(root, process.env.CNODES_PROFILE || 'debug', 'cnodes.exe');
const dir = fs.mkdtempSync(path.join(root, 'fixture-'));
// Numeric fixture shared with ops.rs. UDP profiles run only in FixtureCore, never resolve public DNS.
const nodes = Array.from({ length: samples }, (_, i) => ({
  name: 'sample-' + i, server: '8.8.4.4', port: 4000 + i,
  type: 'hysteria2', password: 'test', _best: 200 + i, _exit: 'US',
}));
let tun = true;
let mode = 'global';
let globalNow = 'DIRECT';
let reloads = 0;
let writes = [];
let failRestore = false;
let failPrepare = false;
const controller = http.createServer(async (req, res) => {
  const chunks = [];
  for await (const chunk of req) chunks.push(chunk);
  const rawBody = Buffer.concat(chunks).toString('utf8');
  if (req.url === '/slow-source') {
    fs.writeFileSync(path.join(dir, 'fetch.tsv'), 'begin\tfetch\n');
    await new Promise(resolve => setTimeout(resolve, 1200));
  }
  if (req.url === '/source' || req.url === '/slow-source') {
    res.writeHead(200);
    res.end('proxies: ' + JSON.stringify(nodes.map(({ name, type, server, port, password }) => ({ name, type, server, port, password }))));
    return;
  }
  if (req.url === '/configs?force=true' && req.method === 'PUT') {
    reloads += 1;
    res.writeHead(204);
    res.end();
    return;
  }
  if (req.url === '/proxies/GLOBAL') {
    if (req.method === 'PUT') {
      globalNow = JSON.parse(rawBody).name;
      res.writeHead(204);
      res.end();
      return;
    }
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ now: globalNow }));
    return;
  }
  if (req.url.startsWith('/proxies/') && req.url.includes('/delay?') && req.method === 'GET') {
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ delay: 120 }));
    return;
  }
  assert.equal(req.url, '/configs', `Unexpected controller request: ${req.method} ${req.url}`);
  if (failPrepare && req.method === 'GET' && !fs.existsSync(path.join(dir,'recovery','tun-recovery.json'))) {
    failPrepare = false;
    res.writeHead(503);
    res.end();
    return;
  }
  if (failRestore && req.method === 'PATCH' && rawBody.includes('"enable":true')) {
    res.writeHead(503);
    res.end();
    return;
  }
  if (req.method === 'PATCH') {
    const patch = JSON.parse(rawBody);
    if (patch.tun && typeof patch.tun.enable === 'boolean') {
      writes.push(patch.tun.enable);
      tun = patch.tun.enable;
    }
    if (typeof patch.mode === 'string') {
      mode = patch.mode;
    }
  }
  res.writeHead(200, { 'content-type': 'application/json' });
  res.end(JSON.stringify({ tun: { enable: tun }, mode }));
});

function listen(server) {
  return new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
}
async function ports() {
  const servers = [http.createServer(), http.createServer()];
  await Promise.all(servers.map(listen));
  const values = servers.map(server => server.address().port);
  await Promise.all(servers.map(server => new Promise(resolve => server.close(resolve))));
  return values;
}
function run(exe, args, env, file) {
  return new Promise((resolve, reject) => {
    const log = fs.openSync(file, 'w');
    const child = spawn(exe, args, { env, windowsHide:true, stdio:['ignore',log,log] });
    fs.closeSync(log);
    let sampler;
    const watchdog=setTimeout(()=>{
      child.kill();
      if(sampler) sampler.kill();
      reject(new Error('Replay timed out: '+path.basename(path.dirname(file))));
    }, 2*60*60*1000);
    watchdog.unref();
    const done=code=>{clearTimeout(watchdog);resolve(code);};
    const fail=err=>{clearTimeout(watchdog);child.kill();if(sampler) sampler.kill();reject(err);};
    child.on('error', fail);
    if(env.CNODES_MEASURE==='1' && child.pid) {
      sampler=spawn(fixture,['--measure',String(child.pid),path.dirname(file)],{windowsHide:true,stdio:'ignore'});
      sampler.on('error', fail);
      const exited=proc=>new Promise(done=>proc.once('exit',done));
      Promise.all([exited(child),exited(sampler)]).then(([code,measured])=>{
        if(measured!==0) fail(new Error('Working set sampler failed'));
        else done(code);
      });
    } else child.on('exit', done);
  });
}
function events(runDir, lane) {
  const file = path.join(runDir, lane + '.tsv');
  return fs.existsSync(file) ? fs.readFileSync(file,'utf8').trim().split(/\r?\n/).map(line => line.split('\t')) : [];
}
function secondaryEvents(runDir) {
  const names = fs.readdirSync(runDir)
    .filter(name => /^secondary\d*\.tsv$/.test(name))
    .sort();
  return names.flatMap(name => events(runDir, name.slice(0, -4)));
}
function checkClosed(rows) {
  for (const row of rows.filter(row => row[0] === 'pid')) {
    assert.throws(() => process.kill(+row[1], 0), err => err.code === 'ESRCH');
  }
}

async function exercise(label, exe, stage, extra = {}) {
  const batch=extra.large?Array.from({length:30},(_,i)=>({...nodes[0],name:'test-'+i,port:4000+i})):nodes;
  const runDir = path.join(dir, label);
  fs.mkdirSync(runDir);
  const cfgFile = path.join(runDir, 'settings.json');
  const work = path.join(runDir, 'coretest');
  fs.mkdirSync(work);
  fs.writeFileSync(path.join(runDir, 'pool.json'), JSON.stringify(batch));
  fs.writeFileSync(path.join(runDir, 'scan.json'), JSON.stringify(batch));
  const [port, mixed_port] = await ports();
  fs.writeFileSync(cfgFile, JSON.stringify({
    paths:{coretest:work, data:runDir},
    clash:{exe:fixture,controller:'http://127.0.0.1:'+controller.address().port},
    verify:{retry_transport:!!extra.retry,workers:extra.large?6:2},scan:{exit_workers:extra.large?6:2,retry_exit:!!extra.large,...(extra.delayStop?{handshake_workers:1,refine_workers:1}:{})},
    temp_core:{port,mixed_port},
    network:{control_target:'127.0.0.1:1',control_min_ms:0},
  }));
  const env = {...process.env,CNODES_ROOT:runDir,CNODES_FIXTURE_DIR:runDir,CNODES_MEASURE:extra.interrupt?'0':'1',...extra.env};
  const args = ['--config',cfgFile,stage,'--run',runDir];
  if (stage === 'scan') args.push('--all','--no-sub');
  if (extra.diagnostics) args.push('--diagnostics');
  const before = performance.now();
  writes = [];
  const exit = extra.interrupt
    ? await run(fixture, ['--interrupt-run', exe,
      args.map(arg => '"'+arg+'"').join(' '), path.join(runDir,extra.delayStop?'primary.tsv':'secondary.tsv')], env, path.join(runDir,'signal.log'))
    : await run(exe, args, env, path.join(runDir,'console.log'));
  const seconds = (performance.now() - before) / 1000;
  assert.equal(exit, extra.interrupt ? 130 : 0, runDir);
  assert.deepEqual(writes, [false,true]);
  assert.equal(tun, true);
  assert(!fs.existsSync(path.join(runDir,'tun-recovery.json')));
  assert(!fs.readdirSync(runDir).some(name => name.startsWith('scan-exit-')));
  const first = events(runDir,'primary');
  const second = secondaryEvents(runDir);
  if(extra.large) assert.equal(second.filter(r=>r[0]==='pid').length,5);
  checkClosed(first.concat(second));
  if (extra.delayStop) {
    assert.equal(first.filter(row=>row[0]==='begin' && row[1]==='delay').length,1);
    assert.equal(first.filter(row=>row[0]==='begin' && row[1]==='delay')[0][2],String(extra.delayStop));
    assert(!fs.existsSync(path.join(runDir,'scan-metrics.json')));
    console.log(JSON.stringify({label,seconds,exit,restored:tun,cores:1}));
    return;
  }
  if (extra.interrupt) {
    assert(first.some(row => row[0] === 'pid') && second.some(row => row[0] === 'begin'));
    console.log(JSON.stringify({label, seconds, exit, restored:tun, cores:2}));
    return;
  }
  const rows = first.concat(second);
  assert(rows.filter(row => row[0] === 'switch').every(row => row[2] === '0'));
  assert(rows.filter(row => row[0] === 'end').every(row => row[1] === row[2]));
  const requests = rows.filter(row => row[0] === 'begin');
  assert.equal(rows.filter(row=>row[0]==='end').length,requests.length);
  assert.equal(new Set(requests.map(row => row[1])).size,batch.length);
  const output = JSON.parse(fs.readFileSync(path.join(runDir, stage === 'verify' ? 'verified.json' : 'scan.json')));
  assert.equal(output.length,batch.length);
  assert.deepEqual(output.map(n=>n.port),batch.map(n=>n.port));
  if (stage === 'verify') {
    if (exe === newExe && !extra.env?.CNODES_FAIL_SECONDARY && !extra.env?.CNODES_FAIL_SWITCH) {
      assert(second.some(row => row[0] === 'begin'));
    }
    const expected = ['gstatic','google','cf'];
    if (extra.diagnostics) expected.push('github');
    for(const node of output) {
      assert.equal(node._https_ok,false);
      assert.deepEqual(Object.keys(node._https),expected);
      assert(Object.values(node._https).every(value=>value[0]===0));
    }
    assert.equal(requests.length, batch.length*expected.length*(extra.retry?2:1));
  } else {
    assert(output.every(node=>node._exit===null));
    assert.equal(requests.length,batch.length*(extra.large?3:1));
    if (extra.env?.CNODES_FAIL_SWITCH) {
      assert(second.some(row=>row[0]==='pid'));
      assert.equal(second.filter(row=>row[0]==='begin').length,0);
    } else if (!extra.env?.CNODES_FAIL_SECONDARY) {
      assert(first.some(row=>row[0]==='begin') && second.some(row=>row[0]==='begin'));
      assert.notEqual(first.find(row=>row[0]==='pid')[2],second.find(row=>row[0]==='pid')[2]);
      assert.notEqual(first.find(row=>row[0]==='pid')[3],second.find(row=>row[0]==='pid')[3]);
    } else assert.equal(second.length,0);
  }
  const sameNodePeak = Math.max(...requests.map(row=>+row[3]));
  if(stage==='verify') assert.equal(sameNodePeak, extra.diagnostics ? 4 : 3);
  const peakMiB=Number(fs.readFileSync(path.join(runDir,'peak.txt'),'utf8'))/1048576;
  assert(peakMiB>0);
  console.log(JSON.stringify({label, stage, seconds, peakMiB, cores:rows.filter(r=>r[0]==='pid').length, requests:requests.length, sameNodePeak}));
}

// The proxy intentionally returns 502. No unverified node may reach either publisher.
async function interruptDaemonFetch() {
  const base = path.join(dir, 'daemon-stop');
  fs.mkdirSync(base);
  const address = 'http://127.0.0.1:' + controller.address().port;
  const cfg = path.join(base,'settings.json');
  const sources = path.join(base,'sources.txt');
  const sub = path.join(base,'sub.yaml');
  fs.writeFileSync(sub, 'proxies: []\n');
  fs.writeFileSync(sources,'local ' + address + '/slow-source\n');
  fs.writeFileSync(cfg, JSON.stringify({
    paths: { data:base, coretest:path.join(base,'core'), output:path.join(base,'phone') },
    clash: { controller:address, exe:fixture, subscription:sub },
    network: { proxy:'', fetch_proxy_first:false, control_target:'127.0.0.1:1', control_min_ms:0 }
  }));
  const args = ['--config',cfg,'daemon','--bind','127.0.0.1','--port','0','--sources',sources,
                '--run-on-start','--max-runs','1','--apply'];
  writes = [];
  const rc = await run(fixture, ['--interrupt-run',newExe,args.map(a => '"'+a+'"').join(' '),
    path.join(dir,'fetch.tsv')], {...process.env,CNODES_ROOT:base,CNODES_FIXTURE_DIR:base},
    path.join(base,'signal.log'));
  assert.equal(rc,130);
  assert.deepEqual(writes,[]);
  const status = JSON.parse(fs.readFileSync(path.join(base,'ops','daemon-status.json')));
  assert.equal(status.state,'stopped');
  assert.equal(status.last_status,'cancelled');
  const folder = path.join(base,'runs',fs.readdirSync(path.join(base,'runs'))[0]);
  const summary = JSON.parse(fs.readFileSync(path.join(folder,'summary.json')));
  assert.deepEqual(summary.stages.map(s=>s.name),['recover','prepare','fetch']);
  assert(!fs.existsSync(path.join(folder,'pc-started')));
  assert(!fs.existsSync(path.join(base,'phone','.cnodes-current')));
  console.log(JSON.stringify({label:'daemon-fetch-ctrlc',exit:rc,tunWrites:writes.length}));
}

async function recovery() {
  const base=path.join(dir,'recovery');
  fs.mkdirSync(base);
  const cfg=path.join(base,'settings.json');
  const source=path.join(base,'sources.txt');
  const subscription=path.join(base,'online.yaml');
  const output=path.join(base,'output');
  const address='http://127.0.0.1:'+controller.address().port;
  fs.writeFileSync(source,'fixture '+address+'/source\n');
  fs.writeFileSync(subscription,'proxies: []\n');
  const [port,mixed_port]=await ports();
  fs.writeFileSync(cfg,JSON.stringify({
    paths:{coretest:path.join(base,'core'),data:base,output},
    clash:{exe:fixture,controller:address,subscription},
    temp_core:{port,mixed_port},network:{proxy:"",fetch_proxy_first:false,control_target:'127.0.0.1:1',control_min_ms:0}
  }));
  const env={...process.env,CNODES_ROOT:base,CNODES_FIXTURE_DIR:base,CNODES_MEASURE:'0',CNODES_FIXTURE_DELAY:'150'};
  const folder=path.join(base,'runs','case');
  const latestSummary=()=>path.join(base,'runs',fs.readdirSync(path.join(base,'runs')).sort().at(-1),'summary.json');
  const summary=()=>JSON.parse(fs.readFileSync(latestSummary()));
  const currentSummary=()=>JSON.parse(fs.readFileSync(path.join(folder,'summary.json')));
  writes=[];
  const invoke=(args,label)=>run(newExe,['--config',cfg,...args,'--run','case'],env,path.join(base,label+'.log'));
  assert.equal(await invoke(['maintain','--preview','--sources',source],'first'),1,base);
  assert.equal(summary().failed_stage,'phone',base);
  const metrics=JSON.parse(fs.readFileSync(path.join(folder,'metrics.json')));
  assert.equal(metrics.status,'failed');
  assert.equal(metrics.verify.passed,0);
  assert(metrics.tun_ms.scan>0 && metrics.tun_ms.verify>0);
  assert.equal(JSON.parse(fs.readFileSync(path.join(folder,'checkpoint.json'))).version,2);
  assert(!JSON.stringify(metrics).includes(nodes[0].server));
  assert.deepEqual(writes,[false,true]);
  failRestore=true;
  assert.equal(await invoke(['maintain','--preview','--sources',source],'restore-failure'),1,base);
  assert.equal(summary().failed_stage,'direct_restore');
  assert.equal(summary().counts.verified,samples);
  assert.equal(summary().counts.https_ok,0);
  failRestore=false;
  failPrepare=true;
  assert.equal(await invoke(['resume'],'prepare-failure'),1,base);
  assert.equal(currentSummary().failed_stage,'direct_prepare');
  assert(!fs.existsSync(path.join(base,'tun-recovery.json')));
  assert.equal(tun,true);
  writes=[];
  assert.equal(await invoke(['maintain','--preview','--sources',source],'retained'),1,base);
  assert.deepEqual(writes,[false,true]);
  failRestore=false;
  writes=[];
  failRestore=true;
  assert.equal(await invoke(['maintain','--preview','--sources',source],'restore-resume-failure'),1,base);
  assert.equal(summary().failed_stage,'direct_restore');
  assert.equal(summary().counts.verified,samples);
  assert.equal(summary().counts.https_ok,0);
  failRestore=false;
  writes=[];
  assert.equal(await invoke(['maintain','--preview','--sources',source],'final'),1,base);
  assert.deepEqual(writes,[true,false,true]);
  writes=[];
  assert.equal(await invoke(['resume'],'retry'),1,base);
  assert.deepEqual(writes,[false,true]);
  const stages=currentSummary().stages;
  assert.equal(stages.filter(s=>s.name==='scan').length,1);
  assert.equal(stages.filter(s=>s.name==='verify').length,2);
  assert.equal(currentSummary().failed_stage,'phone');
  assert.equal(currentSummary().counts.verified,samples);
  assert(!fs.existsSync(output));
  assert.equal(fs.readFileSync(subscription,'utf8'),'proxies: []\n');
  fs.appendFileSync(source,'# changed');
  assert.equal(await invoke(['resume'],'changed'),1);
  assert.equal(writes.length,2);
  console.log(JSON.stringify({label:'checkpoint',restored:tun,scan:1,verify:2,published:false}));
}

async function applyFlow() {
  const base = path.join(dir, 'apply');
  fs.mkdirSync(base);
  const runDir = path.join(base, 'runs', 'case');
  fs.mkdirSync(runDir, { recursive: true });
  const backups = path.join(base, 'backups');
  const output = path.join(base, 'phone');
  const sub = path.join(base, 'subscription.yaml');
  const profile = path.join(base, 'profile.yaml');
  const runtime = path.join(base, 'runtime.yaml');
  const initialSub = [
    'proxies:',
    '  - name: old-node',
    '    type: vless',
    '    server: old.example',
    '    port: 443',
    '    uuid: 11111111-1111-4111-8111-111111111111',
    'proxy-groups: []',
    'rules:',
    '  - MATCH,DIRECT',
    '',
  ].join('\n');
  fs.writeFileSync(sub, initialSub);
  fs.writeFileSync(profile, initialSub);
  fs.writeFileSync(runtime, 'proxies: []\nproxy-groups: []\nrules:\n  - MATCH,DIRECT\nmode: global\ntun:\n  enable: true\n');

  const verified = [
    {
      name: 'US01-vless-direct-0.12s',
      type: 'vless',
      server: 'us.example',
      port: 443,
      uuid: '00000000-0000-4000-8000-000000000001',
      _https_ok: true,
      _best: 120,
      _exit: 'US',
    },
    {
      name: 'JP01-vless-direct-0.15s',
      type: 'vless',
      server: 'jp.example',
      port: 443,
      uuid: '00000000-0000-4000-8000-000000000002',
      _https_ok: true,
      _best: 150,
      _exit: 'JP',
    },
  ];
  fs.writeFileSync(path.join(runDir, 'verified.json'), JSON.stringify(verified));

  const cfg = path.join(base, 'settings.json');
  const address = 'http://127.0.0.1:' + controller.address().port;
  fs.writeFileSync(cfg, JSON.stringify({
    paths: { coretest: path.join(base, 'core'), data: base, backup: backups, output },
    clash: { exe: fixture, controller: address, subscription: sub, profile, runtime, tun: true },
  }));
  const env = { ...process.env, CNODES_ROOT: base, CNODES_FIXTURE_DIR: base, CNODES_MEASURE: '0' };

  const phoneRc = await run(newExe, ['--config', cfg, 'build-phone', '--run', 'case'], env, path.join(base, 'phone.log'));
  assert.equal(phoneRc, 0, base);
  const currentPtr = path.join(output, '.cnodes-current');
  assert(fs.existsSync(currentPtr), 'phone pointer missing');
  const activeId = fs.readFileSync(currentPtr, 'utf8').trim();
  assert(fs.existsSync(path.join(output, '.cnodes-generations', activeId, 'shadowrocket-sub.txt')));

  reloads = 0;
  const pcRc = await run(newExe, ['--config', cfg, 'build-pc', '--run', 'case', '--apply'], env, path.join(base, 'pc.log'));
  assert.equal(pcRc, 0, base);
  assert(reloads >= 1, 'expected controller reload during apply');
  const subText = fs.readFileSync(sub, 'utf8');
  assert.equal(subText, fs.readFileSync(profile, 'utf8'));
  assert(subText.includes('us.example') && subText.includes('jp.example'));
  const backupDirs = fs.readdirSync(backups);
  assert.equal(backupDirs.length, 1);
  const journal = JSON.parse(fs.readFileSync(path.join(backups, backupDirs[0], 'apply-journal.json'), 'utf8'));
  assert.equal(journal.state, 'committed');
  console.log(JSON.stringify({ label: 'apply-commit', reloads, state: journal.state }));
}

(async () => {
  let passed=false;
  await listen(controller);
  try {
    if (process.argv.includes('--smoke')) {
      await interruptDaemonFetch();
      await recovery();
      await applyFlow();
      await exercise('six-verify',newExe,'verify',{large:true,retry:true,env:{CNODES_FIXTURE_DELAY:'250'}});
      await exercise('six-scan',newExe,'scan',{large:true,env:{CNODES_FIXTURE_DELAY:'250'}});
      await exercise('verify-B',newExe,'verify',{diagnostics:true});
      await exercise('verify-fail',newExe,'verify',{env:{CNODES_FAIL_SECONDARY:'1'}});
      await exercise('verify-switch',newExe,'verify',{env:{CNODES_FAIL_SWITCH:'1'}});
      await exercise('scan-B',newExe,'scan');
      await exercise('fallback-B',newExe,'scan',{env:{CNODES_FAIL_SECONDARY:'1'}});
      await exercise('switch-fallback-B',newExe,'scan',{env:{CNODES_FAIL_SWITCH:'1'}});
      for (const [label,threshold] of [['handshake-ctrlc',1],['refine-ctrlc',samples+1]]) {
        await exercise(label,newExe,'scan',{interrupt:true,delayStop:threshold,env:{CNODES_INTERRUPT_DELAY:String(threshold)}});
      }
      await exercise('verify-ctrlc',newExe,'verify',{interrupt:true,env:{CNODES_FIXTURE_DELAY:'3000'}});
      await exercise('ctrlc-B',newExe,'scan',{interrupt:true,env:{CNODES_FIXTURE_DELAY:'3000'}});
      passed=true;
      return;
    }
    assert(oldExe && fs.existsSync(oldExe),'Set CNODES_BASELINE to the previous cnodes.exe');
    for (let i=0;i<3;i++) {
      const order=i%2===0 ? [['A',oldExe],['B',newExe]] : [['B',newExe],['A',oldExe]];
      for (const stage of ['scan','verify']) {
        for (const [side,exe] of order) await exercise(stage+'-'+side+i,exe,stage);
      }
    }
    passed=true;
  } finally {
    controller.closeAllConnections();
    controller.close();
    if (!passed) console.error('Replay evidence retained: '+dir);
    if (passed && process.env.CNODES_KEEP_FIXTURE !== '1') {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  }
})().catch(err => { console.error(err); process.exitCode=1; });

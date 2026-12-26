const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const dgram = require('node:dgram');
const { spawn } = require('node:child_process');


const root = path.resolve(__dirname,'../target');
const samples=Number(process.env.CNODES_SAMPLES||8);
assert(Number.isInteger(samples)&&samples>1&&samples<=1000);
const fixture = path.join(root, 'fixture-core.exe');
const oldExe = process.env.CNODES_BASELINE;
const newExe = process.env.CNODES_REPLAY_EXE || path.join(root, process.env.CNODES_PROFILE || 'debug', 'cnodes.exe');
const dir = fs.mkdtempSync(path.join(root, 'fixture-'));
// Numeric fixture shared with ops.rs. UDP profiles run only in FixtureCore, never resolve public DNS.
const nodes = Array.from({ length: samples }, (_, i) => ({
  name: 'sample-' + i, server: '8.8.4.4', port: 4000 + i,
  type: 'hysteria2', password: 'test', _best: 200 + i, _exit: 'US',
}));
let tun = true;
let fault, failedUrl, injected;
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
  if (req.url === '/source-20') {
    const batch20 = Array.from({ length: 20 }, (_, i) => ({
      name: 'reuse-' + i, server: '8.8.4.4', port: 4000 + i, type: 'hysteria2', password: 'test',
    }));
    res.writeHead(200);
    res.end('proxies: ' + JSON.stringify(batch20));
    return;
  }
  if (req.url === '/configs?force=true' && req.method === 'PUT') {
    reloads += 1;
    if (fault === 'rollback-fail' && reloads > 1) {res.writeHead(503); res.end(); return;}
    if (fault === 'prune-mismatch' && reloads === 2) { mode = 'rule'; }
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
    failedUrl ??= req.url;
    if (fault === 'all-dead' || (req.url === failedUrl && ['dead','partial-503','malformed','rollback-fail','prune-mismatch'].includes(fault))) {
      injected++;
      if (fault === 'malformed') { res.writeHead(200); res.end('{}'); return; }
      res.writeHead(503);
      res.end(['dead','all-dead','prune-mismatch'].includes(fault) ? JSON.stringify({message:'An error occurred in the delay test'}) : '');
      return;
    }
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
      if (fault !== 'ignored-patch' && fault !== 'no-prune-mismatch' && !(fault === 'prune-mismatch' && reloads === 2)) mode = patch.mode;
    }
  }
  res.writeHead(200, { 'content-type': 'application/json' });
  res.end(JSON.stringify({ tun: { enable: tun }, mode }));
});

function listen(server) {
  return new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
}
function listenAt(server, port) {
  return new Promise((resolve, reject) => {
    const onError = err => { server.off('listening', onListening); reject(err); };
    const onListening = () => { server.off('error', onError); resolve(); };
    server.once('error', onError);
    server.listen(port, '127.0.0.1', onListening);
  });
}
async function ports() {
  const controller = http.createServer();
  await listenAt(controller, 0);
  const controllerPort = controller.address().port;
  const low = 20000, span = 49152 - low;
  const offset = Date.now() % span;
  try {
    for (let step = 0; step < span; step++) {
      const port = low + ((offset + step) % span);
      if (port === controllerPort) continue;
      const udp = dgram.createSocket('udp4');
      let tcp;
      try {
        await new Promise((resolve, reject) => {
          udp.once('error', reject);
          udp.bind(port, '127.0.0.1', resolve);
        });
        tcp = http.createServer();
        await listenAt(tcp, port);
      } catch {
        try { udp.close(); } catch {}
        if (tcp?.listening) await new Promise(resolve => tcp.close(resolve));
        continue;
      }
      await new Promise(resolve => tcp.close(resolve));
      await new Promise(resolve => udp.close(resolve));
      return [controllerPort, port];
    }
    throw new Error('unable to reserve TCP+UDP replay ports');
  } finally {
    await new Promise(resolve => controller.close(resolve));
  }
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
  const batch=extra.count?Array.from({length:extra.count},(_,i)=>({...nodes[0],name:'test-'+i,port:4000+i})):extra.large?Array.from({length:30},(_,i)=>({...nodes[0],name:'test-'+i,port:4000+i})):nodes;
  const runDir = path.join(dir, label);
  fs.mkdirSync(runDir);
  const cfgFile = path.join(runDir, 'settings.json');
  const work = path.join(runDir, 'coretest');
  fs.mkdirSync(work);
  fs.writeFileSync(path.join(runDir, 'pool.json'), JSON.stringify(batch));
  fs.writeFileSync(path.join(runDir, 'scan.json'), JSON.stringify(batch));
  const [port, mixed_port] = await ports();
  fs.writeFileSync(cfgFile, JSON.stringify({schema_version: 2,
    paths:{coretest:work, data:runDir},
    clash:{exe:fixture,controller:'http://127.0.0.1:'+controller.address().port},
    verify:{retry_transport:!!extra.retry,workers:extra.width??(extra.large?6:2),...(extra.verifyConcurrency?{concurrency:extra.verifyConcurrency}:{})},
    scan:{exit_workers:extra.width??(extra.large?6:2),retry_exit:!!(extra.large || extra.retryExit),...(extra.exitConcurrency?{exit_concurrency:extra.exitConcurrency}:{}),...(extra.overlap?{handshake_workers:8,refine_workers:3}:{}),...(extra.delayStop?{handshake_workers:1,refine_workers:1}:{})},
    temp_core:{port,mixed_port,switch_wait_ms:extra.wait??300,...(extra.routingMode?{routing_mode:extra.routingMode}:{})},
    network:{control_target:'127.0.0.1:1',control_min_ms:0,...(extra.alreadyOff?{bypass_mode:'auto'}:{})},
  }));
  const env = {...process.env,CNODES_ROOT:runDir,CNODES_FIXTURE_DIR:runDir,CNODES_FIXTURE_SITES:"0",CNODES_MEASURE:extra.interrupt?'0':'1',...extra.env};
  const args = ['--config',cfgFile,stage,'--run',runDir];
  if (stage === 'scan') args.push('--all','--no-sub');
  if (extra.diagnostics) args.push('--diagnostics');
  const before = performance.now();
  writes = [];
  if (extra.crash) {
    const bystander = spawn(process.execPath, ['-e', 'setTimeout(()=>{},60000)'], { windowsHide: true, stdio: 'ignore' });
    try {
      const proc=spawn(exe,args,{env:{...env,CNODES_CRASH_PHASE:extra.crash,CNODES_FIXTURE_DELAY:'5000'},windowsHide:true,stdio:'ignore'});
      const ended=new Promise(resolve=>proc.once('exit',resolve));
      const pidFile=path.join(runDir,'check.pid');
      const testing=extra.crash==='test';
      const ready=()=>testing?fs.existsSync(pidFile)&&Number(fs.readFileSync(pidFile,'utf8'))>0:secondaryEvents(runDir).some(r=>r[0]==='begin');
      try {
        for(let i=0;i<250&&!ready();i++)await new Promise(r=>setTimeout(r,50));
        assert(ready(),label);
      } finally {proc.kill();await ended;}
      const pids=testing?[['pid',fs.readFileSync(pidFile,'utf8')]]:events(runDir,'primary').concat(secondaryEvents(runDir)).filter(r=>r[0]==='pid');
      assert.equal(pids.length,testing?1:2);
      await new Promise(r=>setTimeout(r,1000));
      checkClosed(pids);
      assert.doesNotThrow(() => process.kill(bystander.pid, 0), 'bystander process must survive parent crash');
      for(const row of pids) for(const port of row.slice(2)){
        const probe=http.createServer();
        await new Promise((resolve,reject)=>probe.once('error',reject).listen(Number(port),'127.0.0.1',resolve));
        await new Promise(resolve=>probe.close(resolve));
      }
      assert(!tun && fs.existsSync(path.join(runDir,'tun-recovery.json')));
      assert.equal(await run(exe,args,{...env,CNODES_MEASURE:'0',CNODES_FIXTURE_DELAY:'60'},path.join(runDir,'resume.log')),0);
      assert.deepEqual(writes,[false,true,false,true]);
      assert(tun && !fs.existsSync(path.join(runDir,'tun-recovery.json')));
      console.log(JSON.stringify({label,reaped:pids.length,bystanderAlive:true,restored:tun}));
    } finally {
      try { bystander.kill(); } catch {}
    }
    return;
  }
  const waitPrimary = extra.delayStop || extra.routingMode === 'direct';
  const exit = extra.interrupt
    ? await run(fixture, ['--interrupt-run', exe,
      args.map(arg => '"'+arg+'"').join(' '), path.join(runDir,waitPrimary?'primary.tsv':'secondary.tsv')], env, path.join(runDir,'signal.log'))
    : await run(exe, args, env, path.join(runDir,'console.log'));
  const seconds = (performance.now() - before) / 1000;
  assert.equal(exit, extra.interrupt ? 130 : extra.primaryFault ? 1 : 0, runDir);
  assert.deepEqual(writes, extra.alreadyOff ? [] : [false,true]);
  assert.equal(tun, !extra.alreadyOff);
  if (extra.alreadyOff) {
    const timing = JSON.parse(fs.readFileSync(path.join(runDir,'direct-session.json')));
    assert.equal(timing.path,'already_off');
    assert.equal(timing.off_ms,0);
    assert.equal(timing.disabled_confirmed,false);
    assert.equal(timing.restore_confirmed,false);
  }
  assert(!fs.existsSync(path.join(runDir,'tun-recovery.json')));
  assert(!fs.readdirSync(runDir).some(name => name.startsWith('scan-exit-')));
  const first = events(runDir,'primary');
  const second = secondaryEvents(runDir);
  if(extra.large) assert.equal(second.filter(r=>r[0]==='pid').length,5);
  checkClosed(first.concat(second));
  if (extra.primaryFault) {
    assert(!fs.existsSync(path.join(runDir,'scan-metrics.json')));
    console.log(JSON.stringify({label,exit,restored:tun}));return;
  }
  if (extra.delayStop) {
    assert.equal(first.filter(row=>row[0]==='begin' && row[1]==='delay').length,1);
    assert.equal(first.filter(row=>row[0]==='begin' && row[1]==='delay')[0][2],String(extra.delayStop));
    assert(!fs.existsSync(path.join(runDir,'scan-metrics.json')));
    console.log(JSON.stringify({label,seconds,exit,restored:tun,cores:1}));
    return;
  }
  if (extra.interrupt) {
    if (extra.routingMode === 'direct') {
      assert(first.some(row => row[0] === 'pid') && first.some(row => row[0] === 'begin'));
      assert.equal(second.length, 0);
      console.log(JSON.stringify({label, seconds, exit, restored:tun, cores:1}));
    } else {
      assert(first.some(row => row[0] === 'pid') && second.some(row => row[0] === 'begin'));
      console.log(JSON.stringify({label, seconds, exit, restored:tun, cores:2}));
    }
    return;
  }
  const rows = first.concat(second);
  const metrics=JSON.parse(fs.readFileSync(path.join(runDir,stage+'-metrics.json')));
  const isDirect = metrics.routing_mode === 'direct';
  if (extra.expectRouting) assert.equal(metrics.routing_mode ?? 'global', extra.expectRouting, label);
  if (isDirect) {
    assert.equal(second.length, 0, 'direct mode must not start secondary cores');
    assert.equal(first.filter(row => row[0] === 'switch').length, 0, 'direct mode must not switch GLOBAL');
    assert.equal(metrics.switches, 0);
  } else {
    assert(rows.filter(row => row[0] === 'switch').every(row => row[2] === '0'));
  }
  assert(rows.filter(row => row[0] === 'end').every(row => row[1] === row[2]));
  const requests = rows.filter(row => row[0] === 'begin');
  assert.equal(rows.filter(row=>row[0]===(extra.burst?'stall':'end')).length,requests.length);
  assert.equal(new Set(requests.map(row => row[1])).size,batch.length);
  const output = JSON.parse(fs.readFileSync(path.join(runDir, stage === 'verify' ? 'verified.json' : 'scan.json')));
  assert.equal(output.length,batch.length);
  assert.deepEqual(output.map(n=>n.port),batch.map(n=>n.port));
  if (stage === 'verify') {
    if (!isDirect && exe === newExe && !extra.env?.CNODES_FAIL_SECONDARY && !extra.env?.CNODES_FAIL_SWITCH) {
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
    if (isDirect) assert.equal(metrics.cores, 1);
  } else {
    assert(output.every(node=>node._exit===null));
    assert.equal(requests.length,batch.length*(extra.large || extra.retryExit ? 3 : 1));
    if (extra.retryExit) {
      assert.equal(metrics.exit_retries, batch.length);
      assert.equal(metrics.working_lanes, extra.exitConcurrency);
      for (const name of new Set(requests.map(row => row[1]))) {
        assert.equal(requests.filter(row => row[1] === name).length, 3);
      }
    }
    if (isDirect) {
      assert(first.some(row => row[0] === 'begin'));
    } else if (extra.env?.CNODES_FAIL_SWITCH) {
      assert(second.some(row=>row[0]==='pid'));
      assert.equal(second.filter(row=>row[0]==='begin').length,0);
    } else if (!extra.env?.CNODES_FAIL_SECONDARY) {
      assert(first.some(row=>row[0]==='begin') && second.some(row=>row[0]==='begin'));
      assert.notEqual(first.find(row=>row[0]==='pid')[2],second.find(row=>row[0]==='pid')[2]);
      assert.notEqual(first.find(row=>row[0]==='pid')[3],second.find(row=>row[0]==='pid')[3]);
    } else assert.equal(second.length,0);
  }
  if (extra.burst) {
    assert.equal(metrics.first_transport_failures,requests.length);
    assert.equal(metrics.final_failed_nodes,batch.length);
    assert(metrics.latency_ms.p50>=11000);
    assert.equal(metrics.transport_failures,requests.length);
  }
  if(extra.dual) {
    const handshake=events(runDir,'handshake');
    assert(handshake.some(r=>r[0]==='pid'));
    checkClosed(handshake);
    assert.equal(metrics.handshake_fallbacks,1);
    assert.equal(metrics.handshake_attempts,400);
    assert.equal(metrics.handshake_passed,400);
  }
  if(extra.overlap) {
    assert(metrics.handshake_peak<=8 && metrics.refine_peak<=3);
    assert(metrics.overlapped_refinements>0);
    if (isDirect) {
      assert(metrics.overlapped_exits > 0 && metrics.overlapped_exits < batch.length);
      assert(metrics.working_lanes <= extra.exitConcurrency);
    }
    assert(output.every(n=>n._rounds.join(',')==='173,173,173'));
  }
  if (stage==='verify' && (extra.large || extra.checkDeferred)) {
    assert.equal(metrics.first_failed_nodes,batch.length);
    assert.equal(metrics.retries,batch.length);
    assert(metrics.deferred_retries>0);
    assert.equal(metrics.final_failed_nodes,batch.length);
  }
  if(extra.width) {
    const failures=extra.env?.CNODES_FAIL_LANES?.split(',').filter(Boolean).length||0;
    assert.equal(metrics.init_failures,failures);
    assert.equal(metrics.lanes??metrics.exit_workers,extra.width-failures);
    assert.equal(metrics.working_lanes,extra.width-failures);
  }
  const sameNodePeak = Math.max(...requests.map(row=>+row[3]));
  if (stage === 'verify') {
    const width = extra.diagnostics ? 4 : 3;
    assert(sameNodePeak <= width, label);
    if (extra.overlapProbe) {
      assert(!rows.some(row => row[0] === 'overlap-timeout'), label);
      assert.equal(new Set(requests.map(row => row[2])).size, width, label);
      assert.equal(sameNodePeak, width, label);
    }
  }
  const peakMiB=Number(fs.readFileSync(path.join(runDir,'peak.txt'),'utf8'))/1048576;
  assert(peakMiB>0);
  const timing = process.argv.includes('--scan-schedule')
    ? {handshake_ms:metrics.handshake_ms, refine_ms:metrics.refine_ms, handshake_peak:metrics.handshake_peak, refine_peak:metrics.refine_peak}
    : {};
  console.log(JSON.stringify({label, stage, seconds, peakMiB, ...timing, p95:metrics.latency_ms?.p95,cores:rows.filter(r=>r[0]==='pid').length, requests:requests.length, sameNodePeak}));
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
  fs.writeFileSync(cfg, JSON.stringify({schema_version: 2,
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
  fs.writeFileSync(cfg,JSON.stringify({schema_version: 2,
    paths:{coretest:path.join(base,'core'),data:base,output},
    clash:{exe:fixture,controller:address,subscription},
    scan:{retry_exit:false},verify:{retry_transport:false},
    temp_core:{port,mixed_port,switch_wait_ms:20},network:{proxy:"",fetch_proxy_first:false,control_target:'127.0.0.1:1',control_min_ms:0}
  }));
  const env={...process.env,CNODES_ROOT:base,CNODES_FIXTURE_DIR:base,CNODES_MEASURE:'0',CNODES_FIXTURE_DELAY:'60'};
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
  assert.equal(metrics.direct_session.path,'disable_tun');
  assert(metrics.direct_session.off_ms>=metrics.tun_ms.scan+metrics.tun_ms.verify);
  assert(metrics.direct_session.restore_confirmed && metrics.direct_session.disabled_confirmed);
  assert.equal(metrics.attempt,1);
  assert.equal(metrics.verify.first_failed_nodes,samples);
  assert.equal(metrics.verify.final_failed_nodes,samples);
  assert.equal(metrics.verify.first_transport_failures,samples*3);
  assert.equal(metrics.verify.returned_jobs,0);
  assert.equal(JSON.parse(fs.readFileSync(path.join(folder,'checkpoint.json'))).version,2);
  assert(!JSON.stringify(metrics).includes(nodes[0].server));
  assert.deepEqual(writes,[false,true]);
  failRestore=true;
  assert.equal(await invoke(['maintain','--preview','--sources',source],'restore-failure'),10,base);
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
  assert.equal(await invoke(['maintain','--preview','--sources',source],'restore-resume-failure'),10,base);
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
  const resumed=JSON.parse(fs.readFileSync(path.join(folder,'metrics.json')));
  assert.equal(resumed.attempt,3);
  assert(resumed.work_ms>resumed.attempt_ms && resumed.duration_ms>=resumed.work_ms-100);
  assert.equal(resumed.stages_ms.verify,resumed.attempt_stages_ms['1'].verify+resumed.attempt_stages_ms['3'].verify);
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

async function applyFlow(scenario = 'commit') {
  fault = scenario;
  failedUrl = null;
  injected = 0;
  mode = ['ignored-patch','no-prune-mismatch'].includes(fault) ? 'rule' : 'global';
  tun = fault !== 'tun-mismatch';
  globalNow = 'DIRECT';
  const original = {mode,tun,globalNow};
  const base = path.join(dir, 'apply-'+fault);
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

  const before = [sub,profile,runtime].map(p=>fs.readFileSync(p));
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
  fs.writeFileSync(cfg, JSON.stringify({schema_version: 2,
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
  const pcRc = await run(newExe, ['--config', cfg, 'build-pc', '--run', 'case', '--apply', ...(fault==='no-prune-mismatch'?['--no-prune']:[])], env, path.join(base, 'pc.log'));
  const commit = ['commit','dead'].includes(fault);
  assert.equal(pcRc, commit ? 0 : fault === 'rollback-fail' ? 10 : 9, base);
  assert(reloads >= 1, 'expected controller reload during apply');
  const subText = fs.readFileSync(sub, 'utf8');
  assert.equal(subText, fs.readFileSync(profile, 'utf8'));
  if (commit) {
    assert.equal(['us.example','jp.example'].filter(n=>subText.includes(n)).length,fault==='dead'?1:2);
    assert.equal(reloads,fault==='dead'?2:1);
  } else {
    assert.deepEqual([sub,profile,runtime].map(p=>fs.readFileSync(p)),before);
    if (fault === 'prune-mismatch') assert.equal(reloads, 3);
    if (fault !== 'rollback-fail') assert.deepEqual({mode,tun,globalNow},original);
  }
  if (['dead','partial-503','malformed','rollback-fail','prune-mismatch'].includes(fault)) assert.equal(injected,2);
  if (fault==='all-dead') assert.equal(injected,4);
  const backupDirs = fs.readdirSync(backups);
  assert.equal(backupDirs.length, 1);
  const journal = JSON.parse(fs.readFileSync(path.join(backups, backupDirs[0], 'apply-journal.json'), 'utf8'));
  assert.equal(journal.state, commit?'committed':fault==='rollback-fail'?'pending':'restored');
  console.log(JSON.stringify({ label: 'apply-'+fault, reloads, state: journal.state }));
  fault = null; tun = true; mode = 'global'; globalNow = 'DIRECT';
}

async function nestedJob() {
  const runDir = path.join(dir, 'nested-job');
  fs.mkdirSync(runDir);
  const cfgFile = path.join(runDir, 'settings.json');
  const work = path.join(runDir, 'coretest');
  fs.mkdirSync(work);
  fs.writeFileSync(path.join(runDir, 'scan.json'), JSON.stringify(nodes));
  const [port, mixed_port] = await ports();
  fs.writeFileSync(cfgFile, JSON.stringify({schema_version: 2,
    paths:{coretest:work, data:runDir},
    clash:{exe:fixture,controller:'http://127.0.0.1:'+controller.address().port},
    verify:{retry_transport:false,workers:2},
    temp_core:{port,mixed_port,routing_mode:'global',switch_wait_ms:50},
    network:{control_target:'127.0.0.1:1',control_min_ms:0},
  }));
  const env = {...process.env,CNODES_ROOT:runDir,CNODES_FIXTURE_DIR:runDir,CNODES_MEASURE:'0',CNODES_FIXTURE_DELAY:'50'};
  writes = [];
  const rc = await run(fixture, ['--nested-job-run', newExe, '--config', cfgFile, 'verify', '--run', runDir], env, path.join(runDir, 'nested.log'));
  assert.equal(rc, 0, runDir);
  assert.deepEqual(writes, [false, true]);
  assert.equal(tun, true);
  assert(!fs.existsSync(path.join(runDir, 'tun-recovery.json')));
  checkClosed(events(runDir, 'primary').concat(secondaryEvents(runDir)));
  console.log(JSON.stringify({label:'nested-job',exit:rc,restored:tun}));
}

async function crossStageReuse() {
  const base = path.join(dir, 'cross-stage-reuse');
  fs.mkdirSync(base);
  const cfg = path.join(base, 'settings.json');
  const source = path.join(base, 'sources.txt');
  const subscription = path.join(base, 'online.yaml');
  const address = 'http://127.0.0.1:' + controller.address().port;
  fs.writeFileSync(source, 'fixture ' + address + '/source-20\n');
  fs.writeFileSync(subscription, 'proxies: []\n');
  const [port, mixed_port] = await ports();
  fs.writeFileSync(cfg, JSON.stringify({schema_version: 2,
    paths:{coretest:path.join(base,'core'),data:base,output:path.join(base,'output')},
    clash:{exe:fixture,controller:address,subscription},
    scan:{exit_workers:4,retry_exit:false},
    verify:{workers:4,retry_transport:false},
    temp_core:{port,mixed_port,routing_mode:'global',switch_wait_ms:50},
    network:{proxy:'',fetch_proxy_first:false,control_target:'127.0.0.1:1',control_min_ms:0},
  }));
  const env = {...process.env,CNODES_ROOT:base,CNODES_FIXTURE_DIR:base,CNODES_MEASURE:'0',CNODES_FIXTURE_DELAY:'50',CNODES_FAIL_SWITCH_LANES:'1'};
  writes = [];
  const rc = await run(newExe, ['--config', cfg, 'maintain', '--preview', '--sources', source, '--run', 'case'], env, path.join(base, 'maintain.log'));
  assert.equal(rc, 1, base);
  assert.deepEqual(writes, [false, true]);
  assert.equal(tun, true);
  checkClosed(events(base, 'primary').concat(secondaryEvents(base)));
  const folder = path.join(base, 'runs', 'case');
  const summary = JSON.parse(fs.readFileSync(path.join(folder, 'summary.json'), 'utf8'));
  assert.equal(summary.failed_stage, 'phone');
  const scanMetrics = JSON.parse(fs.readFileSync(path.join(folder, 'scan-metrics.json'), 'utf8'));
  assert.equal(scanMetrics.planned_lanes, 4);
  assert.equal(scanMetrics.switch_failures, 1);
  assert(scanMetrics.returned_jobs >= 1);
  assert.equal(scanMetrics.working_lanes, 3);
  const verifyMetrics = JSON.parse(fs.readFileSync(path.join(folder, 'verify-metrics.json'), 'utf8'));
  assert.equal(verifyMetrics.planned_lanes, 4);
  assert.equal(verifyMetrics.lanes, 4);
  assert.equal(verifyMetrics.working_lanes, 4);
  assert.equal(verifyMetrics.init_failures, 0);
  assert.equal(verifyMetrics.switch_failures, 0);
  const logText = fs.readFileSync(path.join(folder, 'logs', 'maintain.log'), 'utf8');
  assert(logText.includes('复用扫描临时内核池'), 'expected verify to reuse scan core pool');
  const pidCount = name => events(base, name).filter(r => r[0] === 'pid').length;
  assert.equal(pidCount('primary'), 1);
  assert.equal(pidCount('secondary'), 2);
  assert.equal(pidCount('secondary2'), 1);
  assert.equal(pidCount('secondary3'), 1);
  console.log(JSON.stringify({label:'cross-stage-reuse',scanWorking:scanMetrics.working_lanes,verifyWorking:verifyMetrics.working_lanes,restartedLane1:pidCount('secondary')}));
}

async function directMaintainReuse() {
  const base = path.join(dir, 'direct-maintain-reuse');
  fs.mkdirSync(base);
  const cfg = path.join(base, 'settings.json');
  const source = path.join(base, 'sources.txt');
  const subscription = path.join(base, 'online.yaml');
  const address = 'http://127.0.0.1:' + controller.address().port;
  fs.writeFileSync(source, 'fixture ' + address + '/source-20\n');
  fs.writeFileSync(subscription, 'proxies: []\n');
  const [port, mixed_port] = await ports();
  fs.writeFileSync(cfg, JSON.stringify({schema_version: 2,
    paths:{coretest:path.join(base,'core'),data:base,output:path.join(base,'output')},
    clash:{exe:fixture,controller:address,subscription},
    scan:{exit_concurrency:8,retry_exit:false},
    verify:{concurrency:8,retry_transport:false},
    temp_core:{port,mixed_port},
    network:{proxy:'',fetch_proxy_first:false,control_target:'127.0.0.1:1',control_min_ms:0},
  }));
  const env = {...process.env,CNODES_ROOT:base,CNODES_FIXTURE_DIR:base,CNODES_MEASURE:'0',CNODES_FIXTURE_DELAY:'50'};
  writes = [];
  const rc = await run(newExe, ['--config', cfg, 'maintain', '--preview', '--sources', source, '--run', 'case'], env, path.join(base, 'maintain.log'));
  assert.equal(rc, 1, base);
  assert.deepEqual(writes, [false, true]);
  assert.equal(tun, true);
  checkClosed(events(base, 'primary'));
  assert.equal(secondaryEvents(base).length, 0);
  const folder = path.join(base, 'runs', 'case');
  const scanMetrics = JSON.parse(fs.readFileSync(path.join(folder, 'scan-metrics.json'), 'utf8'));
  const verifyMetrics = JSON.parse(fs.readFileSync(path.join(folder, 'verify-metrics.json'), 'utf8'));
  assert.equal(scanMetrics.routing_mode, 'direct');
  assert.equal(verifyMetrics.routing_mode, 'direct');
  assert.equal(scanMetrics.switches, 0);
  assert.equal(verifyMetrics.switches, 0);
  assert.equal(verifyMetrics.cores, 1);
  const logText = fs.readFileSync(path.join(folder, 'logs', 'maintain.log'), 'utf8');
  assert(logText.includes('复用扫描临时内核（直连路由'), 'expected verify to reuse direct primary core');
  const pidCount = events(base, 'primary').filter(r => r[0] === 'pid').length;
  assert.equal(pidCount, 1);
  console.log(JSON.stringify({label:'direct-maintain-reuse',primaryPids:pidCount,scanMode:scanMetrics.routing_mode,verifyMode:verifyMetrics.routing_mode}));
}

async function directAutoFallback() {
  // 1) auto 模式下内核拒绝 IN-USER 规则时自动回退 global 并成功完成
  await exercise('direct-auto-fallback', newExe, 'scan', {
    routingMode: 'auto',
    expectRouting: 'global',
    wait: 50,
    env: { CNODES_REJECT_IN_USER: '1', CNODES_FIXTURE_DELAY: '60' },
  });
  // 2) direct 强制模式下拒绝 IN-USER 规则时直接失败且恢复 TUN
  const runDir = path.join(dir, 'direct-forced-reject');
  fs.mkdirSync(runDir);
  const cfgFile = path.join(runDir, 'settings.json');
  const work = path.join(runDir, 'coretest');
  fs.mkdirSync(work);
  fs.writeFileSync(path.join(runDir, 'pool.json'), JSON.stringify(nodes));
  const [port, mixed_port] = await ports();
  fs.writeFileSync(cfgFile, JSON.stringify({schema_version: 2,
    paths:{coretest:work, data:runDir},
    clash:{exe:fixture,controller:'http://127.0.0.1:'+controller.address().port},
    temp_core:{port,mixed_port,routing_mode:'direct'},
    network:{control_target:'127.0.0.1:1',control_min_ms:0},
  }));
  const env = {...process.env,CNODES_ROOT:runDir,CNODES_FIXTURE_DIR:runDir,CNODES_MEASURE:'0',CNODES_REJECT_IN_USER:'1'};
  writes = [];
  const exit = await run(newExe, ['--config', cfgFile, 'scan', '--run', runDir, '--all', '--no-sub'], env, path.join(runDir, 'console.log'));
  assert.equal(exit, 1, runDir);
  assert.deepEqual(writes, [false, true]);
  assert.equal(tun, true);
  assert(!fs.existsSync(path.join(runDir, 'tun-recovery.json')));
  console.log(JSON.stringify({label:'direct-forced-reject',exit,restored:tun}));
}

async function checkSiteOverlap() {
  for (const diagnostics of [false, true]) {
    const width = diagnostics ? 4 : 3;
    await exercise('site-overlap-' + width, newExe, 'verify', {
      count: 1, routingMode: 'direct', expectRouting: 'direct', diagnostics, overlapProbe: true,
      env: {CNODES_FIXTURE_SITES: String(width), CNODES_FIXTURE_DELAY: '0'},
    });
  }
}

async function directScenarios() {
  await checkSiteOverlap();
  tun=false;
  try {
    for (const stage of ['scan','verify']) {
      await exercise('auto-already-off-'+stage,newExe,stage,{alreadyOff:true,routingMode:'direct',expectRouting:'direct',env:{CNODES_FIXTURE_DELAY:'60'}});
    }
  } finally { tun=true; }
  await directMaintainReuse();
  await directAutoFallback();
  await exercise('direct-scan',newExe,'scan',{routingMode:'direct',expectRouting:'direct',count:24,exitConcurrency:12,env:{CNODES_FIXTURE_DELAY:'60'}});
  await exercise('direct-exit-retry',newExe,'scan',{routingMode:'direct',expectRouting:'direct',count:8,exitConcurrency:4,retryExit:true,env:{CNODES_FIXTURE_DELAY:'50'}});
  await exercise('direct-verify',newExe,'verify',{routingMode:'direct',expectRouting:'direct',count:24,verifyConcurrency:12,retry:true,checkDeferred:true,env:{CNODES_FIXTURE_DELAY:'60'}});
  await exercise('direct-ctrlc',newExe,'verify',{routingMode:'direct',interrupt:true,env:{CNODES_FIXTURE_DELAY:'3000'}});
  await exercise('direct-overlap',newExe,'scan',{routingMode:'direct',expectRouting:'direct',count:80,exitConcurrency:8,overlap:true,env:{CNODES_SLOW_FIRST:'1',CNODES_FIXTURE_DELAY:'75'}});
}

function parseFlagValue(flag) {
  const idx = process.argv.indexOf(flag);
  if (idx !== -1) return process.argv[idx + 1] ?? '';
  const prefix = flag + '=';
  const hit = process.argv.find(arg => arg.startsWith(prefix));
  return hit ? hit.slice(prefix.length) : null;
}

async function runApplyAndCrash() {
  for (const scenario of ['commit','partial-503','malformed','dead','all-dead','ignored-patch','tun-mismatch','no-prune-mismatch','prune-mismatch','rollback-fail']) await applyFlow(scenario);
  for (const crash of ['test','serve']) await exercise('crash-'+crash,newExe,'verify',{crash,wait:50,routingMode:'global'});
  await nestedJob();
  await crossStageReuse();
}

async function runPoolFaults() {
  for (const primaryFault of ['switch','delay']) await exercise('primary-'+primaryFault,newExe,'scan',{primaryFault,routingMode:'global',env:{CNODES_PRIMARY_FAULT:primaryFault}});
  await exercise('pool-default-wait-fault',newExe,'verify',{width:10,count:46,routingMode:'global',env:{CNODES_FIXTURE_DELAY:'80',CNODES_FAIL_LANES:'1'}});
  for (const [width,fail] of [[10,'1'],[10,'5'],[10,'9'],[10,'1,5,9'],[12,'']]) {
    await exercise('pool-'+width+'-'+(fail||'healthy'),newExe,'verify',{width,count:width===12?56:46,wait:100,routingMode:'global',
      env:{CNODES_FIXTURE_DELAY:'80',CNODES_FAIL_LANES:fail}});
  }
  await exercise('scan-overlap',newExe,'scan',{width:10,count:46,wait:100,overlap:true,routingMode:'global',env:{CNODES_SLOW_FIRST:'1',CNODES_FIXTURE_DELAY:'100',CNODES_FAIL_LANES:'1'}});
  await exercise('dual-fallback',newExe,'scan',{width:12,count:400,wait:50,overlap:true,dual:true,routingMode:'global',env:{CNODES_SLOW_FIRST:'1',CNODES_FIXTURE_DELAY:'30',CNODES_FAIL_HS:'1'}});
  await exercise('timeout-burst',newExe,'verify',{count:2,burst:true,routingMode:'global',env:{CNODES_TIMEOUT_BURST:'1'}});
}

async function runCoreSmoke() {
  await exercise('six-verify',newExe,'verify',{large:true,retry:true,wait:80,routingMode:'global',env:{CNODES_FIXTURE_DELAY:'80'}});
  await exercise('six-scan',newExe,'scan',{large:true,wait:80,routingMode:'global',env:{CNODES_FIXTURE_DELAY:'80'}});
  await exercise('verify-B',newExe,'verify',{diagnostics:true,wait:50,routingMode:'global',env:{CNODES_FIXTURE_DELAY:'80'}});
  await exercise('verify-fail',newExe,'verify',{wait:50,routingMode:'global',env:{CNODES_FAIL_SECONDARY:'1',CNODES_FIXTURE_DELAY:'80'}});
  await exercise('verify-switch',newExe,'verify',{wait:50,routingMode:'global',env:{CNODES_FAIL_SWITCH:'1',CNODES_FIXTURE_DELAY:'80'}});
  await exercise('scan-B',newExe,'scan',{wait:50,routingMode:'global',env:{CNODES_FIXTURE_DELAY:'80'}});
  await exercise('fallback-B',newExe,'scan',{wait:50,routingMode:'global',env:{CNODES_FAIL_SECONDARY:'1',CNODES_FIXTURE_DELAY:'80'}});
  await exercise('switch-fallback-B',newExe,'scan',{wait:50,routingMode:'global',env:{CNODES_FAIL_SWITCH:'1',CNODES_FIXTURE_DELAY:'80'}});
}

const SMOKE_SHARDS = {
  transactions: async () => {
    await runApplyAndCrash();
    await interruptDaemonFetch();
    await recovery();
    await exercise('verify-ctrlc',newExe,'verify',{interrupt:true,routingMode:'global',env:{CNODES_FIXTURE_DELAY:'3000'}});
    await exercise('ctrlc-B',newExe,'scan',{interrupt:true,routingMode:'global',env:{CNODES_FIXTURE_DELAY:'3000'}});
  },
  pool: async () => {
    await runPoolFaults();
    for (const [label,threshold] of [['handshake-ctrlc',1],['refine-ctrlc',samples+1]]) {
      await exercise(label,newExe,'scan',{interrupt:true,routingMode:'global',delayStop:threshold,env:{CNODES_INTERRUPT_DELAY:String(threshold)}});
    }
  },
  'direct-core': async () => {
    await directScenarios();
    await runCoreSmoke();
  },
};

(async () => {
  let passed=false;
  await listen(controller);
  try {
    if (process.argv.includes('--site-overlap')) { await checkSiteOverlap(); passed=true; return; }
    if (process.argv.includes('--direct')) { await directScenarios(); passed=true; return; }
    const smokeShard = parseFlagValue('--smoke-shard');
    if (smokeShard !== null) {
      assert(Object.prototype.hasOwnProperty.call(SMOKE_SHARDS, smokeShard), `Unknown --smoke-shard: ${smokeShard} (expected ${Object.keys(SMOKE_SHARDS).join(', ')})`);
      await SMOKE_SHARDS[smokeShard]();
      passed=true;
      return;
    }
    if (process.argv.includes('--smoke')) {
      for (const name of Object.keys(SMOKE_SHARDS)) await SMOKE_SHARDS[name]();
      passed=true;
      return;
    }
    if (process.argv.includes('--faults')) {
      await runApplyAndCrash();
      await directScenarios();
      if (process.argv.includes('--transactions')) { passed=true; return; }
      await runPoolFaults();
      passed=true;
      return;
    }
    assert(oldExe && fs.existsSync(oldExe),'Set CNODES_BASELINE to the previous cnodes.exe');
    if (process.argv.includes('--scan-schedule')) {
      const options = {
        routingMode:'direct', expectRouting:'direct', count:80, exitConcurrency:8, overlap:true,
        env:{CNODES_SLOW_FIRST:'1', CNODES_FIXTURE_DELAY:'75'},
      };
      for (const [i, side] of [...'ABABBABAAB'].entries()) {
        const label = i < 2 ? 'warm-' + side : 'schedule-' + side + (i - 2);
        await exercise(label, side === 'A' ? oldExe : newExe, 'scan', options);
      }
      passed = true;
      return;
    }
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

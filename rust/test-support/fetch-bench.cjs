// Local HTTP only. Replay a slow, small source at the tail of the manifest.
const assert = require('node:assert/strict');
const { execFile } = require('node:child_process');
const { promisify } = require('node:util');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const os = require('node:os');

async function main() {
  const baseline = process.env.CNODES_BASELINE;
  assert(baseline, 'Set CNODES_BASELINE to the frozen previous executable');
  const candidate = path.resolve(__dirname, '../target', process.env.CNODES_PROFILE || 'candidate/release', 'cnodes.exe');
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'cnodes-fetch-bench-'));
  const inputs = Array.from({length:16}, (_, i) => ({
    name: 'source' + i, ms: i === 15 ? 360 : 50,
    body: 'x'.repeat(i === 15 ? 100 : 2000)
  }));
  const server = http.createServer((req, res) => {
    const item = inputs[Number(req.url.slice(1))];
    setTimeout(() => res.end(item.body), item.ms);
  });
  try {
    await new Promise((resolve, reject) => server.once('error', reject).listen(0, '127.0.0.1', resolve));
    const sources = path.join(root, 'sources.txt');
    const config = path.join(root, 'settings.json');
    fs.writeFileSync(config, JSON.stringify({network:{proxy:''}, fetch:{workers:4}}));
    fs.writeFileSync(sources, inputs.map(({name}, i) =>
      name + ' http://127.0.0.1:' + server.address().port + '/' + i).join('\n'));
    const samples = {A:[], B:[]};
    for (const [index, side] of [...'ABABBABAAB'].entries()) {
      const trial = path.join(root, 'run-' + index);
      const prior = path.join(trial, 'data/runs/prior');
      fs.mkdirSync(prior, {recursive:true});
      fs.writeFileSync(path.join(prior, 'sources.index.json'), JSON.stringify(inputs.map(
        ({name, body, ms}) => ({file:name, written_bytes:body.length, elapsed_ms:ms*10, error:null})
      )));
      const started = performance.now();
      await promisify(execFile)(side === 'A' ? baseline : candidate,
        ['--config',config,'fetch','--run','current','--sources',sources],
        {env:{...process.env,CNODES_ROOT:trial},windowsHide:true});
      const ms = performance.now() - started;
      const current = path.join(trial, 'data/runs/current');
      const rows = JSON.parse(fs.readFileSync(path.join(current, 'sources.index.json')));
      assert.equal(rows.length, inputs.length);
      rows.forEach(({input_index, file, error}, i) => {
        assert.equal(input_index, i+1);
        assert.equal(error, null);
        assert.equal(file, inputs[i].name);
        assert.equal(fs.readFileSync(path.join(current, 'sources', file),'utf8'),inputs[i].body);
      });
      if (index >= 2) samples[side].push(Math.round(ms));
    }
    const medians = {};
    for (const side of ['A','B']) {
      const sorted = [...samples[side]].sort((a,b) => a-b);
      medians[side] = (sorted[1] + sorted[2])/2;
    }
    console.log(JSON.stringify({samples, medians, checkedSources:inputs.length*10}));
  } finally {
    server.closeAllConnections();
    server.close();
    fs.rmSync(root, {recursive:true,force:true});
  }
}
main().catch(err => {console.error(err);process.exitCode=1;});

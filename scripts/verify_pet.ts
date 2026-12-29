// Driven by verify_desktop.py under an isolated HOME and cwd.
import assert from 'node:assert/strict';

const [, , src, binary] = Bun.argv;
const { BaijiAdapter } = await import(src + '/agents/baiji/adapter.ts');
const { PermissionBroker } = await import(src + '/permissions.ts');
const { AgentRegistry } = await import(src + '/agents/registry.ts');
const { TaskRouter } = await import(src + '/router.ts');
const { TaskQueue } = await import(src + '/queue.ts');
const { SessionStore } = await import(src + '/store.ts');
const store = SessionStore.open(':memory:');
const broker = new PermissionBroker();
const { spawnLineServer } = await import(src + '/agents/line-rpc/client.ts');
let resident: ReturnType<typeof spawnLineServer>;
const adapter = new BaijiAdapter({ broker, binary, transportFactory: (path: string) => {
  resident = spawnLineServer([path, 'serve']);
  return resident;
} });
const router = new TaskRouter(new AgentRegistry([adapter]), 'baiji');
const queue = new TaskQueue({ router, store, broker, notify: () => {} });

async function until(label: string, read: () => unknown) {
  for (let i = 0; i < 600; i++) {
    const value = read();
    if (value) return value;
    await Bun.sleep(15);
  }
  throw Error('timeout: ' + label + ' ' + JSON.stringify(queue.snapshot()));
}
const submit = (prompt: string, sessionId?: string, baiji?: object) =>
  queue.run({ agent: 'baiji', prompt, sessionId, baiji });
const ended = (run: any) => until('terminal', () => queue.list().find((r: any) =>
  r.runId === run.runId && ['cancelled', 'error', 'done'].includes(r.status)));
const approval = (run: any, tool: string) => until(tool, () => broker.list().find((c: any) =>
  c.runId === run.runId && c.tool === tool));
const ref = (run: any) => store.getAgentSessionRef(run.sessionId);
const state = (run: any) => adapter.state(ref(run), process.cwd());

try {
  const status = await adapter.probe();
  assert.equal(status.baijiDesktop, true);
  assert.deepEqual(status.baijiModels, ['fixture-1', 'fixture-2']);
  const paused = await submit('pause');
  const card = await approval(paused, 'write');
  assert.match(card.summary, /新建 · 14 字节 · .*pause.txt/);
  assert(!JSON.stringify(card).includes('synthetic-only'));
  assert(queue.snapshot().baiji[paused.runId].summary.includes('执行中'));
  const other = await submit('other', undefined, { model: 'fixture-2' });
  assert.equal((await ended(other)).summary, 'served-by-fixture-2');
  assert.notEqual(ref(paused), ref(other));
  assert.equal(await queue.pause(paused.runId), true);
  assert.match((await ended(paused)).summary, /已暂停/);
  assert.equal(broker.respond(paused.runId, card.requestId, 'allow'), false);
  await adapter.close();
  assert.equal((await state(paused)).canResume, true);
  const resumed = await submit('never replay this', paused.sessionId, { action: 'resume' });
  assert.equal((await ended(resumed)).summary, 'served-by-fixture-1');
  assert.equal((await state(resumed)).canResume, false);

  const write = await submit('write', other.sessionId);
  const file = await approval(write, 'write');
  assert(broker.respond(write.runId, file.requestId, 'allow'));
  const command = await approval(write, 'bash');
  assert.match(command.reason, /grep -q synthetic write.txt/);
  assert(broker.respond(write.runId, command.requestId, 'allow'));
  assert.match((await ended(write)).summary, /验证通过 1\/1/);
  assert.match((await state(write)).summary, /验证通过 1\/1/);

  const verify = await submit('check', other.sessionId, { action: 'verify' });
  await approval(verify, 'bash');
  assert(await queue.pause(verify.runId));
  await ended(verify);
  assert.equal((await state(verify)).restartChecks, true);
  const repeat = await submit('recheck', other.sessionId, { action: 'verify' });
  const retry = await approval(repeat, 'bash');
  assert(broker.respond(repeat.runId, retry.requestId, 'deny'));
  const denied = await ended(repeat);
  assert.equal(denied.status, 'error');
  assert.match(denied.summary, /验证受阻/);

  const lost = await submit('disconnect');
  await approval(lost, 'write');
  resident.kill();
  assert.equal((await ended(lost)).status, 'error');
  assert.equal(broker.list().length, 0);
  assert.equal((await state(lost)).canResume, true);
  const recovered = await submit('recover', lost.sessionId, { action: 'resume' });
  assert.equal((await ended(recovered)).summary, 'served-by-fixture-1');
} finally {
  await adapter.close();
  store.close();
}

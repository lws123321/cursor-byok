import assert from 'node:assert/strict';
import test from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { countBatchOutcomes, failedBatchTargets, ModelTestScheduler } from './modelTestScheduler.ts';

const targets = Array.from({ length: 7 }, (_, i) => ({ model_hash: String(i) }));
const expectedResults = (...outcomes) => new Map(outcomes.map((outcome, i) => [targets[i].model_hash, outcome]));

function harness() {
  const requests = [];
  const scheduler = new ModelTestScheduler();
  const run = (model, signal) => {
    const { promise, resolve } = Promise.withResolvers();
    requests.push({ model, signal, resolve });
    signal.addEventListener('abort', () => resolve('cancelled'), { once: true });
    return promise;
  };
  return { scheduler, requests, run };
}

test('only three requests start; each settlement admits one queued target', async () => {
  const { scheduler, requests, run } = harness();
  const batch = scheduler.runBatch(targets, run);
  assert.equal(requests.length, 3);
  requests[1].resolve('failure');
  await setImmediate();
  assert.equal(requests.length, 4);
  requests[0].resolve('success');
  requests[2].resolve('success');
  requests[3].resolve('success');
  await setImmediate();
  assert.deepEqual(requests.map(r => r.model), targets);
  requests.slice(4).forEach(r => r.resolve('success'));
  assert.deepEqual(await batch, expectedResults('success', 'failure', ...Array(5).fill('success')));
});

test('cancel all aborts in-flight requests and does not start queued requests', async () => {
  const { scheduler, requests, run } = harness();
  const batch = scheduler.runBatch(targets, run);
  requests[0].resolve('success');
  await setImmediate();
  scheduler.cancelBatch();
  scheduler.cancelBatch();
  assert.deepEqual(requests.map(r => r.signal.aborted), [false, true, true, true]);
  assert.deepEqual(await batch, expectedResults('success', ...Array(6).fill('cancelled')));
  assert.equal(requests.length, 4);
  assert.deepEqual(await scheduler.runBatch(targets.slice(0, 1), async () => 'success'), expectedResults('success'));
});

test('duplicate hashes cannot overwrite an active request’s cancellation handle', async () => {
  const { scheduler, requests, run } = harness();
  const batch = scheduler.runBatch([targets[0], targets[0], targets[1]], run);
  scheduler.cancelBatch();
  assert.deepEqual(requests.map(r => r.model), targets.slice(0, 2));
  assert.ok(requests.every(r => r.signal.aborted));
  assert.deepEqual(await batch, expectedResults('cancelled', 'cancelled'));
});

test('retry selects only failures from the prior batch that still exist and still fail', async () => {
  const scheduler = new ModelTestScheduler();
  const outcomes = ['failure', 'success', 'cancelled', 'failure', 'failure', 'failure'];
  // Duplicate before a different target: positional alignment with the input would be wrong.
  const batch = await scheduler.runBatch([targets[0], ...targets.slice(0, 6)], async m => outcomes[Number(m.model_hash)]);
  assert.deepEqual(batch, expectedResults(...outcomes));
  assert.deepEqual(countBatchOutcomes(batch), { success: 1, failure: 4, cancelled: 1 });
  const latest = new Map(batch);
  for (const [index, outcome] of [[0, 'success'], [1, 'failure'], [2, 'failure'], [4, 'cancelled'], [5, 'failure'], [6, 'failure']]) {
    latest.set(targets[index].model_hash, await scheduler.runManual(targets[index], async () => outcome));
  }
  const updated = { ...targets[5], display_name: 'current name' };
  const available = [updated, targets[2], targets[1], targets[0], targets[4], targets[6]]; // 3 was deleted
  const retry = failedBatchTargets(batch, available, hash => latest.get(hash) === 'failure');
  assert.deepEqual(retry, [updated]);
});

test('each retry replaces the previous batch, including failures settled before cancellation', async () => {
  const { scheduler, requests, run } = harness();
  const available = [targets[6], ...targets, targets[3]];
  const original = await scheduler.runBatch(targets.slice(1, 6), async () => 'failure');
  const select = results => failedBatchTargets(results, available, () => true);
  const retry = scheduler.runBatch(select(original), run);
  assert.deepEqual(requests.map(r => r.model), targets.slice(1, 4));
  requests[0].resolve('success');
  requests[1].resolve('failure');
  await setImmediate();
  scheduler.cancelBatch();
  const remaining = select(await retry);
  assert.deepEqual(remaining, [targets[2]]);
  assert.deepEqual(select(await scheduler.runBatch(remaining, async () => 'success')), []);
  assert.equal(scheduler.runBatch([], run), undefined);
});

test('double starts and manual tests cannot take over batch work or cancel an unrelated request', async () => {
  const { scheduler, requests, run } = harness();
  const manual = scheduler.runManual(targets[0], run);
  assert.equal(scheduler.runBatch(targets, run), undefined);
  assert.equal(scheduler.runManual(targets[0], run), undefined);
  scheduler.cancelBatch();
  assert.equal(requests[0].signal.aborted, false);
  requests[0].resolve('success');
  await manual;
  const batch = scheduler.runBatch(targets, run);
  assert.equal(scheduler.runBatch(targets, run), undefined);
  assert.equal(scheduler.runManual(targets[6], run), undefined);
  scheduler.cancelModel(targets[1].model_hash);
  await setImmediate();
  assert.equal(requests.length, 5);
  assert.equal(requests[1].signal.aborted, false);
  scheduler.cancelBatch();
  assert.equal(scheduler.runManual(targets[6], run), undefined);
  await batch;
  assert.equal(requests.length, 5);
});

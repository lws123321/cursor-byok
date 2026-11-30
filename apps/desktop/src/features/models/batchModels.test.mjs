import assert from 'node:assert/strict';
import test from 'node:test';
import { reconcileDiscoveredModels, selectedModelInputs } from './batchModels.ts';

const input = {
  type: 'openai', model_id: 'manual', display_name: 'My model', sort_order: 4,
  base_url: 'https://example.test', custom_headers: { Example: 'shared' },
  context_window_tokens: 1000000, max_completion_tokens: 65536, anthropic_max_tokens: null,
};
const presetModels = [
  { model_id: 'a', context_window_tokens: 1000000, max_output_tokens: 65536 },
  { model_id: 'b', context_window_tokens: 200000, max_output_tokens: 32768 },
  { model_id: 'c', context_window_tokens: 200000, max_output_tokens: null },
];

test('manual creation retains the exact input regardless of preset or batch overrides', () => {
  assert.equal(selectedModelInputs(input, null, presetModels, { context_window_tokens: 1 })[0], input);
});

test('batch models keep shared settings and get their own limits, names and consecutive order', () => {
  assert.deepEqual(selectedModelInputs(input, ['b', 'a', 'unknown', 'c'], presetModels, {}), [
    { ...input, model_id: 'b', display_name: 'b', sort_order: 4, context_window_tokens: 200000, max_completion_tokens: 32768 },
    { ...input, model_id: 'a', display_name: 'a', sort_order: 5 },
    { ...input, model_id: 'unknown', display_name: 'unknown', sort_order: 6, context_window_tokens: null, max_completion_tokens: null },
    { ...input, model_id: 'c', display_name: 'c', sort_order: 7, context_window_tokens: 200000, max_completion_tokens: null },
  ]);
  assert.equal(input.model_id, 'manual');
});

test('a context override equal to the manual preset still overrides every model independently of output', () => {
  const models = selectedModelInputs(input, ['b', 'unknown'], presetModels, { context_window_tokens: 1000000, max_completion_tokens: null });
  assert.deepEqual(models.map(m => [m.context_window_tokens, m.max_completion_tokens]), [[1000000, 32768], [1000000, null]]);
});

test('an OpenAI output override applies even when context is left blank', () => {
  const [model] = selectedModelInputs(input, ['b'], presetModels, { max_completion_tokens: 65536 });
  assert.deepEqual([model.context_window_tokens, model.max_completion_tokens, model.anthropic_max_tokens], [200000, 65536, null]);
});

test('Anthropic uses its own output field and honors an explicit output override', () => {
  const anthropic = { ...input, type: 'anthropic', anthropic_max_tokens: 65536 };
  const make = (overrides) => selectedModelInputs(anthropic, ['b', 'unknown'], presetModels, overrides)
    .map(m => [m.context_window_tokens, m.anthropic_max_tokens, m.max_completion_tokens]);
  assert.deepEqual(make({}), [[200000, 32768, null], [null, null, null]]);
  assert.deepEqual(make({ anthropic_max_tokens: 65536 }), [[200000, 65536, null], [null, 65536, null]]);
});

test('a model ID with no matching provider preset does not inherit the manual limits', () => {
  const [model] = selectedModelInputs(input, ['a'], [], {});
  assert.deepEqual([model.context_window_tokens, model.max_completion_tokens], [null, null]);
});

const draft = { ...input, base_url: 'https://example.test/v2/', openai_endpoint: '/v1/responses', api_key: 'one' };
const existing = { ...draft, base_url: 'https://example.test/v2/responses', use_full_url: true, model_id: 'a', display_name: 'renamed' };

test('reconciliation counts unique upstream IDs, not exact save duplicates or local aliases', () => {
  assert.deepEqual(reconcileDiscoveredModels(draft, [existing, { ...existing, display_name: 'another alias' }, { ...existing, model_id: 'old' }], [' b ', 'a', 'b', ' ', 'B']), {
    available: ['b', 'B'], configured: ['a'], missing: ['old'],
  });
});

test('the same host, model ID or full URL alone does not identify a connection', () => {
  const others = [
    { ...existing, api_key: 'two' }, { ...existing, type: 'anthropic' },
    { ...existing, openai_endpoint: '/v1/chat/completions' },
    { ...existing, base_url: 'https://example.test/other/v2/responses' },
    { ...existing, base_url: 'https://example.test/v2/responses?tenant=b' },
  ];
  assert.deepEqual(reconcileDiscoveredModels(draft, others, ['a']), { available: ['a'], configured: [], missing: [] });
});

test('an empty successful result reports only missing IDs from this connection', () => {
  assert.deepEqual(reconcileDiscoveredModels(draft, [existing, { ...existing, model_id: 'other', api_key: 'two' }], []), {
    available: [], configured: [], missing: ['a'],
  });
});

test('enabled headers scope discovery by credentials regardless of key order or header name casing', () => {
  const connection = { ...draft, custom_headers_enabled: true, custom_headers: { Tenant: 'A', Token: 'first' } };
  const local = { ...existing, custom_headers_enabled: true, custom_headers: { token: 'first', tenant: 'A' } };
  assert.deepEqual(reconcileDiscoveredModels(connection, [local, { ...local, model_id: 'other', custom_headers: { token: 'second', tenant: 'A' } }], ['a', 'other']), {
    available: ['other'], configured: ['a'], missing: [],
  });
  assert.deepEqual(reconcileDiscoveredModels(draft, [{ ...existing, custom_headers: { token: 'unused' } }], ['a']).configured, ['a']);
});

test('an empty selection never creates the manual fallback', () => {
  assert.deepEqual(selectedModelInputs(input, [], presetModels, {}), []);
});

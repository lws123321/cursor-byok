import type { ModelInput } from "../../shared/api";
import type { ModelPresetEntry } from "../../shared/utils/modelPresets";

export type BatchTokenOverrides = Partial<Pick<ModelInput, "context_window_tokens" | "max_completion_tokens" | "anthropic_max_tokens">>;

// Preview only: SQLite remains authoritative for conflicts and concurrent inserts.
function requestUrl(model: ModelInput) {
  const base = model.base_url.trim();
  if (model.use_full_url) return base;
  try {
    const url = new URL(base);
    const path = url.pathname.replace(/\/+$/, "");
    const endpoint = model.type === "anthropic" ? "/v1/messages" : model.openai_endpoint || "/v1/responses";
    url.pathname = path + (/\/v\d+$/.test(path) ? endpoint.replace(/^\/v1/, "") : endpoint);
    return url.href;
  } catch { return null; }
}

export type DiscoveryGroups = { available: string[]; configured: string[]; missing: string[] };

function effectiveHeaders(model: ModelInput) {
  return Object.entries(model.custom_headers_enabled ? model.custom_headers : {})
    .map(([name, value]) => [name.toLowerCase(), value] as const)
    .sort(([left], [right]) => left.localeCompare(right));
}

// Discovery compares upstream IDs within a connection. Save conflicts use the
// backend model hash, which includes the display name but not custom headers.
export function reconcileDiscoveredModels(draft: ModelInput, models: ModelInput[], discovered: string[]): DiscoveryGroups {
  const url = requestUrl(draft);
  const headers = effectiveHeaders(draft);
  const localIds = new Set<string>();
  for (const model of models) {
    if (url === null || model.type !== draft.type || model.api_key !== draft.api_key.trim()
      || (model.type === "openai" && model.openai_endpoint !== draft.openai_endpoint) || requestUrl(model) !== url) continue;
    const localHeaders = effectiveHeaders(model);
    if (headers.length === localHeaders.length && headers.every(([key, value], i) => localHeaders[i][0] === key && localHeaders[i][1] === value)) {
      localIds.add(model.model_id);
    }
  }
  const upstreamIds = new Set(discovered.map((id) => id.trim()).filter(Boolean));
  return {
    available: [...upstreamIds].filter((id) => !localIds.has(id)),
    configured: [...upstreamIds].filter((id) => localIds.has(id)),
    missing: [...localIds].filter((id) => !upstreamIds.has(id)),
  };
}

export function selectedModelInputs(input: ModelInput, selected: string[] | null, presetModels: ModelPresetEntry[], overrides: BatchTokenOverrides = {}): ModelInput[] {
  if (selected === null) return [input];
  return selected.map((id, index) => {
    const preset = presetModels.find((model) => model.model_id === id);
    return {
      ...input,
      model_id: id,
      display_name: id,
      sort_order: input.sort_order + index,
      context_window_tokens: overrides.context_window_tokens ?? preset?.context_window_tokens ?? null,
      max_completion_tokens: input.type === "openai" ? overrides.max_completion_tokens ?? preset?.max_output_tokens ?? null : null,
      anthropic_max_tokens: input.type === "anthropic" ? overrides.anthropic_max_tokens ?? preset?.max_output_tokens ?? null : null,
    };
  });
}

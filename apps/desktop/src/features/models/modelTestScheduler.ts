type Target = { model_hash: string };
export type ModelTestOutcome = "success" | "failure" | "cancelled";
type Run<T extends Target> = (target: T, signal: AbortSignal) => Promise<ModelTestOutcome>;

export type BatchTestResults = ReadonlyMap<string, ModelTestOutcome>;

export function countBatchOutcomes(results: BatchTestResults) {
  const counts = { success: 0, failure: 0, cancelled: 0 };
  for (const outcome of results.values()) counts[outcome]++;
  return counts;
}

export function failedBatchTargets<T extends Target>(results: BatchTestResults, available: readonly T[], stillFailed: (hash: string) => boolean): T[] {
  const byHash = new Map(available.map(target => [target.model_hash, target]));
  const retries: T[] = [];
  for (const [hash, outcome] of results) {
    const target = byHash.get(hash);
    if (outcome === "failure" && target && stillFailed(hash)) retries.push(target);
  }
  return retries;
}

const batchConcurrency = 3;

export class ModelTestScheduler {
  private active = new Map<string, AbortController>();
  private batch: { cancelled: boolean } | null = null;

  get busy() {
    return this.batch !== null || this.active.size > 0;
  }

  cancelModel(hash: string) {
    this.active.get(hash)?.abort();
  }

  cancelBatch() {
    if (!this.batch) return;
    this.cancelAll();
  }

  cancelAll() {
    if (this.batch) this.batch.cancelled = true;
    for (const controller of this.active.values()) controller.abort();
  }

  runManual<T extends Target>(target: T, run: Run<T>) {
    if (this.batch || this.active.has(target.model_hash)) return;
    return this.start(target, run);
  }

  runBatch<T extends Target>(targets: readonly T[], run: Run<T>) {
    if (this.busy || !targets.length) return;
    const batch = this.batch = { cancelled: false };
    const queue = [...new Map(targets.map(target => [target.model_hash, target])).values()];
    const results = new Map<string, ModelTestOutcome>(queue.map(target => [target.model_hash, "cancelled"]));
    let next = 0;
    const worker = async () => {
      while (!batch.cancelled && next < queue.length) {
        const target = queue[next++];
        results.set(target.model_hash, await this.start(target, run));
      }
    };
    return Promise.all(Array.from({ length: Math.min(batchConcurrency, queue.length) }, worker))
      .then(() => results)
      .finally(() => { this.batch = null; });
  }

  private async start<T extends Target>(target: T, run: Run<T>): Promise<ModelTestOutcome> {
    const controller = new AbortController();
    this.active.set(target.model_hash, controller);
    try {
      return await run(target, controller.signal);
    } catch {
      return controller.signal.aborted ? "cancelled" : "failure";
    } finally {
      this.active.delete(target.model_hash);
    }
  }
}

import { invoke, isTauri } from "@tauri-apps/api/core";
export type RunKey =
  | { kind: "global"; run_id: string }
  | {
      kind: "legacy";
      origin: string;
      producer: string;
      generation: string;
      run_id: string;
    };
export type Row = {
  run: RunKey;
  count: string;
  errors: string;
  cancelled: string;
  duration_count: string;
  min_ns: string | null;
  max_ns: string | null;
  sum_ns: string | null;
  mean_ns: { numerator: string; denominator: string } | null;
};
export type Coverage = {
  canonical_authority: string;
  scope: string[];
  snapshot: Record<string, string>;
  observed_gaps: string[];
  complete: boolean;
  truncated: boolean;
  projection: unknown;
  canonical_frontier: unknown;
};
export type Request = {
  version: number;
  query_id: string;
  authority: string;
  scope: string[];
  snapshot: Record<string, string>;
  filter: { run: RunKey | null; start_ns: null; end_ns: null; resource: null };
  operation: { operation: "list_runs" | "run_summary" };
  budgets: {
    rows: number;
    output_bytes: number;
    scan_rows: number;
    timeout_ms: number;
  };
  cursor: string | null;
};
export type State = {
  phase: "idle" | "loading" | "ready" | "cancelled" | "unknown";
  generation: number;
  rows: Row[];
  coverages: Coverage[];
  next_cursor: string | null;
};
export type Effect =
  | { kind: "request"; generation: number; request: Request }
  | { kind: "cancel"; generation: number };
type Result = {
  state: State;
  transition?: { effect: Effect | null };
  error?: string;
};
type Exports = {
  memory: WebAssembly.Memory;
  input_ptr(len: number): number;
  transition(): void;
  output_ptr(): number;
  output_len(): number;
};
export class Reducer {
  private constructor(private readonly wasm: Exports) {}
  static async load(): Promise<Reducer> {
    const response = await fetch(
      `${import.meta.env.BASE_URL}fabric_app_wasm.wasm`,
    );
    if (!response.ok) throw new Error("Could not load application state");
    const { instance } = await WebAssembly.instantiate(
      await response.arrayBuffer(),
      {},
    );
    return new Reducer(instance.exports as unknown as Exports);
  }
  transition(command: object): Result {
    const bytes = new TextEncoder().encode(JSON.stringify(command));
    const pointer = this.wasm.input_ptr(bytes.length);
    if (!pointer) throw new Error("Command exceeds state limit");
    new Uint8Array(this.wasm.memory.buffer, pointer, bytes.length).set(bytes);
    this.wasm.transition();
    return JSON.parse(
      new TextDecoder().decode(
        new Uint8Array(
          this.wasm.memory.buffer,
          this.wasm.output_ptr(),
          this.wasm.output_len(),
        ),
      ),
    ) as Result;
  }
}
let nativePending = false;
export async function query(
  request: Request,
  signal: AbortSignal,
): Promise<string> {
  const wire = JSON.stringify({
    ...request,
    query_id: `ui-${crypto.randomUUID().replaceAll("-", "")}`,
  });
  if (import.meta.env.MODE === "desktop") {
    if (!isTauri()) throw new Error("Desktop transport unavailable");
    if (signal.aborted) throw new DOMException("Aborted", "AbortError");
    if (nativePending)
      throw new Error(
        "The previous desktop query is still finishing. Try again shortly.",
      );
    nativePending = true;
    const native = invoke("query", { request: wire }).finally(() => {
      nativePending = false;
    });
    let onAbort: () => void = () => {};
    const abort = new Promise<never>((_, reject) => {
      onAbort = () => reject(new DOMException("Aborted", "AbortError"));
      if (signal.aborted) onAbort();
      else signal.addEventListener("abort", onAbort, { once: true });
    });
    let value: unknown;
    try {
      value = await Promise.race([native, abort]);
    } finally {
      signal.removeEventListener("abort", onAbort);
    }
    if (
      !Array.isArray(value) ||
      value.length > Math.min(262144, request.budgets.output_bytes) ||
      value.some((x) => !Number.isInteger(x) || x < 0 || x > 255)
    )
      throw new Error("Invalid or oversized response");
    return new TextDecoder("utf-8", { fatal: true }).decode(
      Uint8Array.from(value as number[]),
    );
  }
  const response = await fetch("/api/v1/query", {
    method: "POST",
    mode: "same-origin",
    credentials: "same-origin",
    redirect: "error",
    headers: { "Content-Type": "application/json" },
    body: wire,
    signal,
  });
  if (response.status === 401 || response.status === 403)
    throw new Error("Access denied or session expired");
  if (!response.ok)
    throw new Error("Query failed. Check the gateway and try again.");
  if (!response.body) throw new Error("Response body unavailable");
  const reader = response.body.getReader();
  const bytes = new Uint8Array(Math.min(262144, request.budgets.output_bytes));
  let size = 0;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      if (value.byteLength > bytes.length - size) {
        await reader.cancel();
        throw new Error("Response exceeds the configured limit");
      }
      bytes.set(value, size);
      size += value.byteLength;
    }
  } finally {
    reader.releaseLock();
  }
  return new TextDecoder("utf-8", { fatal: true }).decode(
    bytes.subarray(0, size),
  );
}
export function keyText(key: RunKey): string {
  return key.kind === "global"
    ? key.run_id
    : `Origin: ${JSON.stringify(key.origin)} · Producer: ${JSON.stringify(key.producer)} · Generation: ${JSON.stringify(key.generation)} · Run: ${JSON.stringify(key.run_id)}`;
}

export function keyIdentity(key: RunKey): string {
  return key.kind === "global"
    ? JSON.stringify([key.kind, key.run_id])
    : JSON.stringify([
        key.kind,
        key.origin,
        key.producer,
        key.generation,
        key.run_id,
      ]);
}

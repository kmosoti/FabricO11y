import { createSignal, For, Show } from "solid-js";
import { render } from "@solidjs/web";
import {
  Reducer,
  query,
  keyText,
  keyIdentity,
  type Coverage,
  type Effect,
  type Request,
  type Row,
  type State,
} from "./platform";
import "./style.css";

const empty: State = {
  phase: "idle",
  generation: 0,
  rows: [],
  coverages: [],
  next_cursor: null,
};
function App() {
  const [state, setState] = createSignal<State>(empty),
    [authority, setAuthority] = createSignal(""),
    [scope, setScope] = createSignal("");
  const [selected, setSelected] = createSignal("");
  const [message, setMessage] = createSignal(""),
    [detail, setDetail] = createSignal(false),
    [list, setList] = createSignal<Row[]>([]),
    [listCoverage, setListCoverage] = createSignal<Coverage[]>([]);
  let restoreSelection = false;
  let reducer: Reducer | undefined,
    active: { generation: number; controller: AbortController } | undefined,
    base: Request | undefined,
    retry: Request | undefined;
  Reducer.load()
    .then((r) => {
      reducer = r;
    })
    .catch(() => setMessage("Application state could not be loaded."));
  function dispatch(command: object) {
    if (!reducer) {
      setMessage("Application state is not ready.");
      return;
    }
    let result;
    try {
      result = reducer.transition(command);
    } catch {
      setMessage("Application state failed.");
      return;
    }
    setState(result.state);
    if (result.error) {
      setMessage(
        "Could not perform this action. Check the authority and source scope.",
      );
      return;
    }
    if (result.transition?.effect) effect(result.transition.effect);
  }
  function effect(e: Effect) {
    if (e.kind === "cancel") {
      if (active?.generation === e.generation) {
        active.controller.abort();
        active = undefined;
      }
      return;
    }
    retry = { ...e.request, cursor: null };
    const controller = new AbortController();
    active = { generation: e.generation, controller };
    const timer = window.setTimeout(() => controller.abort(), 15000);
    query(e.request, controller.signal)
      .then((bytes) => {
        if (active?.generation !== e.generation) return;
        const result = reducer!.transition({
          type: "response",
          generation: e.generation,
          bytes,
        });
        active = undefined;
        if (result.error) {
          dispatch({ type: "disconnected" });
          setMessage(
            "The response did not match the requested scope, snapshot, or limits.",
          );
          return;
        }
        setState(result.state);
        setMessage("");
        if (!detail()) {
          setList(result.state.rows);
          setListCoverage(result.state.coverages);
          if (restoreSelection) {
            restoreSelection = false;
            requestAnimationFrame(() =>
              (
                document.getElementById("selected-run") ??
                document.getElementById("results-heading")
              )?.focus(),
            );
          }
        }
      })
      .catch((error: unknown) => {
        if (active?.generation !== e.generation) return;
        active = undefined;
        dispatch({ type: "disconnected" });
        setMessage(
          error instanceof Error && error.name !== "AbortError"
            ? error.message
            : "The connection was interrupted. The query outcome is unknown.",
        );
      })
      .finally(() => window.clearTimeout(timer));
  }
  function focusResults() {
    requestAnimationFrame(() =>
      document.getElementById("results-heading")?.focus(),
    );
  }
  function start() {
    const a = authority().trim();
    const request: Request = {
      version: 1,
      query_id: "ui-draft",
      authority: a,
      scope: scope()
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean),
      snapshot: {},
      filter: { run: null, start_ns: null, end_ns: null, resource: null },
      operation: { operation: "list_runs" },
      budgets: {
        rows: 256,
        output_bytes: 262144,
        scan_rows: 10000,
        timeout_ms: 10000,
      },
      cursor: null,
    };
    base = request;
    setSelected("");
    setDetail(false);
    setList([]);
    setListCoverage([]);
    setMessage("");
    dispatch({ type: "start", request, expected_authority: a });
  }
  function select(row: Row) {
    if (!base || !listCoverage()[0]) return;
    base = { ...base, snapshot: listCoverage()[0].snapshot };
    const request: Request = {
      ...base,
      operation: { operation: "run_summary" },
      filter: { ...base.filter, run: row.run },
      cursor: null,
    };
    setSelected(keyIdentity(row.run));
    setDetail(true);
    setMessage("");
    dispatch({ type: "start", request, expected_authority: request.authority });
    focusResults();
  }
  function back() {
    if (!base) return;
    restoreSelection = true;
    setDetail(false);
    setMessage("");
    dispatch({
      type: "start",
      request: base,
      expected_authority: base.authority,
    });
    focusResults();
  }
  function cancel() {
    dispatch({ type: "cancel" });
    setMessage("Stopped waiting. Backend work may still continue.");
    focusResults();
  }
  function reconnect() {
    if (!retry) return;
    setMessage("");
    dispatch({
      type: "start",
      request: retry,
      expected_authority: retry.authority,
    });
    focusResults();
  }
  const status = () =>
    message() ||
    {
      idle: "",
      loading: "Loading…",
      ready: state().rows.length
        ? "Results ready"
        : "No runs returned for this scope and snapshot",
      cancelled: "Stopped waiting. Backend work may still continue.",
      unknown: "The connection was lost. The request outcome is unknown.",
    }[state().phase];
  const displayedCoverage = () =>
    detail() ? state().coverages : listCoverage();
  return (
    <>
      <header>
        <strong>Fabric</strong>
        <span class="slash">/</span> Investigation
      </header>
      <main>
        <div class="intro">
          <div>
            <h1>Evidence desk</h1>
          </div>
          <span class="chip">Read only</span>
        </div>
        <div class="desk">
          <section class="results">
            <h2>Find runs</h2>
            <form
              onSubmit={(e) => {
                e.preventDefault();
                start();
              }}
            >
              <label>
                Authority
                <input
                  required
                  value={authority()}
                  onInput={(e) => setAuthority(e.currentTarget.value)}
                />
              </label>
              <label>
                Sources (comma-separated)
                <input
                  required
                  value={scope()}
                  onInput={(e) => setScope(e.currentTarget.value)}
                />
              </label>
              <button type="submit" disabled={state().phase === "loading"}>
                Find runs
              </button>
            </form>
            <div class="section-title">
              <h2>Results</h2>
              <span>
                {list().length} {list().length === 1 ? "run" : "runs"}
              </span>
            </div>
            <ol class="ledger">
              <For each={list()}>
                {(row) => (
                  <li>
                    <button
                      class="row"
                      id={
                        selected() === keyIdentity(row.run)
                          ? "selected-run"
                          : undefined
                      }
                      aria-current={
                        detail() && selected() === keyIdentity(row.run)
                          ? "true"
                          : undefined
                      }
                      type="button"
                      data-run-key={keyIdentity(row.run)}
                      disabled={state().phase === "loading"}
                      onClick={() => select(row)}
                    >
                      <strong>{keyText(row.run)}</strong>
                      <span>
                        {row.count}{" "}
                        {row.count === "1" ? "observation" : "observations"} ·{" "}
                        {row.errors} {row.errors === "1" ? "error" : "errors"}
                      </span>
                      <span>Inspect summary →</span>
                    </button>
                  </li>
                )}
              </For>
            </ol>
            <Show when={!detail() && state().next_cursor}>
              <button
                type="button"
                disabled={state().phase !== "ready"}
                onClick={() => dispatch({ type: "next" })}
              >
                Next page
              </button>
            </Show>
            <p class="muted">
              Select a run to inspect its aggregate summary and reported
              coverage.
            </p>
          </section>
          <section class="summary">
            <div class="section-title">
              <h2 id="results-heading" tabindex="-1">
                {detail() ? "Run aggregate summary" : "Run summary"}
              </h2>
              <Show when={detail()}>
                <button
                  type="button"
                  disabled={state().phase === "loading"}
                  onClick={back}
                >
                  ← Back to runs
                </button>
              </Show>
            </div>
            <p role="status" aria-live="polite" class="status">
              {status()}
            </p>
            <Show when={state().phase === "loading"}>
              <button type="button" onClick={cancel}>
                Stop waiting
              </button>
            </Show>
            <Show
              when={
                state().phase === "cancelled" || state().phase === "unknown"
              }
            >
              <button type="button" onClick={reconnect}>
                Retry read
              </button>
              <p class="muted">
                A retry starts a fresh read. A paged list starts again at its
                pinned snapshot.
              </p>
            </Show>
            <Show
              when={detail() && state().rows[0]}
              fallback={
                <Show when={!detail()}>
                  <p class="muted">
                    Choose a run from the results to see its summary.
                  </p>
                </Show>
              }
            >
              {(row) => (
                <>
                  <h3 class="key">{keyText(row().run)}</h3>
                  <dl>
                    <dt>Observations</dt>
                    <dd>{row().count}</dd>
                    <dt>Errors</dt>
                    <dd>{row().errors}</dd>
                    <dt>Cancelled</dt>
                    <dd>{row().cancelled}</dd>
                    <dt>Duration samples</dt>
                    <dd>{row().duration_count}</dd>
                    <dt>Minimum (ns)</dt>
                    <dd>{row().min_ns ?? "Unavailable"}</dd>
                    <dt>Maximum (ns)</dt>
                    <dd>{row().max_ns ?? "Unavailable"}</dd>
                    <dt>Sum (ns)</dt>
                    <dd>{row().sum_ns ?? "Unavailable"}</dd>
                    <dt>Exact mean (ns)</dt>
                    <dd>
                      {row().mean_ns
                        ? `${row().mean_ns!.numerator} / ${row().mean_ns!.denominator}`
                        : "Unavailable"}
                    </dd>
                  </dl>
                </>
              )}
            </Show>
          </section>
          <section class="coverage">
            <h2>Coverage</h2>
            <Show
              when={displayedCoverage().length}
              fallback={
                <p class="muted">Coverage appears with query results.</p>
              }
            >
              <For each={displayedCoverage()}>
                {(c, i) => (
                  <div class="coverage-page">
                    <h3>
                      Page {i() + 1}{" "}
                      <span class="badge">
                        {c.complete
                          ? "Pagination complete"
                          : "More pages available"}
                      </span>
                    </h3>
                    <dl>
                      <dt>Authority</dt>
                      <dd>{c.canonical_authority}</dd>
                      <dt>Sources</dt>
                      <dd>{c.scope.join(", ")}</dd>
                      <dt>Snapshot</dt>
                      <dd>
                        <code>{JSON.stringify(c.snapshot)}</code>
                      </dd>
                      <dt>Reported gaps</dt>
                      <dd>
                        {c.observed_gaps.length
                          ? c.observed_gaps.join(", ")
                          : "None reported"}
                      </dd>
                      <dt>Projection</dt>
                      <dd>
                        <code>{JSON.stringify(c.projection)}</code>
                      </dd>
                      <dt>Canonical frontier</dt>
                      <dd>
                        <code>{JSON.stringify(c.canonical_frontier)}</code>
                      </dd>
                    </dl>
                    <Show when={c.truncated}>
                      <p>More results are available.</p>
                    </Show>
                  </div>
                )}
              </For>
            </Show>
            <p class="muted">
              Reported coverage and gaps describe this query. They do not
              establish custody or source agreement.
            </p>
          </section>
        </div>
      </main>
    </>
  );
}
render(() => <App />, document.getElementById("app")!);

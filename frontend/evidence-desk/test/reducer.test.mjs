import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
const root = new URL("../../fixtures/", import.meta.url);
test("Wasm reducer enforces snapshot, cancellation, stale response and gaps", async () => {
  const { instance } = await WebAssembly.instantiate(
    await readFile(new URL("../public/fabric_app_wasm.wasm", import.meta.url)),
    {},
  );
  const w = instance.exports;
  function send(command) {
    const input = new TextEncoder().encode(JSON.stringify(command));
    const pointer = w.input_ptr(input.length);
    assert.ok(pointer);
    new Uint8Array(w.memory.buffer, pointer, input.length).set(input);
    w.transition();
    return JSON.parse(
      new TextDecoder().decode(
        new Uint8Array(w.memory.buffer, w.output_ptr(), w.output_len()),
      ),
    );
  }
  const request = JSON.parse(
    await readFile(new URL("request.json", root), "utf8"),
  );
  const firstObject = JSON.parse(
    await readFile(new URL("first.json", root), "utf8"),
  );
  firstObject.rows[0].count = "18446744073709551615";
  firstObject.coverage.snapshot.alpha = "18446744073709551615";
  const first = JSON.stringify(firstObject);
  const detailObject = JSON.parse(
    await readFile(new URL("detail.json", root), "utf8"),
  );
  detailObject.coverage.snapshot.alpha = "18446744073709551615";
  const detail = JSON.stringify(detailObject);
  let r = send({ type: "start", request, expected_authority: "auth-1" });
  assert.equal(r.transition.effect.generation, 1);
  r = send({ type: "response", generation: 1, bytes: first });
  assert.equal(r.state.rows.length, 1);
  assert.equal(r.state.rows[0].count, "18446744073709551615");
  assert.deepEqual(r.state.coverages[0].observed_gaps, ["gap-1"]);
  const run = r.state.rows[0].run;
  const pinned = {
    ...request,
    snapshot: r.state.coverages[0].snapshot,
    filter: { ...request.filter, run },
    operation: { operation: "run_summary" },
  };
  r = send({ type: "start", request: pinned, expected_authority: "auth-1" });
  assert.equal(r.transition.effect.generation, 2);
  r = send({ type: "cancel" });
  assert.equal(r.state.phase, "cancelled");
  r = send({ type: "response", generation: 2, bytes: detail });
  assert.equal(r.state.phase, "cancelled");
  r = send({ type: "start", request: pinned, expected_authority: "auth-1" });
  r = send({ type: "response", generation: 3, bytes: detail });
  assert.equal(r.state.phase, "ready");
  assert.equal(r.state.rows[0].min_ns, "5");
  assert.deepEqual(r.state.coverages[0].snapshot, {
    alpha: "18446744073709551615",
  });
});

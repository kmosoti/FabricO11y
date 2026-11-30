import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";

test("published build outputs have distinct transport profiles", async () => {
  for (const [directory, profile] of [
    ["dist", "web"],
    ["dist-desktop", "desktop"],
  ]) {
    const html = await readFile(
      new URL(`../${directory}/index.html`, import.meta.url),
      "utf8",
    );
    const markers = [
      ...html.matchAll(
        /<meta\s+name="fabric-profile"\s+content="([^"]+)"\s*\/?\s*>/g,
      ),
    ];
    assert.equal(markers.length, 1);
    assert.equal(markers[0][1], profile);
  }
});

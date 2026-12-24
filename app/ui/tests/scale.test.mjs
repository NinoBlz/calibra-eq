import test from "node:test";
import assert from "node:assert/strict";
import { logX, linearY, path, formatHz, nearestIndex , linearX, rtaRange } from "../scale.mjs";

test("log frequency axis puts a decade at equal distances", () => {
  const x = logX(20, 20000, 0, 300);
  assert.equal(x(20), 0);
  assert.ok(Math.abs(x(200) - 100) < 1e-9);
  assert.ok(Math.abs(x(20000) - 300) < 1e-9);
});

test("vertical axis is inverted and clamped to the plot", () => {
  const y = linearY(-18, 18, 0, 360);
  assert.equal(y(0), 180);
  assert.equal(y(18), 0);
  assert.equal(y(-99), 360);
});

test("path breaks where asked", () => {
  const d = path([1, 2, 3, 4], [5, 6, 7, 8], (i) => i === 2);
  assert.equal(d, "M1.0 5.0L2.0 6.0M3.0 7.0L4.0 8.0");
});

test("frequencies are readable", () => {
  assert.equal(formatHz(63), "63 Hz");
  assert.equal(formatHz(1250), "1,25 kHz");
  assert.equal(formatHz(16000), "16 kHz");
});

test("finds the closest point under the cursor", () => {
  assert.equal(nearestIndex([20, 40, 80, 160], 70), 2);
  assert.equal(nearestIndex([20, 40], 5), 0);
  assert.equal(nearestIndex([20, 40], 500), 1);
});

test("linear x axis maps a time span to pixels", () => {
  const x = linearX(-10, 90, 36, 136);
  assert.equal(x(-10), 36);
  assert.equal(x(40), 86);
  assert.equal(x(90), 136);
});

test("the spectrum window follows the loudest band", () => {
  assert.deepEqual(rtaRange([-70, -31]), { min: -100, max: -20 });
  assert.deepEqual(rtaRange([88, 94]), { min: 20, max: 100 });
  assert.deepEqual(rtaRange([]), { min: -80, max: 0 });
});

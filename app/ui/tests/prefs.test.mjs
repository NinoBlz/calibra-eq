import { test } from "node:test";
import assert from "node:assert/strict";
import { loadChoices, saveChoice, wanted } from "../prefs.mjs";

const store = () => {
  const data = new Map();
  return { getItem: (k) => data.get(k) ?? null, setItem: (k, v) => data.set(k, v) };
};

test("a choice is found again at the next launch", () => {
  const s = store();
  saveChoice(s, "output", "WING");
  saveChoice(s, "out", "31");
  assert.deepEqual(loadChoices(s), { output: "WING", out: "31" });
});

test("a damaged or missing store gives no choice", () => {
  const s = store();
  assert.deepEqual(loadChoices(s), {});
  s.setItem("calibra-carte", "{oups");
  assert.deepEqual(loadChoices(s), {});
});

test("the remembered card is taken back when it is plugged in again", () => {
  // the card was not there at start, so the list fell back to another one
  assert.equal(wanted(["Haut-parleurs", "WING"], "WING", "Haut-parleurs"), "WING");
  assert.equal(wanted(["Haut-parleurs"], "WING", "Haut-parleurs"), "Haut-parleurs");
});

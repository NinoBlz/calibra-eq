import { loadChoices, saveChoice, wanted } from "./prefs.mjs";
import { TARGET_INFO, limitCurves } from "./targets.mjs";
import { draw, drawImpulse, drawRta, hover } from "./charts.mjs";
import { formatHz } from "./scale.mjs";

const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);

let snapshot = null;
let proposal = null;
let running = false;
let localError = null;
let consoleState = null;
let pending = null; // the action awaiting confirmation
let traces = [];
let impulse = null;
let sound = null;
let removing = null;
let align = null;
let applyingDelay = false; // awaiting the second click // the stored curve whose removal awaits a second click

function showError(text) {
  localError = text ? String(text) : null;
  $("message").textContent = localError ?? "";
  $("message").hidden = !localError;
}

async function call(command, args) {
  try {
    const result = await invoke(command, args);
    showError(null);
    return result;
  } catch (e) {
    showError(e);
    throw e;
  }
}

let shownDevices = "";

function showDevices(devices) {
  // rebuilding an unchanged list would close an open menu
  const listed = JSON.stringify(devices);
  if (listed === shownDevices) return;
  shownDevices = listed;
  const fill = (select, list) => {
    const before = select.value;
    select.replaceChildren(...list.map((d) => new Option(d.name, d.name)));
    const names = list.map((d) => d.name);
    const value = wanted(names, loadChoices(localStorage)[select.id], before);
    if (names.includes(value)) select.value = value;
  };
  fill($("input"), devices.filter((d) => d.inputs > 0));
  fill($("output"), devices.filter((d) => d.outputs > 0));
  $("input").onchange = () => {
    const count = devices.find((d) => d.name === $("input").value)?.inputs ?? 0;
    $("ref").replaceChildren(
      new Option("Interne (signal émis)", ""),
      ...Array.from({ length: count }, (_, i) => new Option(`Entrée ${i + 1}`, i)),
    );
    if (count > 1) $("ref").value = "1";
    const { ref } = loadChoices(localStorage);
    if ([...$("ref").options].some((o) => o.value === ref)) $("ref").value = ref;
    $("mic").max = count;
  };
  $("input").onchange();
}

async function refreshDevices() {
  showDevices(await call("list_devices"));
}

/** Picks up a card plugged in after the start, such as a console over USB. */
async function watchDevices() {
  if (!running && !$("card").hidden) {
    // not through call(): a background check must not erase a shown error
    await invoke("list_devices").then(showDevices, () => {});
  }
  setTimeout(watchDevices, 3000);
}
watchDevices();

function settings() {
  if ($("mode").value === "demo") return null;
  return {
    input_device: $("input").value,
    output_device: $("output").value,
    mic_channel: Math.max(1, Number($("mic").value)) - 1,
    reference_channel: $("ref").value === "" ? null : Number($("ref").value),
    output_channel: Math.max(1, Number($("out").value)) - 1,
    level_db: Number($("level").value),
  };
}

function redraw() {
  $("limit-legend").hidden = !snapshot?.upper_db?.length;
  const curves = [];
  if (snapshot) {
    curves.push({ name: "Mesure", cls: "measured", freqs: snapshot.freqs, values: snapshot.measured_db, fadeBy: snapshot.coherence });
    curves.push({ name: "Cible", cls: "target", freqs: snapshot.freqs, values: snapshot.target_db });
    curves.push(...limitCurves(snapshot));
    if (proposal) curves.push({ name: "Après correction", cls: "predicted", freqs: snapshot.freqs, values: proposal.predicted_db });
  }
  const shown = traces.filter((t) => t.visible);
  const stored = (key, extra) => shown.map((t) => (
    { name: t.name, cls: `trace-${t.color}`, freqs: t.freqs, values: t[key], ...extra }));
  draw($("magnitude"), { min: -18, max: 18, step: 6, unit: " dB", series: [...curves, ...stored("measured_db")] });
  draw($("phase"), { min: -180, max: 180, step: 90, unit: "°", series: [
    ...(snapshot ? [{ name: "Phase", cls: "measured", freqs: snapshot.freqs, values: snapshot.phase_deg, wraps: true }] : []),
    ...stored("phase_deg", { wraps: true })] });
  draw($("coherence"), { min: 0, max: 1, step: 0.2, unit: "", series: snapshot ? [
    { name: "Cohérence", cls: "measured", freqs: snapshot.freqs, values: snapshot.coherence }] : [] });
}

function showBands() {
  const rows = proposal.bands.map((b, i) => [
    i + 1,
    formatHz(b.freq),
    `${b.gain_db > 0 ? "+" : ""}${b.gain_db.toFixed(1)} dB`,
    b.q.toFixed(2),
  ]);
  $("bands").replaceChildren(...(rows.length ? rows : [["Aucune correction nécessaire."]]).map((cells) => {
    const tr = document.createElement("tr");
    for (const text of cells) tr.insertCell().textContent = text;
    if (cells.length === 1) tr.cells[0].colSpan = 4;
    return tr;
  }));
}

const HINT = document.querySelector(".correction .hint").textContent;

function showConsole() {
  const c = consoleState;
  $("console-actions").hidden = !c;
  $("correction-title").textContent = c ? "Correction de la console" : "Correction à saisir dans la console";
  document.querySelector(".correction .hint").textContent = c
    ? "Appliquer remplace les bandes en cloche de l’EQ de la sortie choisie (les coupe-bas et plateaux ne sont pas touchés). Les réglages d’origine sont sauvegardés. Commencez à faible volume."
    : HINT;
  if (!c) return;
  $("apply").disabled = !c.can_apply;
  $("restore").disabled = !c.can_restore;
  $("auto").hidden = c.tuning;
  $("auto").disabled = !running;
  $("stop-auto").hidden = !c.tuning;
  $("console-note").textContent = c.note ?? "";
}

const ms = (v) => (v === null ? "—" : `${v.toFixed(2)} ms`);

function showAlign() {
  $("align-steps").hidden = !align;
  if (!align) return;
  const ready = align.proposal_ms !== null;
  if (!ready) applyingDelay = false;
  $("align-status").textContent = [
    `Délai actuel de la sortie : ${ms(align.current_ms)}`,
    `Référence : ${ms(align.reference_ms)} · À retarder : ${ms(align.target_ms)}`,
    align.problem ?? (ready ? `Délai à régler : ${ms(align.proposal_ms)}` : ""),
  ].join("\n");
  $("align-apply").disabled = !ready;
  $("align-apply").textContent = applyingDelay ? `Confirmer : ${ms(align.proposal_ms)} sur la console ?` : "Appliquer le délai";
  $("align-restore").disabled = !align.can_restore;
}

let startingSequence = false;

function showSequence(s) {
  const running = !!s?.running;
  $("sequence-setup").disabled = running;
  $("sequence-status").textContent = !s ? "" : running
    ? (s.move_to ? `Placez le micro à la position ${s.move_to}, puis continuez.` : s.label)
    : (s.message ?? "");
  $("sequence-log").replaceChildren(...(s?.log ?? []).map((line) => {
    const li = document.createElement("li");
    li.textContent = line;
    return li;
  }));
  $("sequence-moved").hidden = !(running && s.move_to);
  $("sequence-keep").hidden = !s || running;
  $("sequence-keep").textContent = s?.can_revert ? "Garder les réglages" : "Fermer";
  $("sequence-revert").hidden = !(running || s?.can_revert);
}

$("sequence-start").onclick = async () => {
  const outputs = [...$("sequence-outputs").querySelectorAll("input:checked")].map((b) => b.value);
  if (outputs.length < 2) return showError("Cochez au moins deux sorties.");
  if (!startingSequence) {
    startingSequence = true;
    $("sequence-start").textContent = `Confirmer : ${outputs.length} sorties, avec du son ?`;
    setTimeout(() => {
      startingSequence = false;
      $("sequence-start").textContent = "Lancer la séquence";
    }, 4000);
    return;
  }
  startingSequence = false;
  $("sequence-start").textContent = "Lancer la séquence";
  forgetProposal();
  $("console-output").value = "";
  $("align-output").value = "";
  await call("start_sequence", {
    outputs,
    eq: $("sequence-eq").checked,
    delay: $("sequence-delay").checked,
    polarity: $("sequence-polarity").checked,
    positions: Number($("sequence-positions").value),
  });
};
$("sequence-moved").onclick = () => call("sequence_mic_moved");
$("sequence-keep").onclick = () => call("sequence_close");
$("sequence-revert").onclick = () => call("sequence_revert");

function ask(text, action) {
  pending = action;
  $("confirm-text").textContent = text;
  $("confirm").hidden = false;
}

function closeConfirm() {
  pending = null;
  $("confirm").hidden = true;
}

function forgetProposal() {
  proposal = null;
  closeConfirm();
  $("bands").innerHTML = '<tr><td colspan="4">Aucune correction calculée.</td></tr>';
  redraw();
}

function forgetConsole() {
  consoleState = null;
  $("console-output-label").hidden = true;
  $("align").hidden = true;
  align = null;
  $("sequence").hidden = true;
  showSequence(null);
  showAlign();
  forgetProposal();
  showConsole();
}

function swatch(color) {
  const i = document.createElement("i");
  i.className = `trace-${color}`;
  return i;
}

function showTraces() {
  $("traces").replaceChildren(...traces.map((t) => {
    const box = document.createElement("input");
    box.type = "checkbox";
    box.checked = t.visible;
    box.onchange = () => call("show_trace", { id: t.id, visible: box.checked });
    const label = document.createElement("label");
    label.append(box, swatch(t.color), t.name);
    const remove = document.createElement("button");
    remove.type = "button";
    remove.textContent = removing === t.id ? "Confirmer ?" : "Supprimer";
    remove.onclick = async () => {
      if (removing !== t.id) {
        removing = t.id;
        return showTraces();
      }
      removing = null;
      await call("remove_trace", { id: t.id });
    };
    const li = document.createElement("li");
    li.append(label, remove);
    return li;
  }));
  $("trace-legend").replaceChildren(...traces.filter((t) => t.visible).map((t) => {
    const span = document.createElement("span");
    span.append(swatch(t.color), t.name);
    return span;
  }));
}

// What would make the list or the curves look different.
const tracesKey = (list) => JSON.stringify(list.map((t) => [t.id, t.visible, t.freqs.length, t.measured_db]));

async function pollImpulse() {
  try {
    if (running) {
      impulse = await invoke("impulse");
      showImpulse();
    }
  } catch (e) {
    showError(e);
  }
  setTimeout(pollImpulse, 1000);
}

function showImpulse() {
  drawImpulse($("impulse"), impulse);
  $("impulse-info").textContent = impulse
    ? `Pic à ${impulse.peak_ms.toFixed(2)} ms, délai compensé ${impulse.delay_ms.toFixed(2)} ms`
      + (Math.abs(impulse.peak_ms - impulse.delay_ms) > 0.5 ? " : relancez la recherche du délai" : "")
    : "";
}

function showSound() {
  const unit = sound?.calibrated ? ` dB(${$("weighting").value.toUpperCase()})` : " dBFS";
  const r = sound?.[$("weighting").value];
  const value = (v) => `${v.toFixed(1)}${unit}`;
  $("spl").textContent = r ? value(r[$("speed").value]) : "—";
  $("spl-detail").textContent = r
    ? `Leq ${value(r.leq)} sur ${Math.round(sound.leq_seconds)} s, max ${value(r.max)}`
      + (sound.calibrated ? "" : " (non calibré)")
    : "";
  $("level-spl").textContent = r ? value(r[$("speed").value]) : "—";
  drawRta($("rta"), sound?.bands ?? []);
}

async function poll() {
  try {
    const s = await invoke("state");
    running = s.running;
    $("start").disabled = running;
    $("stop").disabled = !running;
    $("status").textContent = running
      ? (s.snapshot ? "Mesure en cours" : "Mesure en cours, moyenne en préparation…")
      : "À l’arrêt";
    $("delay").textContent = s.delay_ms > 0 ? `${s.delay_ms.toFixed(2)} ms` : "—";
    $("drift").textContent = Math.abs(s.drift_ppm) >= 1
      ? `Écart d’horloge entre le micro et la sortie : ${Math.abs(s.drift_ppm).toFixed(0)} ppm, compensé`
      : "";
    $("positions").textContent = s.positions;
    $("level-ref").textContent = running ? `${s.levels.reference_db.toFixed(0)} dBFS` : "—";
    $("level-mic").textContent = running ? `${s.levels.mic_db.toFixed(0)} dBFS${s.levels.mic_clipped ? " SATURE" : ""}` : "—";
    $("level-mic").classList.toggle("clip", s.levels.mic_clipped);
    if (!localError) {
      $("message").textContent = s.error ?? "";
      $("message").hidden = !s.error;
    }
    const tuned = consoleState?.tuning;
    consoleState = s.console;
    showConsole();
    align = s.align;
    showSequence(s.sequence);
    showAlign();
    // during auto tuning the computed table no longer describes the console
    if (tuned || s.console?.tuning) forgetProposal();
    // the last curves stay on screen after a stop
    $("mute").checked = s.muted;
    if (s.muted && running) $("status").textContent = "Écoute seule, bruit rose coupé";
    // the last reading stays on screen after a stop
    if (s.sound) {
      sound = s.sound;
      showSound();
    }
    const changed = tracesKey(s.traces) !== tracesKey(traces);
    if (changed) {
      traces = s.traces;
      showTraces();
    }
    if (s.snapshot) snapshot = s.snapshot;
    if (s.snapshot || changed) redraw();
  } catch (e) {
    showError(e);
  }
  setTimeout(poll, 200);
}

async function readFile(input) {
  return input.files[0] ? input.files[0].text() : null;
}

$("mode").onchange = () => {
  $("card").hidden = $("mode").value === "demo";
  if (!$("card").hidden) refreshDevices();
};
$("refresh").onclick = refreshDevices;

for (const id of ["mode", "input", "output", "mic", "ref", "out"]) {
  $(id).addEventListener("change", () => saveChoice(localStorage, id, $(id).value));
}
$("level").oninput = () => {
  $("level-value").textContent = `${$("level").value} dB`;
  call("set_level", { db: Number($("level").value) });
};
$("start").onclick = async () => {
  $("start").disabled = true;
  forgetProposal();
  await call("set_level", { db: Number($("level").value) });
  await call("start", { settings: settings() }).catch(() => ($("start").disabled = false));
};
$("stop").onclick = () => call("stop");
$("find-delay").onclick = () => call("find_delay");
$("reset").onclick = () => {
  forgetProposal();
  call("reset_average");
};
$("smoothing").onchange = () => call("set_smoothing", { fraction: Number($("smoothing").value) });
$("calibration").onchange = async () => call("set_calibration", { text: await readFile($("calibration")) });
const concertLevels = () => ({
  bassDb: Number($("concert-bass").value) || 0,
  trebleDb: Number($("concert-treble").value) || 0,
});
function showTargetInfo() {
  $("concert").hidden = $("target").value !== "concert";
  $("target-info").textContent = TARGET_INFO[$("target").value] ?? "";
}
function chooseTarget() {
  forgetProposal();
  showTargetInfo();
  if ($("target").value === "file") $("target-file").click();
  else call("set_target", { name: $("target").value, text: null, ...concertLevels() });
  redraw();
}
$("target").onchange = chooseTarget;
$("concert-bass").onchange = chooseTarget;
$("concert-treble").onchange = chooseTarget;
$("target-file").onchange = async () =>
  call("set_target", { name: "file", text: await readFile($("target-file")), ...concertLevels() });
showTargetInfo();
$("mute").onchange = () => call("set_muted", { on: $("mute").checked });
$("calibrate-spl").onclick = () => call("calibrate_spl", { reference: Number($("spl-reference").value) });
$("reset-leq").onclick = () => call("reset_leq");
$("weighting").onchange = showSound;
$("speed").onchange = showSound;
$("capture").onclick = async () => {
  await call("capture_trace", { name: $("trace-name").value });
  $("trace-name").value = "";
};
$("tracking").onchange = () => call("set_tracking", { on: $("tracking").checked });
$("store").onclick = () => call("store_position");
$("clear").onclick = () => call("clear_positions");
$("propose").onclick = async () => {
  proposal = await call("propose");
  showBands();
  redraw();
};
$("mode").addEventListener("change", forgetProposal);
$("console-type").onchange = async () => {
  $("network").hidden = $("console-type").value === "demo";
  $("address").value = "";
  $("found").replaceChildren();
  forgetConsole();
  await call("console_disconnect");
};
$("discover").onclick = async () => {
  $("discover").disabled = true;
  $("discover").textContent = "Recherche…";
  try {
    const found = await call("discover_consoles", { kind: $("console-type").value });
    $("found").replaceChildren(...found.map(([ip, name]) => new Option(name, ip)));
    if (found.length) $("address").value = found[0][0];
    else showError("Aucune console trouvée. Vérifiez le réseau ou saisissez son adresse IP.");
  } finally {
    $("discover").disabled = false;
    $("discover").textContent = "Rechercher sur le réseau";
  }
};
$("connect").onclick = async () => {
  forgetConsole();
  const kind = $("console-type").value;
  const address = $("address").value.trim();
  if (kind !== "demo" && !address) return showError("Saisissez l’adresse IP de la console.");
  const outputs = await call("console_connect", { kind, address });
  $("console-output").replaceChildren(new Option("Choisir…", ""), ...outputs.map((o) => new Option(o.label, o.key)));
  $("console-output-label").hidden = false;
  $("align-output").replaceChildren(new Option("Choisir…", ""), ...outputs.map((o) => new Option(o.label, o.key)));
  $("align").hidden = false;
  $("sequence-outputs").replaceChildren(...outputs.map((o) => {
    const label = document.createElement("label");
    label.className = "check";
    const box = document.createElement("input");
    box.type = "checkbox";
    box.value = o.key;
    label.append(box, ` ${o.label}`);
    return label;
  }));
  $("sequence").hidden = false;
  // nothing to choose when there is only one
  if (outputs.length === 1) {
    $("console-output").value = outputs[0].key;
    await $("console-output").onchange();
  }
};
$("align-output").onchange = async () => {
  applyingDelay = false;
  if ($("align-output").value) await call("align_select", { output: $("align-output").value });
};
$("align-reference").onclick = () => call("align_reference");
$("align-target").onclick = () => call("align_target");
$("align-apply").onclick = async () => {
  if (!applyingDelay) {
    applyingDelay = true;
    return showAlign();
  }
  applyingDelay = false;
  await call("align_apply");
};
$("align-restore").onclick = () => call("align_restore");
$("console-output").onchange = async () => {
  forgetProposal();
  if ($("console-output").value) await call("console_select", { output: $("console-output").value });
};
const outputName = () => $("console-output").selectedOptions[0]?.textContent ?? "la sortie";
$("apply").onclick = () =>
  ask(`Remplacer les bandes en cloche de l’EQ de ${outputName()} par la correction ci-dessus ?`, () => call("apply"));
$("auto").onclick = () =>
  ask(`Laisser l’application modifier seule l’EQ de ${outputName()}, en 3 passes au plus ? Échap arrête tout.`, () =>
    call("start_auto"));
$("stop-auto").onclick = () => call("stop_auto");
$("restore").onclick = () => call("restore").then(forgetProposal);
$("confirm-no").onclick = closeConfirm;
$("confirm-yes").onclick = async () => {
  const action = pending;
  closeConfirm();
  await action?.();
};
// Escape is the panic key.
addEventListener("keydown", (e) => e.key === "Escape" && call("stop"));
addEventListener("resize", () => {
  redraw();
  showImpulse();
  showSound();
});
for (const id of ["magnitude", "phase", "coherence"]) hover($(id), $("tooltip"));
redraw();
showImpulse();
showSound();

// back to the sound card used last time
const choices = loadChoices(localStorage);
for (const id of ["mic", "out"]) if (choices[id]) $(id).value = choices[id];
if (choices.mode === "card") {
  $("mode").value = "card";
  $("mode").dispatchEvent(new Event("change"));
}

poll();
pollImpulse();
